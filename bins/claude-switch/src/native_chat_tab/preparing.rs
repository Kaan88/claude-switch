//! A native chat's port while its session opens on a worker.

use std::sync::{Arc, Mutex};

use mdshared_app::job::Job;

use crate::native_chat::{NativePort, Wake};
use crate::opencode_chat::types::{Command, LinkState, Port, Status, Update};

/// Opens the session; kept for Try again after the opening failed.
type Open = Arc<dyn Fn() -> Result<NativePort, String> + Send + Sync>;

pub(super) struct Preparing {
    wake: Wake,
    open: Open,
    state: Mutex<State>,
}

enum State {
    /// `true` until the pane has been told that the session opens again after a failed opening.
    Opening(Job<Result<NativePort, String>>, bool),
    Ready(Box<NativePort>),
    /// The opening failed. Try again opens it once more; until then the pane says what went wrong.
    Failed,
}

impl Preparing {
    pub(super) fn start(
        wake: Wake,
        open: impl Fn() -> Result<NativePort, String> + Send + Sync + 'static,
    ) -> std::io::Result<Preparing> {
        let open: Open = Arc::new(open);
        let job = Self::job(wake.clone(), open.clone())?;
        Ok(Preparing { wake, open, state: Mutex::new(State::Opening(job, false)) })
    }

    fn job(wake: Wake, open: Open) -> std::io::Result<Job<Result<NativePort, String>>> {
        Job::start(move || wake(), move |_, _| open())
    }
}

impl Port for Preparing {
    fn send(&self, command: Command) -> bool {
        let mut state = self.state.lock().unwrap();
        match &*state {
            State::Ready(port) => port.send(command),
            State::Failed if matches!(command, Command::RetryHistory) => {
                match Self::job(self.wake.clone(), self.open.clone()) {
                    Ok(job) => {
                        *state = State::Opening(job, true);
                        true
                    }
                    Err(_) => false,
                }
            }
            _ => false,
        }
    }

    fn drain(&self) -> Vec<Update> {
        let mut state = self.state.lock().unwrap();
        if let State::Opening(job, again) = &mut *state {
            if std::mem::take(again) {
                return vec![Update::Status(Box::new(Status { link: LinkState::Connecting, ..Status::default() }))];
            }
            let Some(result) = job.finished() else { return Vec::new() };
            match result.unwrap_or_else(|| Err("The startup job stopped early.".into())) {
                Ok(port) => *state = State::Ready(Box::new(port)),
                // What went wrong, for the pane to say with a Try again of its own.
                Err(why) => {
                    *state = State::Failed;
                    return vec![Update::Status(Box::new(Status {
                        link: LinkState::Unsupported { version: "native".into(), why },
                        ..Status::default()
                    }))];
                }
            }
        }
        match &*state {
            State::Ready(port) => port.drain(),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_chat::Meter;
    use crate::opencode_chat::types::ModelRef;
    use claude_switch_agent::{Config, Format, Secret, Session};

    fn started(
        open: impl Fn() -> Result<NativePort, String> + Send + Sync + 'static,
    ) -> (Preparing, std::sync::mpsc::Receiver<()>) {
        let (wake, woken) = std::sync::mpsc::channel();
        let port = Preparing::start(
            Arc::new(move || {
                let _ = wake.send(());
            }),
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
        assert!(port.drain().is_empty());
        release.send(()).unwrap();
        woken.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let updates = port.drain();
        assert_eq!(why(&updates), "fixture");
        assert!(matches!(updates.as_slice(), [Update::Status(status)] if status.notice.is_none()));
    }

    /// The opening failed: the pane is told why, and Try again opens the session once more.
    #[test]
    fn try_again_opens_the_session_once_more() {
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
        assert!(!port.send(Command::Stop), "nothing else goes through a failed opening");
        assert!(port.send(Command::RetryHistory), "Try again");
        assert!(matches!(port.drain().as_slice(), [Update::Status(status)] if status.link == LinkState::Connecting));
        assert!(port.drain().is_empty(), "nothing more is said while it opens");
        woken.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        port.drain();
        assert!(matches!(&*port.state.lock().unwrap(), State::Ready(_)));
        assert_eq!(*tries.lock().unwrap(), 2);
    }
}
