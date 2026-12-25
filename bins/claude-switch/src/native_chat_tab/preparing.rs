//! A native chat's port while its session opens on a worker.

use std::sync::{Arc, Mutex, atomic::Ordering};

use mdshared_app::job::Job;

use crate::native_chat::{Meter, ModelLookupEntry, NativePort, Wake};
use crate::opencode_chat::types::{
    Command, LinkState, ModelInfo, ModelRef, Port, SendTarget, SideJob, Status, Unsent, Update,
};

/// Opens the session; kept for Try again after the opening failed.
type Open = Arc<dyn Fn() -> Result<NativePort, String> + Send + Sync>;

struct PreparingModels {
    shown: Vec<ModelInfo>,
    note: Option<String>,
    pending: Option<(Vec<ModelLookupEntry>, Option<String>)>,
    pending_window: Option<Option<u64>>,
}

pub(super) struct Preparing {
    wake: Wake,
    open: Open,
    meter: Arc<Meter>,
    model: ModelRef,
    models: Mutex<PreparingModels>,
    unsent: Vec<Unsent>,
    state: Mutex<State>,
}

enum State {
    /// `true` until this opening's Connecting status has been sent.
    Opening(Job<Result<NativePort, String>>, bool),
    Ready(Box<NativePort>),
    /// The opening failed. Try again opens it once more; until then the pane says what went wrong.
    Failed {
        signed_out: bool,
    },
}

impl Preparing {
    pub(super) fn start(
        wake: Wake,
        meter: Arc<Meter>,
        model: ModelRef,
        models: Vec<ModelInfo>,
        note: Option<String>,
        unsent: Vec<Unsent>,
        open: impl Fn() -> Result<NativePort, String> + Send + Sync + 'static,
    ) -> std::io::Result<Preparing> {
        let open: Open = Arc::new(open);
        let job = Self::job(wake.clone(), open.clone())?;
        Ok(Preparing {
            wake,
            open,
            meter,
            model,
            models: Mutex::new(PreparingModels { shown: models, note, pending: None, pending_window: None }),
            unsent,
            state: Mutex::new(State::Opening(job, true)),
        })
    }

    fn job(wake: Wake, open: Open) -> std::io::Result<Job<Result<NativePort, String>>> {
        Job::start(move || wake(), move |_, _| open())
    }

    fn status(&self, link: LinkState) -> Update {
        let slot = self.models.lock().unwrap();
        let unlisted = crate::native_chat::keep_unlisted_model(&self.model, &slot.shown, slot.note.as_deref());
        let mut shown = slot.shown.clone();
        if unlisted {
            shown.push(ModelInfo {
                provider: self.model.provider.clone(),
                id: self.model.id.clone(),
                name: self.model.id.clone(),
                variants: Vec::new(),
                default_variant: None,
                images: None,
            });
        }
        Update::Status(Box::new(Status {
            link,
            model: Some(self.model.clone()),
            models: shown,
            native_model_unlisted: unlisted,
            native_models_note: slot.note.clone(),
            client_commands: Some(crate::native_chat::CLIENT_COMMANDS),
            ..Status::default()
        }))
    }
}

impl Port for Preparing {
    fn remote_parent(&self) -> Option<crate::remote::Parent> {
        match &*self.state.lock().unwrap() {
            State::Ready(port) => port.remote_parent(),
            _ => None,
        }
    }

    fn native_target(&self, pending: bool) -> Option<SendTarget> {
        self.meter.target(pending)
    }

    fn update_native_models(&self, models: Vec<ModelLookupEntry>, note: Option<String>) {
        if let State::Ready(port) = &*self.state.lock().unwrap() {
            port.update_native_models(models, note);
            return;
        }
        let mut slot = self.models.lock().unwrap();
        slot.shown = models.iter().map(|(_, _, m)| m.clone()).collect();
        slot.note = note.clone();
        slot.pending = Some((models, note));
        drop(slot);
        // Only a sign-in can unblock this failed restore. A failed history
        // read or any other failure still waits for an explicit retry.
        if matches!(*self.state.lock().unwrap(), State::Failed { signed_out: true })
            && matches!(crate::chatgpt_login::cached(&self.model.provider), Ok(Some(_)))
        {
            self.send(Command::RetryHistory);
        }
    }

