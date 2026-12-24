//! What a native tab sends without a new press, and in which order: random runs of messages with and
//! without pictures, goals, Send now, Send again, Take back, Stop, model changes, handovers and
//! restarts, against the real port, session and queue. Not in them: usage limits, a staged undo,
//! permission questions, failed turns and subagents.
//!
//! - A message has one automatic sender at most, and goes in once.
//! - Stop ends all of them; "Stop and send now" sends its batch and nothing else.
//! - Otherwise messages and goals go in the order in which the user sent them, a message to the model
//!   it was sent for. Steering queued on a running turn precedes a goal waiting for that turn to end.
//! - A message that goes by itself says so, and one that says so does go.
//! - A handover comes after every message sent before it.
//! - A handover and a model change that waits are never there together: the later one is refused.
//! - A handover's summary whose key check fails late stays, and everything sent after it with it.
//!
//! `CS_ORDER_SEED` runs one seed, `CS_ORDER_RUNS` that many from it on.
use std::sync::mpsc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{FakeModel, Reply};
use claude_switch_agent::{Config, Format, Secret, Session};
use claude_switch_core::config::Endpoint;

use super::tests::{answer, blocked_lookup, tempfile_dir, with_picture};
use super::*;
use crate::opencode_chat::types::Command;

/// Something the user sent: a message or a goal, named by the text that stands in its prompt.
#[derive(Debug)]
struct Sent {
    id: String,
    goal: bool,
    queued_on_turn: bool,
    /// When it was pressed last, and for which model; `None` while it waits for a press.
    pressed: Option<(usize, String)>,
    /// It went in, or was taken back or replaced: it never goes (again).
    done: bool,
    /// The session had it when Stop came: it may stand in the conversation without a request.
    cut: bool,
}

/// A submission the pane still saves.
struct Saving {
    id: String,
    text: PromptText,
    model: String,
    stopped: bool,
}

struct Run {
    seed: u64,
    state: u64,
    trace: Vec<String>,
    model: FakeModel,
    gates: Arc<Mutex<Vec<mpsc::Sender<()>>>>,
    dir: std::path::PathBuf,
    port: NativePort,
    meter: Arc<Meter>,
    woke: mpsc::Receiver<()>,
    status: Status,
    lookup: Option<mpsc::Sender<bool>>,
    sent: Vec<Sent>,
    saving: Vec<Saving>,
    /// Pressed Take back, which the pane still saves.
    taking: Vec<String>,
    /// The user asked for a handover, which has not begun.
    handover: bool,
    /// Its summary is being written.
    writing: bool,
    /// A summary was sent and its key is still checked: the answer, and the press it was.
    checking: Option<(mpsc::Sender<bool>, usize)>,
    presses: usize,
    operation: u64,
    seen: usize,
    /// A model was picked: what was sent for the one before may be held from here on.
    picked: bool,
}

fn port_on(url: &str, dir: &std::path::Path, model: &str) -> (NativePort, Arc<Meter>, mpsc::Receiver<()>) {
    let (tx, woke) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, format!("{url}/v1"), Secret::new("k"), model);
    config.max_turns = 1000;
    config.claude_home = None;
    config.cwd = dir.to_path_buf();
    config.system_prompt = "Test.".into();
    let session = Session::open("order", config, Default::default(), wake.clone()).unwrap();
    let endpoint = Endpoint { name: "Claude".into(), base_url: url.into(), ..Default::default() };
    let model = ModelRef { provider: "Claude".into(), id: model.into(), variant: None };
    let meter = Arc::new(Meter::for_endpoint(&endpoint, model.clone(), std::slice::from_ref(&endpoint)));
    let port = NativePort::new(session, model, Some(200_000), meter.clone(), wake);
    port.inner.lock().unwrap().status.models[0].images = Some(true);
    (port, meter, woke)
}

