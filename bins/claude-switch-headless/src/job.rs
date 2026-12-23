//! One job: the session's events turned into Claude Code's, prompts from stdin into turns or into
//! the running one, every ask declined, and an end that leaves nothing running.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::time::{Duration, Instant};

use claude_switch_agent::mcp::ServerState;
use claude_switch_agent::tools::shells::Ending;
use claude_switch_agent::{End, Event, Failure, Session, Usage, Wake};
use serde_json::{Value, json};

use crate::args::Args;
use crate::output::Out;
use crate::{Stop, exit, input};

/// What the main loop waits for.
pub enum Msg {
    /// The session has events.
    Wake,
    Line(String),
    /// Stdin could not be read as lines of text.
    BadInput(String),
    /// Stdin closed.
    Eof,
    /// Ctrl+C, a signal, or the end of the program that started this one.
    Cancel(&'static str),
    StdoutClosed,
}

/// How many lines of stdin may be under way: read, and not yet in the conversation. The reader
/// waits behind them, so that a flood of input stays in the pipe.
const LINES: usize = 32;

/// What the main loop reads.
pub struct Inbox {
    msgs: Receiver<Msg>,
    lines: Receiver<()>,
    /// A wake is under way: one is enough for any number of events.
    awake: Arc<AtomicBool>,
    /// Lines of stdin that were read, and those of them that the main loop has taken.
    read: Arc<AtomicUsize>,
    taken: Cell<usize>,
    /// Lines put back whose places are free already ([`Self::line_done`]).
    freed: Cell<usize>,
    /// Messages that were taken and put back: the next ones.
    kept: RefCell<VecDeque<Msg>>,
}

/// Where the program's threads write to it.
#[derive(Clone)]
pub struct Mailbox {
    msgs: Sender<Msg>,
    lines: SyncSender<()>,
    awake: Arc<AtomicBool>,
    read: Arc<AtomicUsize>,
}

pub fn inbox() -> (Mailbox, Inbox) {
    let (tx, msgs) = mpsc::channel();
    let (line, lines) = mpsc::sync_channel(LINES);
    let (awake, read) = (Arc::<AtomicBool>::default(), Arc::<AtomicUsize>::default());
    (
        Mailbox { msgs: tx, lines: line, awake: awake.clone(), read: read.clone() },
        Inbox { msgs, lines, awake, read, taken: Cell::new(0), freed: Cell::new(0), kept: RefCell::default() },
    )
}

impl Mailbox {
    pub fn send(&self, msg: Msg) {
        let _ = self.msgs.send(msg);
    }

    /// A line of stdin; waits while [`LINES`] are under way.
    pub fn line(&self, line: String) {
        self.read.fetch_add(1, Ordering::SeqCst);
        let _ = self.lines.send(());
        self.send(Msg::Line(line));
    }

    pub fn waker(&self) -> Wake {
        let this = self.clone();
        Arc::new(move || {
            if !this.awake.swap(true, Ordering::SeqCst) {
                this.send(Msg::Wake);
            }
        })
    }
}

impl Inbox {
    /// The next message; a timeout when there is none by `until`.
    pub fn next(&self, until: Option<Instant>) -> Result<Msg, RecvTimeoutError> {
        let kept = self.kept.borrow_mut().pop_front();
        let msg = match (kept, until) {
            (Some(msg), _) => msg,
            (None, Some(t)) => self.msgs.recv_timeout(t.saturating_duration_since(Instant::now()))?,
            (None, None) => self.msgs.recv().map_err(|_| RecvTimeoutError::Disconnected)?,
        };
        if matches!(msg, Msg::Line(_)) {
            self.taken.set(self.taken.get() + 1);
        }
        if matches!(msg, Msg::Wake) {
            // Before the events are taken: one that comes from here on wakes again.
            self.awake.store(false, Ordering::SeqCst);
        }
        Ok(msg)
    }

    /// The lines of stdin that were read by now, also one the reader still waits with: each gives
    /// its place free as it is taken here. What the reader brings after that, and the other
    /// messages, stay.
    fn read_so_far(&self) -> Vec<String> {
        let all = self.read.load(Ordering::SeqCst);
        let (mut lines, mut others) = (Vec::new(), VecDeque::new());
        while self.taken.get() < all {
            match self.next(Some(Instant::now() + WIND_UP)) {
                Ok(Msg::Line(line)) => {
                    self.line_done();
                    lines.push(line);
                }
                Ok(other) => others.push_back(other),
                Err(_) => break,
            }
        }
        let mut kept = self.kept.borrow_mut();
        others.append(&mut kept);
        *kept = others;
        lines
    }

    /// Lines that [`Self::read_so_far`] gave come next after all.
    fn put_back(&self, lines: impl DoubleEndedIterator<Item = String>) {
        for line in lines.rev() {
            self.taken.set(self.taken.get() - 1);
            self.freed.set(self.freed.get() + 1);
            self.kept.borrow_mut().push_front(Msg::Line(line));
        }
    }

    /// A line is dealt with: the reader may bring another.
    pub fn line_done(&self) {
        match self.freed.get() {
            0 => _ = self.lines.try_recv(),
            n => self.freed.set(n - 1),
        }
    }
}

/// How long a stopped turn may take to wind up before the result is written without it.
const WIND_UP: Duration = Duration::from_secs(5);

pub struct Job<'a> {
    session: Session,
    out: &'a Out,
    args: &'a Args,
    inbox: &'a Inbox,
    /// Where the model's prices are looked up (Config::catalogue).
    catalogue: String,
    /// The messages sent and not yet in the conversation, by submission id.
    sent: HashMap<String, Sent>,
    turn: Option<Turn>,
    /// A message's text and reasoning, gathered until it is whole.
    text: String,
    thought: String,
    message: String,
    /// What the job's model calls cost so far, when the catalogue knows a price.
    cost: Option<f64>,
    /// Background commands whose end the model has read, or been told.
    told: HashSet<String>,
    /// BashOutput calls under way, and the command each reads.
    reading: HashMap<String, (String, bool)>,
    running_shells: Vec<String>,
    /// Since when the job waits for background commands only.
    waiting: Option<Instant>,
    /// The background commands were ended for running too long after the turn.
    outwaited: bool,
    closed: bool,
    prompted: bool,
    last: Option<i32>,
    /// The last turn failed, met a limit or was stopped: only a prompt goes on after it.
    failed: bool,
    /// A prompt that is about to be sent.
    in_hand: Option<input::Message>,
    /// What there is to say of the job itself while no turn follows: it waits for the next one, so
    /// that a result stays the last event.
    held: Vec<Value>,
}

