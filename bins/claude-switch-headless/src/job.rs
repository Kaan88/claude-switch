//! One job: the session's events turned into Claude Code's, prompts from stdin into turns or into
//! the running one, every ask declined, and an end that leaves nothing running.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
}

/// Where the program's threads write to it.
#[derive(Clone)]
pub struct Mailbox {
    msgs: Sender<Msg>,
    lines: SyncSender<()>,
    awake: Arc<AtomicBool>,
}

pub fn inbox() -> (Mailbox, Inbox) {
    let (tx, msgs) = mpsc::channel();
    let (line, lines) = mpsc::sync_channel(LINES);
    let awake = Arc::<AtomicBool>::default();
    (Mailbox { msgs: tx, lines: line, awake: awake.clone() }, Inbox { msgs, lines, awake })
}

impl Mailbox {
    pub fn send(&self, msg: Msg) {
        let _ = self.msgs.send(msg);
    }

    /// A line of stdin; waits while [`LINES`] are under way.
    pub fn line(&self, line: String) {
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
        let msg = match until {
            Some(t) => self.msgs.recv_timeout(t.saturating_duration_since(Instant::now()))?,
            None => self.msgs.recv().map_err(|_| RecvTimeoutError::Disconnected)?,
        };
        if matches!(msg, Msg::Wake) {
            // Before the events are taken: one that comes from here on wakes again.
            self.awake.store(false, Ordering::SeqCst);
        }
        Ok(msg)
    }

    /// A line is dealt with: the reader may bring another.
    pub fn line_done(&self) {
        let _ = self.lines.try_recv();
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
    /// Prompts that waited behind the turn and came back.
    unsent: Vec<Sent>,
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
                        // What happened before the message came is told first.
                        self.events();
                        self.prompted = true;
                        self.send(m.prompt, Sent { uuid: m.uuid, line: true });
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

    /// No turn runs and none is about to.
    fn at_rest(&self) -> bool {
        self.turn.is_none() && self.sent.is_empty()
    }

    /// Between turns: tells the model of background commands that ended, waits for those that
    /// run, and ends the job once stdin has closed. After a turn that did not end well the job
    /// does not go on by itself: the model hears of the commands after the next prompt's turn.
    fn rest(&mut self) -> Option<i32> {
        if !self.prompted {
            return None;
        }
        if self.failed && self.closed {
            return Some(self.last.unwrap_or(exit::FAILED));
        }
        let mut ended = Vec::new();
        for s in self.session.shells() {
            if let Some((how, _)) = &s.ended
                && !self.failed
                && self.told.insert(s.id.clone())
            {
                let how = match how {
                    Ending::Exit(code) => format!("finished with exit code {code}"),
                    Ending::Killed if self.outwaited => format!(
                        "was ended: it still ran {} seconds after your turn",
                        self.args.background_wait.as_secs()
                    ),
                    Ending::Killed | Ending::Expired | Ending::Lost => "was ended".to_owned(),
                    Ending::Failed(why) => format!("could not be waited for: {why}"),
                };
                ended.push(format!("The background command {} ({}) {how}.", s.id, s.title));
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
            self.sent.insert(self.session.send_notice(text), Sent { uuid: None, line: false });
            return None;
        }
        if !self.running_shells.is_empty() {
            self.waiting.get_or_insert_with(Instant::now);
            return None;
        }
        self.waiting = None;
        self.closed.then_some(self.last.unwrap_or(exit::OK))
    }

    fn send(&mut self, prompt: claude_switch_agent::Prompt, sent: Sent) {
        self.waiting = None;
        let Some(id) = sent.uuid.clone() else {
            self.sent.insert(self.session.send(prompt), sent);
            return;
        };
        if self.sent.contains_key(&id) {
            self.reject_duplicate(&id, "is still waiting", &sent);
        } else if self.session.send_with_id(id.clone(), prompt) {
            self.sent.insert(id, sent);
        } else {
            self.reject_duplicate(&id, "was already recorded", &sent);
        }
    }

    fn reject_duplicate(&mut self, id: &str, reason: &str, sent: &Sent) {
        let stop = Stop::new(
            "duplicate_uuid",
            exit::USAGE,
            format!("Prompt UUID {id:?} {reason}. To retry, send a new UUID."),
        );
        if self.at_rest() {
            self.last = Some(stop.code);
        }
        self.emit_result(Turn::new(), Some(stop), None, Some(id));
        self.dealt_with(sent);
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
                    self.turn().uuids.extend(sent.uuid);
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
                        }
                    }
                }
            }
            Event::Calling => self.turn().calls += 1,
            Event::Warning(text) => self.event_out("system", json!({"subtype": "warning", "message": text})),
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

    /// Says which background commands run, when that changed.
    fn shells(&mut self) {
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

    fn mcp(&self) {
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
        self.event_out(
            "system",
            json!({"subtype": "mcp_status", "mcp_servers": servers, "tools": self.session.tool_names()}),
        );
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
            let n = turn.unsent.len();
            self.out.say(&match n {
                1 => "1 waiting prompt was not sent.".to_owned(),
                _ => format!("{n} waiting prompts were not sent."),
            });
            event["unsent_user_message_uuids"] =
                turn.unsent.into_iter().filter_map(|s| s.uuid).collect::<Vec<_>>().into();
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
        if !self.running_shells.is_empty() {
            self.running_shells.clear();
            self.event_out("system", json!({"subtype": "background_tasks_changed", "tasks": []}));
        }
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
        test(Job::new(session, &out, &args, &inbox), &read);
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

    #[test]
    fn a_failed_kill_does_not_mark_a_shell_as_reported() {
        with_job(|mut job, _| {
            job.note_shell_read("kill", "KillShell", &json!({"shell_id": "bash_1"}));
            job.event(Event::ToolResult { id: "kill".into(), output: "failed".into(), is_error: true });
            assert!(!job.told.contains("bash_1"));
        });
    }
}