impl Run {
    fn new(seed: u64) -> Run {
        let gates: Arc<Mutex<Vec<mpsc::Sender<()>>>> = Arc::default();
        let held = gates.clone();
        let model = FakeModel::start_dynamic(move |request| {
            if request.json()["model"] == "reviewer" {
                return answer(r#"{"verdict":"met","reason":"done","changed":true}"#);
            }
            let (finish, gate) = mpsc::channel();
            held.lock().unwrap().push(finish);
            Reply::Gate(gate, Box::new(answer("Done.")))
        });
        let dir = tempfile_dir(&format!("order-{seed}"));
        let (port, meter, woke) = port_on(&model.url, &dir, "one");
        Run {
            seed,
            state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            trace: Vec::new(),
            model,
            gates,
            dir,
            port,
            meter,
            woke,
            status: Status::default(),
            lookup: None,
            sent: Vec::new(),
            saving: Vec::new(),
            taking: Vec::new(),
            handover: false,
            writing: false,
            checking: None,
            presses: 0,
            operation: 0,
            seen: 0,
            picked: false,
        }
    }

    fn roll(&mut self, n: usize) -> usize {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        ((self.state >> 11) % n as u64) as usize
    }

    fn fail(&self, why: &str) -> ! {
        panic!(
            "seed {} (CS_ORDER_SEED={}): {why}\nsteps: {:#?}\nsent: {:#?}\noutgoing: {:?}\nline: {:?}\nrun: {:?}, notice: {:?}",
            self.seed,
            self.seed,
            self.trace,
            self.sent,
            self.status.outgoing.iter().map(|o| (&o.id, &o.state)).collect::<Vec<_>>(),
            self.status.native_line,
            self.status.run,
            self.status.notice,
        )
    }

    fn command(&mut self, command: Command) {
        assert!(self.port.send(command));
        // A gate can open before the next drain. Observe a queued steering
        // message now, even if it is already accepted when the window looks.
        Self::record_steering(&mut self.sent, &self.port.inner.lock().unwrap().status);
    }

    fn record_steering(sent: &mut [Sent], status: &Status) {
        for row in status.outgoing.iter().filter(|o| o.state == SendState::Queued) {
            if let Some(sent) = sent.iter_mut().find(|s| s.id == row.id) {
                sent.queued_on_turn = true;
            }
        }
    }

    fn operation(&mut self) -> u64 {
        self.operation += 1;
        self.operation
    }

    /// The model a message sent now is for.
    fn target(&self) -> String {
        self.meter.target(true).unwrap().model.id
    }

    fn press(&mut self, id: &str, goal: bool) {
        self.presses += 1;
        let pressed = Some((self.presses, self.target()));
        match self.sent.iter_mut().find(|s| s.id == id) {
            Some(sent) => {
                sent.pressed = pressed;
                sent.queued_on_turn = false;
            }
            None => {
                self.sent.push(Sent { id: id.into(), goal, queued_on_turn: false, pressed, done: false, cut: false })
            }
        }
    }

    fn by_itself(&self, id: &str) -> bool {
        self.status.native_sends_waiting.iter().any(|w| w == id) || self.status.native_line.iter().any(|w| w.0 == id)
    }

    /// As the pane does at every drain.
    fn drain(&mut self) {
        self.port.submitting(&self.saving.iter().map(|s| s.id.clone()).collect::<Vec<_>>());
        for update in self.port.drain() {
            match update {
                Update::Status(status) => {
                    self.status = *status;
                }
                Update::PutBack { id, .. } => {
                    if let Some(sent) = self.sent.iter_mut().find(|s| s.id == id) {
                        sent.done = true;
                    }
                }
                Update::Items { .. } => {}
            }
        }
        Self::record_steering(&mut self.sent, &self.status);
        // A picture the model cannot take, or may not: its row asks for a press from here on.
        for row in self.status.outgoing.iter().filter(|o| matches!(o.state, SendState::Failed(_))) {
            if let Some(sent) = self.sent.iter_mut().find(|s| s.id == row.id) {
                sent.pressed = None;
            }
        }
        let inner = self.port.inner.lock().unwrap();
        for sent in self.sent.iter_mut().filter(|s| s.cut && !s.done) {
            match self.status.outgoing.iter().find(|o| o.id == sent.id) {
                Some(row) => sent.cut = row.state != SendState::Held,
                None => sent.done = inner.session.has_submission(&sent.id),
            }
        }
        drop(inner);
        self.look_at_requests();
        self.hand_over();
        let inner = self.port.inner.lock().unwrap();
        let sends = self.meter.switch_sends.lock().unwrap();
        let mut owned: Vec<_> = inner.line.iter().map(|w| &w.id).chain(sends.iter().map(|s| &s.id)).collect();
        owned.sort();
        let all = owned.len();
        owned.dedup();
        let twice = all != owned.len();
        drop((sends, inner));
        if twice {
            self.fail("a message has two automatic senders");
        }
        if self.meter.switch.lock().unwrap().is_some() && (self.handover || self.writing) {
            self.fail("a model change waits beside a handover");
        }
    }

    /// As the window tells the session and the port of a handover.
    fn say_handover(&self, holds: bool) {
        use std::sync::atomic::Ordering::Release;
        self.meter.handover_waiting.store(self.handover, Release);
        self.meter.handover_writing.store(self.writing, Release);
        self.meter.writing.store(self.writing, Release);
        self.port.inner.lock().unwrap().session.handing_over(holds);
    }

    /// Nothing goes by itself any more, so that this can be the new session.
    fn may_hand_over(&self) -> bool {
        self.rests()
            && !self.handover
            && !self.writing
            && self.meter.handover_refused().is_none()
            && self.sent.iter().all(|s| s.done || s.pressed.is_none())
    }

    /// The first message of a handover's new session: its summary, whose key is checked first.
    fn send_summary(&mut self, step: usize) -> String {
        let id = format!("s{step:03}z");
        let (answer, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let session = self.port.inner.lock().unwrap().session.clone();
        let checked = move |_: &Config| gate.lock().unwrap().recv().unwrap_or(false);
        session.bind_handover(id.clone(), &id.as_str().into(), checked);
        self.press(&id, false);
        self.checking = Some((answer, self.presses));
        let text = PromptText { handover: true, ..id.as_str().into() };
        let operation = self.operation();
        self.command(Command::Handover { operation, id: id.clone(), text });
        id
    }

    /// The key check ends. Refused, the summary stays, and all that was sent after it.
    fn checked(&mut self, good: bool) {
        let Some((answer, summary)) = self.checking.take() else { return };
        if !good {
            for sent in self.sent.iter_mut().filter(|s| s.pressed.as_ref().is_some_and(|(at, _)| *at >= summary)) {
                sent.pressed = None;
                sent.done |= sent.goal;
            }
        }
        answer.send(good).unwrap();
        self.settle();
    }

    /// The summary is cancelled, so the session goes on.
    fn end_summary(&mut self) -> bool {
        let wrote = std::mem::take(&mut self.writing);
        if wrote {
            self.say_handover(false);
        }
        wrote
    }

    /// As the window does after every drain: a handover that waits begins once it may.
    fn hand_over(&mut self) {
        use std::sync::atomic::Ordering;
        if !self.handover || !self.meter.session_at_rest() || self.meter.sends_wait.load(Ordering::Acquire) {
            return;
        }
        let here = self.meter.target(false).unwrap().model.id;
        let left = self
            .sent
            .iter()
            .find(|s| !s.done && !s.goal && s.pressed.as_ref().is_some_and(|(_, model)| *model == here));
        if let Some(left) = left {
            self.fail(&format!("the handover overtakes {}", left.id));
        }
        self.handover = false;
        self.writing = true;
        self.say_handover(true);
    }

    /// Every message and goal that went in since the last look, in the order the model got them.
    fn look_at_requests(&mut self) {
        let requests = self.model.requests();
        for request in requests.iter().skip(self.seen) {
            let body = request.json();
            if body["model"] == "reviewer" {
                continue;
            }
            let said = body["messages"].to_string();
            let mut found: Vec<(usize, usize)> = Vec::new();
            for (i, sent) in self.sent.iter().enumerate() {
                let at: Vec<_> = said.match_indices(sent.id.as_str()).map(|(at, _)| at).collect();
                if !sent.goal && at.len() > 1 {
                    self.fail(&format!("{} went in twice", sent.id));
                }
                if !sent.done
                    && let Some(first) = at.first()
                {
                    found.push((*first, i));
                }
            }
            found.sort();
            for (_, i) in found {
                let Some((press, target)) = self.sent[i].pressed.clone() else {
                    self.fail(&format!("{} went in without a new press", self.sent[i].id));
                };
                if !self.sent[i].goal && body["model"] != target.as_str() {
                    self.fail(&format!("{} was for {target}, not {}", self.sent[i].id, body["model"]));
                }
                let before = self.sent.iter().find(|s| {
                    !s.done
                        && !(s.goal && self.sent[i].queued_on_turn)
                        && s.pressed.as_ref().is_some_and(|(earlier, _)| *earlier < press)
                });
                if let Some(before) = before {
                    self.fail(&format!("{} went in before {}", self.sent[i].id, before.id));
                }
                self.sent[i].done = true;
            }
        }
        self.seen = requests.len();
    }

    /// Drains until nothing moves: no turn runs, or the model holds the one that does.
    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut quiet = 0;
        while quiet < 3 {
            let before = (self.seen, self.status.clone());
            self.drain();
            let running = self.port.inner.lock().unwrap().session.is_running();
            let rests = if running {
                self.status.run == RunState::Running
                    && (self.checking.is_some() || !self.gates.lock().unwrap().is_empty())
            } else {
                self.status.run == RunState::Idle
            };
            let rests = rests && self.missing().is_none();
            quiet = if rests && before == (self.seen, self.status.clone()) { quiet + 1 } else { 0 };
            if Instant::now() > deadline {
                if let Some(id) = self.missing() {
                    self.fail(&format!("{id} is lost"));
                }
                self.fail(&format!(
                    "does not come to rest, running: {running}, {:?}, held turns: {}, requests: {}",
                    self.status.run,
                    self.gates.lock().unwrap().len(),
                    self.seen
                ));
            }
            let _ = self.woke.recv_timeout(Duration::from_millis(1));
        }
        self.check_rows();
    }

    /// A message that has no row and did not go in: it is on its way to the model, or lost.
    fn missing(&self) -> Option<&str> {
        let kept = |id: &str| {
            self.status.outgoing.iter().any(|o| o.id == id) || self.saving.iter().any(|saved| saved.id == id)
        };
        self.sent.iter().find(|s| !s.done && !s.goal && !kept(&s.id)).map(|s| s.id.as_str())
    }

    /// What the rows say is what happens.
    fn check_rows(&mut self) {
        for i in 0..self.sent.len() {
            let sent = &self.sent[i];
            if sent.done || sent.goal || self.saving.iter().any(|s| s.id == sent.id) {
                continue;
            }
            let Some(row) = self.status.outgoing.iter().find(|o| o.id == sent.id) else {
                self.fail(&format!("{} is lost", sent.id));
            };
            let goes = match row.state {
                SendState::Held | SendState::Failed(_) => self.by_itself(&sent.id),
                _ => true,
            };
            if goes && sent.pressed.is_none() {
                self.fail(&format!("{} says that it goes by itself, and waits for a press", sent.id));
            }
            if !goes && sent.pressed.is_some() {
                // The tab is leaving the model it was sent for.
                let leaving = self.meter.switch.lock().unwrap().is_some()
                    && sent.pressed.as_ref().is_some_and(|(_, model)| *model != self.target());
                if !self.picked && !leaving && !matches!(row.state, SendState::Failed(_)) {
                    self.fail(&format!("{} was sent and is held for no reason", sent.id));
                }
                self.sent[i].pressed = None;
            }
        }
        self.picked = false;
        let paused = self.status.native_goal.as_ref().is_none_or(|g| !g.active);
        if let Some(goal) = self.sent.iter().find(|s| s.goal && !s.done && s.pressed.is_some())
            && paused
        {
            self.fail(&format!("{} was set and does not run", goal.id));
        }
    }

    fn dispatch(&mut self) {
        for id in std::mem::take(&mut self.taking) {
            let operation = self.operation();
            self.command(Command::TakeBack { operation, id });
        }
        for saved in std::mem::take(&mut self.saving) {
            let operation = self.operation();
            if saved.stopped || saved.model != self.target() {
                if let Some(sent) = self.sent.iter_mut().find(|s| s.id == saved.id) {
                    sent.pressed = None;
                }
                let unsent = vec![Unsent { id: saved.id, text: saved.text, cancelling: false }];
                self.command(Command::Adopt { operation, unsent });
            } else {
                self.command(Command::Send { operation, id: saved.id, text: saved.text });
            }
        }
    }

    /// Every automatic sending ends, but for `batch`.
    fn stopped(&mut self, batch: &[String]) {
        for saved in &mut self.saving {
            saved.stopped = true;
        }
        // The window ends a handover that waits or is written, too.
        if std::mem::take(&mut self.handover) | std::mem::take(&mut self.writing) {
            self.say_handover(false);
        }
        let inner = self.port.inner.lock().unwrap();
        for sent in &mut self.sent {
            sent.cut = inner.status.outgoing.iter().any(|o| o.id == sent.id && o.state != SendState::Held);
            if !batch.contains(&sent.id) {
                sent.pressed = None;
                // A paused goal is not resumed here.
                sent.done |= sent.goal;
            }
        }
        drop(inner);
        // Stopped, it comes back whatever the key is.
        self.checked(true);
    }

    /// Whether the pick was taken.
    fn pick(&mut self, model: &str) -> bool {
        let command = Command::Model(ModelRef { provider: "Claude".into(), id: model.into(), variant: None });
        if (self.handover || self.writing) && self.meter.target(false).unwrap().model.id != model {
            assert!(!self.port.send(command), "a model change beside a handover is refused");
            return false;
        }
        // What was sent for a change that is not made now stays, held.
        let dropped = self.meter.switch.lock().unwrap().as_ref().map(|m| m.id.clone()).filter(|m| m != model);
        // One still being saved is compared with the pick when it is sent.
        let saving = |id: &str| self.saving.iter().any(|saved| saved.id == id);
        for sent in self.sent.iter_mut().filter(|s| !s.goal && !saving(&s.id)) {
            if sent.pressed.as_ref().is_some_and(|(_, target)| Some(target) == dropped.as_ref()) {
                sent.pressed = None;
            }
        }
        self.command(command);
        // What still waits here for the model that is left is held at the next look.
        if self.meter.switch.lock().unwrap().is_some() {
            let inner = self.port.inner.lock().unwrap();
            for sent in self.sent.iter_mut().filter(|s| inner.line.iter().any(|w| w.id == s.id)) {
                sent.pressed = None;
            }
        }
        self.picked = true;
        true
    }

    /// The pane opened again: for the picked model as the window does it, or after a restart.
    fn reopen(&mut self, change: bool) {
        self.dispatch();
        // The window ends with the app, and makes no change beside a handover.
        (self.handover, self.writing) = (false, false);
        if !change {
            self.checking = None;
            // The old session ends with the app: nothing of it goes on beside the new one.
            let session = self.port.inner.lock().unwrap().session.clone();
            session.close();
            while session.is_running() {
                std::thread::yield_now();
            }
            self.drain();
            for sent in self.sent.iter_mut().filter(|s| !s.done) {
                let row = self.status.outgoing.iter().any(|o| o.id == sent.id);
                sent.done = !row && session.has_submission(&sent.id);
            }
        }
        self.drain();
        let picked = self.meter.switch.lock().unwrap().take();
        let model = picked.or(self.status.model.clone()).unwrap().id;
        let unsent = self.port.native_unsent();
        let (port, meter, woke) = port_on(&self.model.url, &self.dir, &model);
        if change {
            self.meter.transfer_to(&meter, ReplaceKind::ModelSwitch { reviewer: None });
        } else {
            self.stopped(&[]);
        }
        self.port = port.with_unsent(unsent);
        (self.meter, self.woke, self.lookup) = (meter, woke, None);
        self.gates.lock().unwrap().clear();
        self.picked = true;
    }

    fn rests(&self) -> bool {
        self.status.run == RunState::Idle && self.saving.is_empty()
    }

    fn step(&mut self, step: usize) {
        let rows = |run: &Run, pick: &dyn Fn(&Outgoing) -> bool| -> Vec<String> {
            run.status.outgoing.iter().filter(|o| pick(o)).map(|o| o.id.clone()).collect()
        };
        // Rare by chance alone: a summary once nothing waits, and a pick or a message during its check.
        let event = match (self.checking.is_some(), self.roll(23)) {
            (true, 8..=14) => 15,
            (true, 17..=19) => 0,
            (false, 0) if self.may_hand_over() => 20,
            (_, event) => event,
        };
        let said = match event {
            0..=6 => {
                let id = format!("m{step:03}z");
                let picture = self.roll(3) == 0;
                let text = if picture { with_picture(&id) } else { id.as_str().into() };
                self.press(&id, false);
                let model = self.target();
                self.saving.push(Saving { id: id.clone(), text, model, stopped: false });
                self.port.submitting(&self.saving.iter().map(|s| s.id.clone()).collect::<Vec<_>>());
                let later = self.roll(4) == 0;
                if !later {
                    self.dispatch();
                }
                format!("send {id}, picture: {picture}, saved later: {later}")
            }
            7 => {
                self.dispatch();
                "saved".into()
            }
            8 | 9 => {
                let id = format!("g{step:03}z");
                let inner = self.port.inner.lock().unwrap();
                let mut reviewer = inner.session.reviewer();
                reviewer.model = "reviewer".into();
                assert!(inner.session.request_goal(false));
                *self.meter.goal.lock().unwrap() =
                    Some(goal::Goal::start(&id, 1, reviewer).with_baseline(&inner.session));
                drop(inner);
                for old in self.sent.iter_mut().filter(|s| s.goal) {
                    old.done = true;
                }
                self.press(&id, true);
                format!("goal {id}")
            }
            10 | 11 => {
                let open = std::mem::take(&mut *self.gates.lock().unwrap());
                format!("{} turns end", open.iter().filter(|g| g.send(()).is_ok()).count())
            }
            12 => {
                self.lookup = Some(blocked_lookup(&self.port));
                "picture lookup starts".into()
            }
            13 => {
                let images = self.roll(3) > 0;
                let had = self.lookup.take().is_some_and(|l| l.send(images).is_ok());
                format!("lookup answers {images}: {had}")
            }
            14 => {
                let mut inner = self.port.inner.lock().unwrap();
                let waits = inner.picture_wait.is_some();
                if waits {
                    let over = mdshared_app::job::Job::start(|| {}, |_, _| {}).unwrap();
                    while over.running() {
                        std::thread::yield_now();
                    }
                    inner.picture_wait = Some(over);
                }
                format!("the picture check times out: {waits}")
            }
            15 => {
                let model = if self.roll(2) == 0 { "one" } else { "two" };
                let taken = self.pick(model);
                format!("pick {model}, taken: {taken}")
            }
            16 => {
                let change = self.meter.switch.lock().unwrap().is_some();
                let restart = self.roll(3) == 0;
                let done = self.rests() && change && !restart && !self.handover;
                if done || restart {
                    self.reopen(done);
                }
                format!("model change done: {done}, restart: {restart}")
            }
            17 => {
                self.command(Command::Stop);
                self.stopped(&[]);
                "Stop".into()
            }
            18 => {
                // A row's button is pressed as the row is shown now.
                self.settle();
                let queued = rows(self, &|o| o.state == SendState::Queued);
                let free = |o: &Outgoing| !self.taking.contains(&o.id);
                let held = rows(self, &|o| free(o) && o.state == SendState::Held && !self.by_itself(&o.id));
                let failed = rows(self, &|o| free(o) && matches!(o.state, SendState::Failed(_)));
                if self.status.run == RunState::Running && !queued.is_empty() {
                    let id = queued[self.roll(queued.len())].clone();
                    self.command(Command::SendNow { id });
                    // Those behind a summary that is still checked do not go without it.
                    let batch = if self.checking.is_some() { &[][..] } else { &queued };
                    self.stopped(batch);
                    format!("Stop and send now {queued:?}")
                } else if self.rests() && !held.is_empty() {
                    let id = held[self.roll(held.len())].clone();
                    // A summary is not sent while the model changes; what waits for that still goes.
                    if !(id.starts_with('s') && self.meter.switch.lock().unwrap().is_some()) {
                        self.press(&id, false);
                    }
                    self.command(Command::SendNow { id: id.clone() });
                    format!("Send now {id}")
                } else if !failed.is_empty() {
                    let id = failed[self.roll(failed.len())].clone();
                    // Refused while a message sent before it is still being saved.
                    let refused = !self.saving.is_empty();
                    if !refused {
                        self.press(&id, false);
                    }
                    let operation = self.operation();
                    self.command(Command::Resend { operation, id: id.clone() });
                    format!("Send again {id}, refused: {refused}")
                } else {
                    "nothing to send now".into()
                }
            }
            19 => {
                if self.end_summary() {
                    "the summary ends".into()
                } else {
                    let may = !self.handover && self.meter.handover_refused().is_none();
                    if may {
                        self.handover = true;
                        self.say_handover(!self.meter.sends_wait.load(std::sync::atomic::Ordering::Acquire));
                    }
                    format!("handover: {may}")
                }
            }
            20 | 21 => {
                if self.checking.is_some() {
                    let good = self.roll(2) == 0;
                    self.checked(good);
                    format!("the summary's key is good: {good}")
                } else if self.may_hand_over() {
                    format!("summary {}", self.send_summary(step))
                } else {
                    "no summary".into()
                }
            }
            _ => {
                let all = rows(self, &|o| o.state != SendState::Sending && !self.taking.contains(&o.id));
                if all.is_empty() {
                    "nothing to take back".into()
                } else {
                    let id = all[self.roll(all.len())].clone();
                    let later = self.roll(2) == 0;
                    if later {
                        self.port.hold_back(&id);
                        self.taking.push(id.clone());
                        // One the turn took in the meantime is on its way. Not one that a Stop the window has
                        // not seen the end of gave back: only "Stop and send now" would have sent it again.
                        let inner = self.port.inner.lock().unwrap();
                        let held = inner
                            .status
                            .outgoing
                            .iter()
                            .any(|o| o.id == id && matches!(o.state, SendState::Held | SendState::Failed(_)));
                        if let Some(sent) =
                            self.sent.iter_mut().find(|s| s.id == id && (held || s.cut && inner.stopping))
                        {
                            sent.pressed = None;
                        }
                    } else {
                        let operation = self.operation();
                        self.command(Command::TakeBack { operation, id: id.clone() });
                    }
                    format!("Take back {id}, saved later: {later}")
                }
            }
        };
        self.trace.push(said);
    }

    fn run(mut self) {
        self.settle();
        for step in 0..40 {
            self.step(step);
            // Often the next press comes before the window has looked again.
            if self.roll(4) > 0 {
                self.settle();
            }
        }
        // Everything that says it goes by itself does, once nothing holds it back.
        self.trace.push("the end".into());
        self.settle();
        self.dispatch();
        self.settle();
        if self.meter.switch.lock().unwrap().is_some() {
            let here = self.status.model.clone().unwrap().id;
            self.pick(&here);
            self.settle();
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(lookup) = self.lookup.take() {
                let _ = lookup.send(true);
            }
            for gate in std::mem::take(&mut *self.gates.lock().unwrap()) {
                let _ = gate.send(());
            }
            self.end_summary();
            self.checked(true);
            self.settle();
            let Some(left) = self.sent.iter().find(|s| !s.done && s.pressed.is_some()) else { break };
            if Instant::now() > deadline {
                self.fail(&format!("{} was sent and never goes", left.id));
            }
        }
        if !self.status.native_line.is_empty() {
            self.fail("the line is not empty at the end");
        }
    }
}

#[test]
fn whatever_the_order_of_events_messages_go_in_order_and_never_after_stop() {
    let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let (first, runs) = match (number("CS_ORDER_SEED"), number("CS_ORDER_RUNS")) {
        (None, runs) => (0, runs.unwrap_or(25)),
        (Some(seed), runs) => (seed, runs.unwrap_or(1)),
    };
    for seed in first..first + runs {
        Run::new(seed).run();
    }
}