struct Sent {
    uuid: Option<String>,
    /// It came as a line of stdin; otherwise it is this program's own.
    line: bool,
}

/// What the result event of a turn says.
struct Turn {
    started: Instant,
    uuids: Vec<String>,
    /// Prompts that came back: the turn's own when it was refused, then those that waited behind it.
    unsent: Vec<Sent>,
    /// The turn has begun with its prompt, or that was this program's own.
    begun: bool,
    /// The answer since the last tool call.
    answer: Vec<String>,
    /// Model calls, failed ones too.
    calls: u32,
    usage: Usage,
    denied: Vec<Value>,
}

impl Turn {
    fn new() -> Turn {
        Turn {
            started: Instant::now(),
            uuids: Vec::new(),
            unsent: Vec::new(),
            begun: false,
            answer: Vec::new(),
            calls: 0,
            usage: Usage::default(),
            denied: Vec::new(),
        }
    }
}

impl<'a> Job<'a> {
    pub fn new(session: Session, out: &'a Out, args: &'a Args, inbox: &'a Inbox) -> Job<'a> {
        let catalogue = session.catalogue().to_owned();
        Job {
            session,
            out,
            args,
            inbox,
            catalogue,
            sent: HashMap::new(),
            turn: None,
            text: String::new(),
            thought: String::new(),
            message: String::new(),
            cost: None,
            told: HashSet::new(),
            reading: HashMap::new(),
            running_shells: Vec::new(),
            waiting: None,
            outwaited: false,
            closed: false,
            prompted: false,
            last: None,
            failed: false,
            in_hand: None,
            held: Vec::new(),
        }
    }

    /// Runs the job to its end and gives the exit code. `deadline` is the job's time limit.
    pub fn run(mut self, deadline: Option<Instant>) -> i32 {
        self.init();
        loop {
            self.events();
            if self.at_rest()
                && let Some(code) = self.rest()
            {
                return code;
            }
            // Looked at on every pass: an inbox that is never empty must not hold off a limit.
            let now = Instant::now();
            if deadline.is_some_and(|d| now >= d) {
                let limit = self.args.timeout.unwrap_or_default().as_secs();
                let why = format!("The job was stopped at its time limit of {limit} seconds.");
                return self.stop(Stop::new("time_limit", exit::LIMIT, why));
            }
            let mut wait = self.waiting.map(|since| since + self.args.background_wait);
            if wait.is_some_and(|w| now >= w) {
                (self.waiting, wait) = (None, None);
                self.outwaited = true;
                self.session.end_shells();
            }
            match self.inbox.next([deadline, wait].into_iter().flatten().min()) {
                Ok(Msg::Wake) | Err(RecvTimeoutError::Timeout) => {}
                Ok(Msg::Line(line)) if line.trim().is_empty() => self.inbox.line_done(),
                Ok(Msg::Line(line)) => match input::message(&line) {
                    Ok(m) if m.prompt.pictures.is_empty() || self.session.supports_images() => {
                        self.prompted = true;
                        self.in_hand = Some(m);
                        self.hand_over();
                    }
                    Ok(_) => return self.stop(Stop::input("The selected model does not support pictures.")),
                    Err(why) => return self.stop(Stop::input(why)),
                },
                Ok(Msg::BadInput(why)) => return self.stop(Stop::input(why)),
                Ok(Msg::Eof) => {
                    self.closed = true;
                    if !self.prompted {
                        return self.stop(Stop::input("Stdin closed before a prompt came."));
                    }
                }
                Ok(Msg::Cancel(why)) => return self.stop(Stop::new("cancelled", exit::CANCELLED, why)),
                Ok(Msg::StdoutClosed) => {
                    let why = "Nobody reads stdout any more, so the job was stopped.";
                    return self.stop(Stop::new("stdout_closed", exit::STDOUT_CLOSED, why));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return self.stop(Stop::new("internal", exit::FAILED, "The job lost its input."));
                }
            }
        }
    }

    /// Sends the prompt in hand. What happened before it came is told first, also what happens
    /// until the session has it: a turn that failed gives it back with the ones before it.
    fn hand_over(&mut self) {
        loop {
            self.events();
            let Some(m) = self.in_hand.take() else { return };
            if self.send(m.prompt.clone(), Sent { uuid: m.uuid.clone(), line: true }) {
                return;
            }
            self.in_hand = Some(m);
        }
    }

    /// No turn runs and none is about to.
    fn at_rest(&self) -> bool {
        self.turn.is_none() && self.sent.is_empty()
    }

    /// Between turns: tells the model of background commands that ended, waits for those that
    /// run, and ends the job once stdin has closed. After a turn that did not end well the job
    /// does not go on by itself and waits for no command: the model hears of them after the next
    /// prompt's turn.
    fn rest(&mut self) -> Option<i32> {
        if !self.prompted {
            return None;
        }
        if self.failed {
            return self.closed.then_some(self.last.unwrap_or(exit::FAILED));
        }
        let (mut ended, mut ids) = (Vec::new(), Vec::new());
        for s in self.session.shells() {
            if let Some((how, _)) = &s.ended
                && self.told.insert(s.id.clone())
            {
                let how = match how {
                    Ending::Exit(code) => format!("finished with exit code {code}"),
                    Ending::Killed if self.outwaited => format!(
                        "was ended: it still ran {} seconds after your turn",
                        self.args.background_wait.as_secs()
                    ),
                    Ending::Killed | Ending::Expired | Ending::Lost => "was ended".to_owned(),
                    Ending::Unread => "ended, but its result cannot be read".to_owned(),
                    Ending::Failed(why) => format!("could not be waited for: {why}"),
                };
                ended.push(format!("The background command {} ({}) {how}.", s.id, s.title));
                ids.push(s.id);
            }
        }
        if !ended.is_empty() {
            self.waiting = None;
            let text = format!(
                "<task-notification>\n{}\nBashOutput reads what a command wrote.\n</task-notification>\n\nGo on with \
                 the job. If it is done, give your final report.",
                ended.join("\n")
            );
            // Not the user's words: the calls since the last prompt still count (`--max-turns`).
            self.sent.insert(self.session.send_notice(text, ids), Sent { uuid: None, line: false });
            return None;
        }
        if !self.running_shells.is_empty() {
            self.waiting.get_or_insert_with(Instant::now);
            return None;
        }
        self.waiting = None;
        self.closed.then_some(self.last.unwrap_or(exit::OK))
    }

    /// `false` when a turn has ended meanwhile, and nothing was sent: its events come first.
    fn send(&mut self, prompt: claude_switch_agent::Prompt, sent: Sent) -> bool {
        self.waiting = None;
        let id = sent.uuid.clone().unwrap_or_else(|| format!("msg_{}", uuid::Uuid::new_v4()));
        if let Some(why) = self.duplicate(&id) {
            self.reject_duplicate(&id, why);
            self.dealt_with(&sent);
            return true;
        }
        match self.session.send_after_ends(id.clone(), prompt) {
            None => return false,
            Some(true) => _ = self.sent.insert(id, sent),
            Some(false) => {
                self.reject_duplicate(&id, "was already recorded");
                self.dealt_with(&sent);
            }
        }
        true
    }

    /// Why a prompt with this ID can never be accepted.
    fn duplicate(&self, id: &str) -> Option<&'static str> {
        if self.sent.contains_key(id) {
            return Some("is still waiting");
        }
        self.session.has_submission(id).then_some("was already recorded")
    }