    fn update_native_context_window(&self, window: Option<u64>) {
        if let State::Ready(port) = &*self.state.lock().unwrap() {
            port.update_native_context_window(window);
            return;
        }
        self.models.lock().unwrap().pending_window = Some(window);
    }

    fn change_refused(&self) -> Option<&'static str> {
        self.meter.change_refused()
    }

    fn send(&self, command: Command) -> bool {
        let mut state = self.state.lock().unwrap();
        match (&*state, command) {
            (State::Ready(port), command) => port.send(command),
            (_, Command::Model(model)) => self.meter.pick_before_ready(model),
            (State::Failed { .. }, Command::RetryHistory) => match Self::job(self.wake.clone(), self.open.clone()) {
                Ok(job) => {
                    *state = State::Opening(job, true);
                    true
                }
                Err(_) => false,
            },
            _ => false,
        }
    }

    fn drain(&self) -> Vec<Update> {
        self.drain_with_switch_blocked(&|| false)
    }

    // A side question and a fork are the open session's; until it is, there is none to ask.
    fn ask_side_question(&self, question: String) -> Option<SideJob> {
        match &*self.state.lock().unwrap() {
            State::Ready(port) => port.ask_side_question(question),
            _ => None,
        }
    }

    fn fork_preview(&self, id: String, prompt: &str) -> Option<claude_switch_agent::Session> {
        match &*self.state.lock().unwrap() {
            State::Ready(port) => port.fork_preview(id, prompt),
            _ => None,
        }
    }

    fn drain_with_switch_blocked(&self, blocked: &dyn Fn() -> bool) -> Vec<Update> {
        let mut out = Vec::new();
        let can_defer = {
            let mut state = self.state.lock().unwrap();
            if let State::Opening(job, again) = &mut *state {
                if std::mem::take(again) {
                    out.push(self.status(LinkState::Connecting));
                }
                // Taken in this drain when the worker has ended already: its wake came before this
                // drain, and nothing else would ask for another.
                if let Some(result) = job.finished() {
                    match result.unwrap_or_else(|| Err("The startup job stopped early.".into())) {
                        Ok(port) => {
                            let (pending_models, pending_window) = {
                                let mut slot = self.models.lock().unwrap();
                                (slot.pending.take(), slot.pending_window.take())
                            };
                            if let Some((models, note)) = pending_models {
                                port.update_native_models(models, note);
                            }
                            if let Some(window) = pending_window {
                                port.update_native_context_window(window);
                            }
                            self.meter.opened_for_switch.store(true, Ordering::Relaxed);
                            *state = State::Ready(Box::new(port));
                        }
                        // What went wrong, for the pane to say with a Try again of its own.
                        Err(why) => {
                            *state =
                                State::Failed { signed_out: crate::chatgpt_login::signed_out(&self.model.provider) };
                            return vec![self.status(LinkState::Unsupported { version: "native".into(), why })];
                        }
                    }
                }
            }
            if !matches!(&*state, State::Ready(_)) {
                return out;
            }
            self.meter.opened_for_switch.load(Ordering::Relaxed)
                && self.meter.switch.lock().unwrap().is_some()
                && self.meter.session_at_rest()
        };
        // Call `blocked()` outside `self.state` so callbacks that inspect port state cannot deadlock.
        if can_defer && !blocked() {
            return out;
        }
        let state = self.state.lock().unwrap();
        if let State::Ready(port) = &*state {
            self.meter.opened_for_switch.store(false, Ordering::Relaxed);
            out.extend(port.drain());
        }
        out
    }

    fn submitting(&self, ids: &[String]) {
        if let State::Ready(port) = &*self.state.lock().unwrap() {
            port.submitting(ids);
        }
    }

    fn hold_back(&self, id: &str) {
        if let State::Ready(port) = &*self.state.lock().unwrap() {
            port.hold_back(id);
        }
    }

    fn native_unsent(&self) -> Vec<Unsent> {
        match &*self.state.lock().unwrap() {
            State::Ready(port) => port.native_unsent(),
            State::Opening(..) | State::Failed { .. } => self.unsent.clone(),
        }
    }

    fn native_is_held(&self, id: &str) -> bool {
        match &*self.state.lock().unwrap() {
            State::Ready(port) => port.native_is_held(id),
            State::Opening(..) | State::Failed { .. } => self.unsent.iter().any(|u| u.id == id && !u.cancelling),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_agent::{Config, Format, Secret, Session};

    fn started(
        open: impl Fn() -> Result<NativePort, String> + Send + Sync + 'static,
    ) -> (Preparing, std::sync::mpsc::Receiver<()>) {
        let (wake, woken) = std::sync::mpsc::channel();
        let port = Preparing::start(
            Arc::new(move || {
                let _ = wake.send(());
            }),
            Arc::new(Meter::default()),
            ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None },
            Vec::new(),
            None,
            Vec::new(),
            open,
        )
        .unwrap();
        (port, woken)
    }

    /// A session on no model, as a native tab has it once it is open.
    fn opened() -> NativePort {
        let wake: Wake = Arc::new(|| {});
        let mut config = Config::new(Format::Anthropic, "http://localhost", Secret::new("k"), "sonnet");
        config.system_prompt = "Test.".into();
        let session = Session::open("s", config, Default::default(), wake.clone()).unwrap();
        let model = ModelRef { provider: "Claude".into(), id: "sonnet".into(), variant: None };
        NativePort::new(session, model, None, Arc::new(Meter::default()), wake)
    }

    fn why(updates: &[Update]) -> &str {
        match updates {
            [Update::Status(status)] => match &status.link {
                LinkState::Unsupported { why, .. } => why,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_blocked_startup_can_be_drained_without_waiting() {
        let (release, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let (port, woken) = started(move || {
            let _ = wait.lock().unwrap().recv();
            Err("fixture".into())
        });
        assert!(matches!(port.drain().as_slice(), [Update::Status(status)] if status.link == LinkState::Connecting));
        assert!(port.drain().is_empty());
        release.send(()).unwrap();
        woken.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let updates = port.drain();
        assert_eq!(why(&updates), "fixture");
        assert!(matches!(updates.as_slice(), [Update::Status(status)] if status.notice.is_none()));
    }

    /// The opening failed: the pane is told why, and Try again opens the session once more. While
    /// it opens again nothing more is said.
    #[test]
    fn try_again_opens_the_session_once_more() {
        let tries = Arc::new(Mutex::new(0));
        let (release, hold) = std::sync::mpsc::channel();
        let hold = Mutex::new(hold);
        let (port, woken) = started({
            let tries = tries.clone();
            move || {
                let mut tries = tries.lock().unwrap();
                *tries += 1;
                if *tries == 1 {
                    return Err("The endpoint is gone.".into());
                }
                // The second opening waits, as a slow one does, until the test lets it end.
                let _ = hold.lock().unwrap().recv();
                Ok(opened())
            }
        });
        woken.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(why(&port.drain()), "The endpoint is gone.");
        assert!(!port.send(Command::Stop), "nothing else goes through a failed opening");
        assert!(port.send(Command::RetryHistory), "Try again");
        assert!(matches!(port.drain().as_slice(), [Update::Status(status)] if status.link == LinkState::Connecting));
        assert!(port.drain().is_empty(), "nothing more is said while it opens");
        release.send(()).unwrap();
        woken.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        port.drain();
        assert!(matches!(&*port.state.lock().unwrap(), State::Ready(_)));
        assert_eq!(*tries.lock().unwrap(), 2);
    }

    /// Try again, and the worker ends before the pane's next drain: its wake is spent by then, so
    /// that drain takes the session itself. The tab is not left at Connecting.
    #[test]
    fn a_session_that_opened_before_the_next_drain_is_taken_in_it() {
        let tries = Arc::new(Mutex::new(0));
        let (port, woken) = started({
            let tries = tries.clone();
            move || {
                let mut tries = tries.lock().unwrap();
                *tries += 1;
                if *tries == 1 {
                    return Err("The endpoint is gone.".into());
                }
                Ok(opened())
            }
        });
        woken.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(why(&port.drain()), "The endpoint is gone.");
        assert!(port.send(Command::RetryHistory), "Try again");
        // The worker ends here, and its wake is the only one that would come.
        woken.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let updates = port.drain();
        let links: Vec<LinkState> = updates
            .iter()
            .filter_map(|u| match u {
                Update::Status(status) => Some(status.link.clone()),
                _ => None,
            })
            .collect();
        assert!(
            matches!(links.as_slice(), [LinkState::Connecting, LinkState::Ready { .. }]),
            "Connecting, then the session, in one drain: {updates:?}"
        );
        assert!(matches!(&*port.state.lock().unwrap(), State::Ready(_)));
        assert!(port.drain().is_empty(), "nothing is left for a wake that would not come");
    }
}