    fn reject_duplicate(&mut self, id: &str, reason: &str) {
        let stop = Stop::new(
            "duplicate_uuid",
            exit::USAGE,
            format!("Prompt UUID {id:?} {reason}. To retry, send a new UUID."),
        );
        if self.at_rest() {
            self.last = Some(stop.code);
        }
        self.emit_result(Turn::new(), Some(stop), None, Some(id));
    }

    fn event_out(&self, kind: &str, mut event: Value) {
        event["type"] = json!(kind);
        event["session_id"] = json!(self.session.id());
        self.out.event(event);
    }

    fn init(&self) {
        let servers: Vec<Value> =
            self.session.mcp().into_iter().map(|s| json!({"name": s.name, "status": "pending"})).collect();
        self.event_out(
            "system",
            json!({
                "subtype": "init", "cwd": self.session.cwd(), "model": self.args.model,
                "permissionMode": self.args.mode.name(), "tools": self.session.tool_names(),
                "mcp_servers": servers, "version": env!("CARGO_PKG_VERSION"),
            }),
        );
    }

    fn events(&mut self) {
        for event in self.session.drain() {
            self.event(event);
        }
    }

    fn turn(&mut self) -> &mut Turn {
        self.turn.get_or_insert_with(Turn::new)
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Taken(id) => {
                self.flush();
                if let Some(sent) = self.sent.remove(&id) {
                    self.dealt_with(&sent);
                    let turn = self.turn();
                    turn.begun = true;
                    turn.uuids.extend(sent.uuid);
                    for event in std::mem::take(&mut self.held) {
                        self.event_out("system", event);
                    }
                    self.shells();
                }
            }
            Event::Text { message, text } => {
                if message != self.message || !self.thought.is_empty() {
                    self.flush();
                }
                self.message = message;
                self.text.push_str(&text);
            }
            Event::Reasoning { message, text } => {
                if message != self.message || !self.text.is_empty() {
                    self.flush();
                }
                self.message = message;
                self.thought.push_str(&text);
            }
            Event::ToolCall { message, id, name, input } => {
                self.flush();
                self.turn().answer.clear();
                self.note_shell_read(&id, &name, &input);
                let input = if input.is_object() { input } else { json!({"invalid": input}) };
                self.assistant(&message, json!({"type": "tool_use", "id": id, "name": name, "input": input}));
            }
            Event::ToolResult { id, output, is_error } => {
                self.flush();
                if let Some((shell, kill)) = self.reading.remove(&id)
                    && !is_error
                    && (kill || (output.starts_with("Status: ") && !output.starts_with("Status: running")))
                {
                    self.told.insert(shell);
                    if kill {
                        self.shells();
                    }
                }
                let block = json!({"type": "tool_result", "tool_use_id": id, "content": output, "is_error": is_error});
                self.event_out(
                    "user",
                    json!({"message": {"role": "user", "content": [block]}, "parent_tool_use_id": null}),
                );
            }
            Event::Usage(u) | Event::OtherUsage(u) => {
                let turn = self.turn();
                turn.usage = turn.usage.plus(u);
                if let Some(usd) = claude_switch_agent::probe::estimate_cost(&self.catalogue, &self.args.model, &u) {
                    *self.cost.get_or_insert(0.0) += usd;
                }
            }
            Event::Shells => self.shells(),
            Event::Mcp => self.mcp(),
            Event::Unsent(prompts) => {
                for prompt in prompts {
                    if let Some(sent) = self.sent.remove(&prompt.id) {
                        self.dealt_with(&sent);
                        if sent.line {
                            self.turn().unsent.push(sent);
                        } else {
                            self.turn().begun = true;
                        }
                    }
                }
            }
            Event::Calling => self.turn().calls += 1,
            Event::Warning(text) => self.system(json!({"subtype": "warning", "message": text})),
            Event::Retry(r) => self.event_out(
                "system",
                json!({"subtype": "api_retry", "attempt": r.attempt, "max_retries": r.max, "error": r.error}),
            ),
            Event::Declined { id, name, input, parent } => {
                let mut denial = json!({"tool_name": name, "tool_use_id": id, "tool_input": input});
                if let Some(parent) = parent {
                    denial["parent_tool_use_id"] = json!(parent);
                }
                self.turn().denied.push(denial);
            }
            // Nothing asks or wakes here (`setup::config`), and nobody names the session.
            // A wait for a busy gateway is an `api_retry` too.
            Event::Ask { .. }
            | Event::Children
            | Event::Title(_)
            | Event::NextPrompt(_)
            | Event::Woke
            | Event::Busy(_)
            | Event::ContextWindowLowered { .. } => {}
            Event::Idle(end) => {
                self.flush();
                // A background command's start or end that came with the turn's last step.
                self.shells();
                let gives_back = end.gives_back();
                let (stop, text) = match end {
                    End::Done => (None, None),
                    End::TurnLimit => {
                        let n = self.args.max_turns.unwrap_or(claude_switch_agent::config::DEFAULT_MAX_TURNS);
                        let why = format!("The turn was stopped at its limit of {n} model calls.");
                        (Some(Stop::new("turn_limit", exit::LIMIT, why)), Some("error_max_turns"))
                    }
                    End::Stopped => (Some(Stop::new("cancelled", exit::CANCELLED, "The turn was stopped.")), None),
                    End::Failed { kind, message } => (Some(failed(kind, message)), None),
                };
                if stop.is_some() {
                    if gives_back || !self.turn().unsent.is_empty() {
                        self.give_back_read();
                    }
                    if self.sent.is_empty() {
                        // The job waits for no command after this. The next turn names them again.
                        self.no_tasks();
                    }
                }
                self.result(stop, text);
            }
        }
    }

    /// Writes the gathered reasoning and text as whole blocks.
    fn flush(&mut self) {
        let message = std::mem::take(&mut self.message);
        let thought = std::mem::take(&mut self.thought);
        if !thought.is_empty() {
            self.assistant(&message, json!({"type": "thinking", "thinking": thought, "signature": ""}));
        }
        let text = std::mem::take(&mut self.text);
        if !text.trim().is_empty() {
            self.assistant(&message, json!({"type": "text", "text": text}));
            self.turn().answer.push(text);
        }
    }

    fn assistant(&self, message: &str, block: Value) {
        self.event_out(
            "assistant",
            json!({
                "message": {"id": message, "type": "message", "role": "assistant", "model": self.args.model,
                            "content": [block]},
                "parent_tool_use_id": null,
            }),
        );
    }

    /// The model reads a background command's end itself when it asks for its output, or ends it.
    fn note_shell_read(&mut self, call: &str, name: &str, input: &Value) {
        if let (true, Some(shell)) = (name == "BashOutput", input["bash_id"].as_str()) {
            self.reading.insert(call.to_owned(), (shell.to_owned(), false));
        } else if let (true, Some(shell)) = (name == "KillShell", input["shell_id"].as_str()) {
            self.reading.insert(call.to_owned(), (shell.to_owned(), true));
        }
    }

    /// The lines already read when a turn failed go back, after the prompts that the session gave
    /// back: they were written before anybody could know of the failure, and none may overtake those.
    /// One whose ID is used is refused here as [`Self::send`] would have: it cannot be sent again.
    fn give_back_read(&mut self) {
        let in_hand = self.in_hand.take().map(|m| m.uuid);
        let mut lines = self.inbox.read_so_far().into_iter();
        if in_hand.is_some() {
            // Only now: the reader brings no further line before those read so far are counted.
            self.inbox.line_done();
        }
        let mut uuids: Vec<_> = in_hand.into_iter().collect();
        while let Some(line) = lines.next() {
            if line.trim().is_empty() {
                continue;
            }
            match input::message(&line) {
                Ok(m) if m.prompt.pictures.is_empty() || self.session.supports_images() => uuids.push(m.uuid),
                // It ends the job, as it would have in its turn.
                _ => {
                    self.inbox.put_back(std::iter::once(line).chain(lines.by_ref()).collect::<Vec<_>>().into_iter());
                }
            }
        }
        for uuid in uuids {
            if let Some(id) = &uuid {
                let waits = self.turn().unsent.iter().any(|s| s.uuid.as_ref() == Some(id));
                if let Some(why) = if waits { Some("is still waiting") } else { self.duplicate(id) } {
                    self.reject_duplicate(id, why);
                    continue;
                }
            }
            self.turn().unsent.push(Sent { uuid, line: true });
        }
    }

    /// An event about the job itself. After a result it waits for the next turn, if one comes.
    fn system(&mut self, event: Value) {
        if self.last.is_some() && self.at_rest() {
            self.held.push(event);
        } else {
            self.event_out("system", event);
        }
    }

    fn no_tasks(&mut self) {
        if !self.running_shells.is_empty() {
            self.running_shells.clear();
            self.event_out("system", json!({"subtype": "background_tasks_changed", "tasks": []}));
        }
    }

    /// Says which background commands run, when that changed.
    fn shells(&mut self) {
        if self.failed && self.at_rest() {
            return;
        }
        let running: Vec<_> = self.session.shells().into_iter().filter(|s| s.ended.is_none()).collect();
        let ids: Vec<String> = running.iter().map(|s| s.id.clone()).collect();
        if ids == self.running_shells {
            return;
        }
        self.running_shells = ids;
        let tasks: Vec<Value> = running
            .into_iter()
            .map(|s| json!({"task_id": s.id, "task_type": "local_bash", "description": s.title}))
            .collect();
        self.event_out("system", json!({"subtype": "background_tasks_changed", "tasks": tasks}));
    }

    fn mcp(&mut self) {
        let servers: Vec<Value> = self
            .session
            .mcp()
            .into_iter()
            .map(|s| match s.state {
                ServerState::Pending => json!({"name": s.name, "status": "pending"}),
                ServerState::Ready { tools } => json!({"name": s.name, "status": "connected", "tools": tools}),
                ServerState::Failed(why) => {
                    self.out.say(&format!("The MCP server {} did not start: {why}", s.name));
                    json!({"name": s.name, "status": "failed", "error": why})
                }
            })
            .collect();
        self.system(json!({"subtype": "mcp_status", "mcp_servers": servers, "tools": self.session.tool_names()}));
    }

    /// The turn's result event.
    fn result(&mut self, stop: Option<Stop>, subtype: Option<&str>) {
        let turn = self.turn.take().unwrap_or_else(Turn::new);
        self.last = Some(stop.as_ref().map_or(exit::OK, |s| s.code));
        self.failed = stop.is_some();
        self.emit_result(turn, stop, subtype, None);
    }

    fn emit_result(&self, turn: Turn, stop: Option<Stop>, subtype: Option<&str>, rejected_uuid: Option<&str>) {
        let u = turn.usage;
        let mut event = json!({
            "subtype": subtype.unwrap_or(if stop.is_some() { "error_during_execution" } else { "success" }),
            "is_error": stop.is_some(),
            "result": stop.as_ref().map_or_else(|| turn.answer.join("\n\n"), |s| s.message.clone()),
            "num_turns": turn.calls,
            "duration_ms": u64::try_from(turn.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "total_cost_usd": self.cost,
            "usage": {"input_tokens": u.uncached(), "output_tokens": u.output},
            "permission_denials": turn.denied,
            "user_message_uuids": turn.uuids,
        });
        // Left out when the endpoint did not report them: not reported is not none.
        for (name, count) in [("cache_creation_input_tokens", u.cache_write), ("cache_read_input_tokens", u.cache_read)]
        {
            if let Some(n) = count {
                event["usage"][name] = json!(n);
            }
        }
        if let Some(s) = &stop {
            event["error_kind"] = json!(s.kind);
            self.out.say(&s.message);
        }
        if !turn.unsent.is_empty() {
            event["unsent_user_messages"] = turn.unsent.len().into();
            let waiting = turn.unsent.len() - usize::from(!turn.begun);
            if !turn.begun {
                self.out.say("The prompt was not sent.");
            }
            match waiting {
                0 => {}
                1 => self.out.say("1 waiting prompt was not sent."),
                n => self.out.say(&format!("{n} waiting prompts were not sent.")),
            }
            // Only those that came with one: the count is of all.
            let uuids: Vec<_> = turn.unsent.into_iter().filter_map(|s| s.uuid).collect();
            if !uuids.is_empty() {
                event["unsent_user_message_uuids"] = uuids.into();
            }
        }
        if let Some(id) = rejected_uuid {
            event["rejected_user_message_uuid"] = json!(id);
        }
        self.event_out("result", event);
    }

    fn dealt_with(&self, sent: &Sent) {
        if sent.line {
            self.inbox.line_done();
        }
    }

    /// Stops what runs, waits for it to wind up, and writes the last result.
    fn stop(mut self, stop: Stop) -> i32 {
        self.session.stop();
        self.session.end_shells();
        let until = Instant::now() + WIND_UP;
        loop {
            let running = self.session.is_running();
            for event in self.session.drain() {
                self.stopping_event(event);
            }
            let left = until.saturating_duration_since(Instant::now());
            if !running || left.is_zero() {
                break;
            }
            let _ = self.inbox.next(Some(Instant::now() + left.min(Duration::from_millis(50))));
        }
        self.flush();
        if stop.kind == "cancelled" && self.last.is_some() && self.at_rest() && self.running_shells.is_empty() {
            return stop.code;
        }
        self.no_tasks();
        let code = stop.code;
        let subtype = (stop.kind == "time_limit").then_some("error_timeout");
        self.result(Some(stop), subtype);
        code
    }

    fn stopping_event(&mut self, event: Event) {
        // Keep the boundaries of completed turns. The result below stands for the stopped turn's.
        if !matches!(event, Event::Idle(End::Stopped)) {
            self.event(event);
        }
    }
}

fn failed(kind: Failure, message: String) -> Stop {
    let (kind, code, fallback) = match kind {
        Failure::Auth => ("auth", exit::FAILED, "The endpoint refused the key."),
        Failure::ContextFull => ("context_full", exit::FAILED, "The conversation no longer fits the model."),
        Failure::Exhausted => ("usage_limit", exit::USAGE_LIMIT, "The endpoint's account is out of usage or credits."),
        Failure::Other => ("provider", exit::FAILED, "The model call failed."),
    };
    Stop::new(kind, code, if message.trim().is_empty() { fallback.to_owned() } else { message })
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_agent::{Config, Format, Secret, event::Unsent};

    fn with_job(test: impl FnOnce(Job<'_>, &dyn Fn() -> Vec<Value>)) {
        with_job_at("http://127.0.0.1:1", test);
    }

    fn with_job_at(base_url: &str, test: impl FnOnce(Job<'_>, &dyn Fn() -> Vec<Value>)) {
        let (_mail, inbox) = inbox();
        with_inbox(&inbox, base_url, test);
    }

    fn with_inbox(inbox: &Inbox, base_url: &str, test: impl FnOnce(Job<'_>, &dyn Fn() -> Vec<Value>)) {
        let (out, read) = Out::capture();
        let crate::args::Parsed::Run(args) = crate::args::parse(
            ["--model", "test", "--base-url", base_url, "--api-format", "anthropic"].into_iter().map(str::to_owned),
        )
        .unwrap() else {
            panic!("expected run arguments");
        };
        let mut config = Config::new(Format::Anthropic, base_url, Secret::default(), "test");
        config.claude_home = None;
        let dir = std::env::temp_dir().join(format!("cs-headless-job-{}", uuid::Uuid::new_v4()));
        config.cwd = dir.clone();
        let session = Session::open_file("test", config, &dir.join("test.jsonl"), Arc::new(|| ())).unwrap();
        test(Job::new(session, &out, &args, inbox), &read);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn pending(job: &mut Job<'_>, id: &str, uuid: &str) {
        job.sent.insert(id.into(), Sent { uuid: Some(uuid.into()), line: false });
    }

    #[test]
    fn a_returned_submission_does_not_acknowledge_the_next_uuid() {
        with_job(|mut job, _| {
            pending(&mut job, "first", "u1");
            pending(&mut job, "second", "u2");
            job.event(Event::Unsent(vec![Unsent { id: "first".into(), text: "test".into() }]));
            job.event(Event::Idle(End::Failed { kind: Failure::Other, message: String::new() }));
            job.event(Event::Taken("second".into()));
            assert_eq!(job.turn().uuids, ["u2"]);
            assert!(job.sent.is_empty());
        });
    }

    #[test]
    fn input_on_a_resumed_undo_requires_confirmation() {
        use claude_switch_agent::fake::{self, FakeModel};

        let model = FakeModel::start(vec![fake::anthropic_turn(&["First."], &[], Default::default())]);
        with_job_at(&model.url, |mut job, read| {
            let first = job.session.send("First prompt");
            let until = Instant::now() + Duration::from_secs(20);
            while job.session.is_running() {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(10));
            }
            job.session.drain();
            let staged = job.session.stage_undo(&first, false).unwrap();
            job.send("Unchecked prompt".into(), Sent { uuid: Some("u2".into()), line: false });
            for event in job.session.drain() {
                job.event(event);
            }
            let result = read().into_iter().find(|event| event["type"] == "result").unwrap();
            assert_eq!(result["is_error"], true);
            assert!(result.to_string().contains("Confirm the staged undo"));
            assert!(job.sent.is_empty());
            assert_eq!(job.session.staged(), Some(staged));
            assert_eq!(model.model_requests().len(), 1);
        });
    }

    #[test]
    fn stopping_keeps_completed_turn_results_separate() {
        with_job(|mut job, read| {
            pending(&mut job, "first", "u1");
            pending(&mut job, "second", "u2");
            job.stopping_event(Event::Taken("first".into()));
            job.stopping_event(Event::Idle(End::Done));
            job.stopping_event(Event::Taken("second".into()));
            job.stopping_event(Event::Idle(End::Stopped));
            job.stop(Stop::new("time_limit", exit::LIMIT, "time limit"));
            let results: Vec<_> = read().into_iter().filter(|event| event["type"] == "result").collect();
            assert_eq!(results.len(), 2);
            assert_eq!(results[0]["subtype"], "success");
            assert_eq!(results[0]["user_message_uuids"], json!(["u1"]));
            assert_eq!(results[1]["subtype"], "error_timeout");
            assert_eq!(results[1]["user_message_uuids"], json!(["u2"]));
        });
    }

    #[test]
    fn cancellation_after_a_queued_completion_emits_one_result() {
        use claude_switch_agent::fake::{self, FakeModel};

        let model = FakeModel::start(vec![fake::anthropic_turn(&["Done."], &[], Default::default())]);
        with_job_at(&model.url, |mut job, read| {
            job.send("go".into(), Sent { uuid: Some("u1".into()), line: false });
            let until = Instant::now() + Duration::from_secs(20);
            while job.session.is_running() {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(10));
            }
            let code = job.stop(Stop::new("cancelled", exit::CANCELLED, "cancelled"));
            assert_eq!(code, exit::CANCELLED);
            let results: Vec<_> = read().into_iter().filter(|event| event["type"] == "result").collect();
            assert_eq!(results.len(), 1);
            assert_eq!(results[0]["subtype"], "success");
            assert_eq!(results[0]["user_message_uuids"], json!(["u1"]));
        });
    }

    #[test]
    fn cancellation_while_waiting_for_another_prompt_keeps_the_result_already_emitted() {
        with_job(|mut job, read| {
            pending(&mut job, "first", "u1");
            job.event(Event::Taken("first".into()));
            job.event(Event::Idle(End::Done));
            assert_eq!(read().iter().filter(|event| event["type"] == "result").count(), 1);

            let code = job.stop(Stop::new("cancelled", exit::CANCELLED, "cancelled"));
            assert_eq!(code, exit::CANCELLED);
            assert!(read().is_empty());
        });
    }

    /// Lines that were read when the turn failed do not overtake the ones it gave back: neither
    /// one in the inbox, nor the one the reader still waits with.
    #[test]
    fn a_line_already_read_goes_back_with_the_ones_before_it() {
        let user = |uuid: String| {
            json!({"type": "user", "uuid": uuid, "message": {"role": "user", "content": "go"}}).to_string()
        };
        for bad in [false, true] {
            let (mail, inbox) = inbox();
            let reader = mail.clone();
            let lines: Vec<String> = (0..LINES + 2).map(|i| user(format!("u{i}"))).collect();
            let more = std::thread::spawn(move || {
                for (i, line) in lines.into_iter().enumerate() {
                    if i == 5 {
                        // Of another kind, between them.
                        reader.send(Msg::Wake);
                    }
                    reader.line(if bad && i == LINES { "not a prompt".into() } else { line });
                }
            });
            // All but the last are under way or in the inbox, and the reader waits with that.
            let until = Instant::now() + Duration::from_secs(20);
            while inbox.read.load(Ordering::SeqCst) < LINES + 1 {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            with_inbox(&inbox, "http://127.0.0.1:1", |mut job, read| {
                let mut waiting = Vec::new();
                while waiting.len() < 3 {
                    if let Msg::Line(line) = job.inbox.next(None).unwrap() {
                        let uuid = input::message(&line).unwrap().uuid.unwrap();
                        waiting.push(Unsent { id: uuid.clone(), text: "go".into() });
                        job.sent.insert(uuid.clone(), Sent { uuid: Some(uuid), line: true });
                    }
                }
                let Msg::Line(line) = job.inbox.next(None).unwrap() else { panic!("a line") };
                job.in_hand = Some(input::message(&line).unwrap());
                job.turn().begun = true;
                job.event(Event::Unsent(waiting));
                job.event(Event::Idle(End::Failed { kind: Failure::Other, message: String::new() }));
                let result = read().into_iter().find(|e| e["type"] == "result").unwrap();
                let back = result["unsent_user_message_uuids"].as_array().unwrap().clone();
                // The reader got room only when the turn had failed: its last line can be newer.
                let expected: Vec<Value> = (0..back.len()).map(|i| json!(format!("u{i}"))).collect();
                assert_eq!(back, expected, "in order");
                assert_eq!(back.len(), result["unsent_user_messages"].as_u64().unwrap() as usize);
                assert!(if bad { back.len() == LINES } else { back.len() > LINES }, "{}", back.len());
                assert!(job.in_hand.is_none());
                // A line that is no prompt ends the job as it would have: it stays, and what follows.
                let expected = LINES + 2 - back.len();
                let (mut lines, mut wakes) = (Vec::new(), 0);
                while lines.len() < expected || wakes == 0 {
                    match job.inbox.next(Some(Instant::now() + Duration::from_secs(20))).unwrap() {
                        Msg::Line(line) => {
                            job.inbox.line_done();
                            lines.push(line);
                        }
                        Msg::Wake => wakes += 1,
                        _ => panic!("another message"),
                    }
                }
                assert_eq!((lines.first().is_some_and(|l| l == "not a prompt"), wakes), (bad, 1));
            });
            more.join().unwrap();
        }
    }

    /// A prompt that was read before the turn failed goes back also when the session had none
    /// waiting. The limit of calls and a fault inside Switch still let it follow.
    #[test]
    fn a_prompt_already_read_goes_back_when_no_other_waits() {
        let fault = "The turn ended because of an internal fault in Switch. The conversation is saved.";
        let failed = |message: &str| End::Failed { kind: Failure::Other, message: message.into() };
        for (end, back) in [(failed("no"), true), (failed(fault), false), (End::TurnLimit, false)] {
            let (mail, inbox) = inbox();
            let line = |id: &str| {
                json!({"type": "user", "uuid": id, "message": {"role": "user", "content": "go"}}).to_string()
            };
            mail.line(line("u3"));
            with_inbox(&inbox, "http://127.0.0.1:1", |mut job, read| {
                pending(&mut job, "first", "u1");
                job.event(Event::Taken("first".into()));
                job.in_hand = Some(input::message(&line("u2")).unwrap());
                job.event(Event::Idle(end.clone()));
                let result = read().into_iter().find(|e| e["type"] == "result").unwrap();
                assert_eq!(result["is_error"], true);
                if back {
                    assert_eq!(result["unsent_user_message_uuids"], json!(["u2", "u3"]));
                    // Nothing is left to run: with stdin closed the job ends with that failure.
                    (job.prompted, job.closed) = (true, true);
                    assert!(job.in_hand.is_none() && job.at_rest());
                    assert_eq!(job.rest(), Some(exit::FAILED));
                } else {
                    assert!(result.get("unsent_user_messages").is_none());
                    assert!(job.in_hand.is_some());
                    assert!(matches!(job.inbox.next(Some(Instant::now())), Ok(Msg::Line(_))));
                }
            });
        }
    }

    /// The reader waits for a place with the 33rd line, and nothing the session gave back makes
    /// room: that line goes back too. What was still in the pipe comes after it, for the next turn.
    #[test]
    fn a_full_inbox_goes_back_with_the_line_the_reader_waits_with() {
        for (lines, in_hand) in [(LINES + 1, false), (LINES + 1, true), (LINES + 8, false), (LINES + 8, true)] {
            let (mail, inbox) = inbox();
            let line = |i: usize| json!({"type": "user", "uuid": format!("u{i}"), "message": {"role": "user", "content": "go"}});
            let reader = std::thread::spawn(move || (0..lines).for_each(|i| mail.line(line(i).to_string())));
            let until = Instant::now() + Duration::from_secs(20);
            while inbox.read.load(Ordering::SeqCst) < LINES + 1 {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            with_inbox(&inbox, "http://127.0.0.1:1", |mut job, read| {
                if in_hand {
                    let Ok(Msg::Line(line)) = job.inbox.next(None) else { panic!("a line") };
                    job.in_hand = Some(input::message(&line).unwrap());
                }
                job.turn().begun = true;
                job.event(Event::Idle(End::Failed { kind: Failure::Other, message: "no".into() }));
                let result = read().into_iter().find(|e| e["type"] == "result").unwrap();
                let expected: Vec<_> = (0..LINES + 1).map(|i| format!("u{i}")).collect();
                assert_eq!(result["unsent_user_message_uuids"], json!(expected));
                assert_eq!(result["unsent_user_messages"], LINES + 1);
                reader.join().unwrap();
                // Each line that went back freed one place, not two.
                assert_eq!(job.inbox.lines.try_iter().count(), lines - (LINES + 1));
                for i in LINES + 1..lines {
                    let Ok(Msg::Line(next)) = job.inbox.next(Some(Instant::now())) else { panic!("line {i}") };
                    assert_eq!(next, line(i).to_string());
                }
                assert!(job.inbox.next(Some(Instant::now())).is_err());
                (job.prompted, job.closed) = (true, true);
                assert_eq!(job.rest(), Some(exit::FAILED), "no line was sent");
            });
        }
    }

    /// Lines put back after they were taken gave their places free then, and not a second time.
    #[test]
    fn a_line_put_back_does_not_free_a_place_again() {
        let (mail, inbox) = inbox();
        (0..3).for_each(|i| mail.line(i.to_string()));
        let lines = inbox.read_so_far();
        assert_eq!(lines, ["0", "1", "2"]);
        inbox.put_back(lines.into_iter());
        mail.line("3".into());
        for i in 0..3 {
            assert!(matches!(inbox.next(None), Ok(Msg::Line(line)) if line == i.to_string()));
            inbox.line_done();
        }
        assert_eq!(inbox.lines.try_iter().count(), 1, "the last line keeps its place");
    }

    /// A caller sends again what came back: an ID that can never be accepted is refused instead,
    /// before the result of the turn that failed.
    #[test]
    fn a_prompt_with_a_used_id_is_refused_and_does_not_go_back() {
        use claude_switch_agent::fake::{self, FakeModel};

        let line =
            |id: &str| json!({"type": "user", "uuid": id, "message": {"role": "user", "content": "go"}}).to_string();
        let model =
            FakeModel::start((0..4).map(|_| fake::anthropic_turn(&["Good."], &[], Default::default())).collect());
        // In hand, in the inbox: "old" is recorded, and "u1" came back from the session.
        for (in_hand, waiting, refused, back) in [
            ("old", &["u2"][..], &["old"][..], &["u1", "u2"][..]),
            ("u2", &["old", "u3"], &["old"], &["u1", "u2", "u3"]),
            ("u2", &["u3", "u3", "u4"], &["u3"], &["u1", "u2", "u3", "u4"]),
            ("u1", &["u2", "u2", "old"], &["u1", "u2", "old"], &["u1", "u2"]),
        ] {
            let (mail, inbox) = inbox();
            mail.line(line(in_hand));
            waiting.iter().for_each(|id| mail.line(line(id)));
            with_inbox(&inbox, &model.url, |mut job, read| {
                assert!(job.send("old".into(), Sent { uuid: Some("old".into()), line: false }));
                let until = Instant::now() + Duration::from_secs(20);
                while job.last.is_none() {
                    assert!(Instant::now() < until);
                    job.events();
                    std::thread::sleep(Duration::from_millis(5));
                }
                let Ok(Msg::Line(line)) = job.inbox.next(None) else { panic!("a line") };
                job.in_hand = Some(input::message(&line).unwrap());
                job.turn().unsent.push(Sent { uuid: Some("u1".into()), line: true });
                job.event(Event::Idle(End::Failed { kind: Failure::Other, message: "no".into() }));
                let results: Vec<_> = read().into_iter().filter(|e| e["type"] == "result").skip(1).collect();
                let (failure, rejections) = results.split_last().unwrap();
                let ids: Vec<_> = rejections.iter().map(|e| e["rejected_user_message_uuid"].clone()).collect();
                assert_eq!(json!(ids), json!(refused));
                assert!(rejections.iter().all(|e| e["error_kind"] == "duplicate_uuid"));
                assert_ne!(failure["error_kind"], "duplicate_uuid");
                assert_eq!(failure["unsent_user_message_uuids"], json!(back));
                assert_eq!(failure["unsent_user_messages"], back.len());
                assert_eq!(job.last, Some(exit::FAILED));
                assert_eq!(job.inbox.lines.try_iter().count(), 0);
            });
        }
    }

    /// The turn ends after its events were read and before the next prompt is sent.
    #[test]
    fn a_prompt_does_not_overtake_those_of_a_turn_that_just_failed() {
        use claude_switch_agent::fake::{self, FakeModel, Reply};

        let (release, gate) = std::sync::mpsc::channel();
        let refused = fake::error(true, 401, "authentication_error", "invalid key");
        let good = fake::anthropic_turn(&["Good."], &[], Default::default());
        let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(refused)), good]);
        with_job_at(&model.url, |mut job, read| {
            for id in ["u1", "u2"] {
                assert!(job.send(id.into(), Sent { uuid: Some(id.into()), line: false }));
            }
            job.events();
            release.send(()).unwrap();
            let until = Instant::now() + Duration::from_secs(20);
            while job.session.is_running() {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(!job.send("u3".into(), Sent { uuid: Some("u3".into()), line: false }));
            assert!(!job.session.is_running(), "it began a turn of its own");
            // The first was taken.
            job.sent.get_mut("u2").unwrap().line = true;
            job.in_hand = Some(input::Message { uuid: Some("u3".into()), prompt: "u3".into() });
            job.hand_over();
            let result = read().into_iter().find(|e| e["type"] == "result").unwrap();
            assert_eq!(result["user_message_uuids"], json!(["u1"]));
            assert_eq!(result["unsent_user_message_uuids"], json!(["u2", "u3"]));
            assert!(job.at_rest());
        });
        assert_eq!(model.model_requests().len(), 1);
    }

    #[test]
    fn a_failed_kill_does_not_mark_a_shell_as_reported() {
        with_job(|mut job, _| {
            job.note_shell_read("kill", "KillShell", &json!({"shell_id": "bash_1"}));
            job.event(Event::ToolResult { id: "kill".into(), output: "failed".into(), is_error: true });
            assert!(!job.told.contains("bash_1"));
        });
    }
}
