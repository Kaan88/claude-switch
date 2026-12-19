//! One job: the session's events turned into Claude Code's, prompts from stdin into turns or into
//! the running one, every ask declined, and an end that leaves nothing running.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use claude_switch_agent::command_safety::{self, Shell};
use claude_switch_agent::mcp::ServerState;
use claude_switch_agent::retry::Retry;
use claude_switch_agent::tools::shells::Ending;
use claude_switch_agent::{Answer, End, Event, Failure, Format, Session, Usage};
use serde_json::{Value, json};

use crate::args::{Args, Mode};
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
    Retry(Retry),
    /// Ctrl+C, a signal, or the end of the program that started this one.
    Cancel(&'static str),
    StdoutClosed,
}

/// How long a stopped turn may take to wind up before the result is written without it.
const WIND_UP: Duration = Duration::from_secs(5);

pub struct Job<'a> {
    session: Session,
    out: &'a Out,
    args: &'a Args,
    format: Format,
    /// The ids of the messages sent and not yet in the conversation, oldest first; a message
    /// without an id, and this program's own, are `None`.
    sent: VecDeque<Option<String>>,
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
    reading: HashMap<String, String>,
    running_shells: Vec<String>,
    /// Since when the job waits for background commands only.
    waiting: Option<Instant>,
    /// The background commands were ended for running too long after the turn.
    outwaited: bool,
    closed: bool,
    prompted: bool,
    last: i32,
}

/// What the result event of a turn says.
struct Turn {
    started: Instant,
    uuids: Vec<String>,
    /// The answer since the last tool call.
    answer: Vec<String>,
    calls: u32,
    /// The next piece of the model is the first of a new call.
    new_call: bool,
    usage: Usage,
    denied: Vec<Value>,
}

impl Turn {
    fn new() -> Turn {
        Turn {
            started: Instant::now(),
            uuids: Vec::new(),
            answer: Vec::new(),
            calls: 0,
            new_call: true,
            usage: Usage::default(),
            denied: Vec::new(),
        }
    }
}

impl<'a> Job<'a> {
    pub fn new(session: Session, out: &'a Out, args: &'a Args) -> Job<'a> {
        let format = session.format();
        Job {
            session,
            out,
            args,
            format,
            sent: VecDeque::new(),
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
            last: exit::OK,
        }
    }

    /// Runs the job to its end and gives the exit code. `deadline` is the job's time limit.
    pub fn run(mut self, inbox: &Receiver<Msg>, deadline: Option<Instant>) -> i32 {
        // Calls that asked when the session was last closed ask again: the first prompt leaves
        // them unrun.
        self.session.drain();
        self.init();
        loop {
            self.events();
            if self.at_rest()
                && let Some(code) = self.rest()
            {
                return code;
            }
            let wait = self.waiting.map(|since| since + self.args.background_wait);
            let msg = match [deadline, wait].into_iter().flatten().min() {
                Some(until) => inbox.recv_timeout(until.saturating_duration_since(Instant::now())),
                None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match msg {
                Ok(Msg::Wake) => {}
                Ok(Msg::Line(line)) if line.trim().is_empty() => {}
                Ok(Msg::Line(line)) => match input::message(&line) {
                    Ok(m) => {
                        // What happened before the message came is told first.
                        self.events();
                        self.prompted = true;
                        self.send(m.prompt, m.uuid);
                    }
                    Err(why) => return self.stop(Stop::input(why), inbox),
                },
                Ok(Msg::BadInput(why)) => return self.stop(Stop::input(why), inbox),
                Ok(Msg::Eof) => {
                    self.closed = true;
                    if !self.prompted {
                        return self.stop(Stop::input("Stdin closed before a prompt came."), inbox);
                    }
                }
                Ok(Msg::Retry(r)) => self.retry(&r),
                Ok(Msg::Cancel(why)) => return self.stop(Stop::new("cancelled", exit::CANCELLED, why), inbox),
                Ok(Msg::StdoutClosed) => {
                    let why = "Nobody reads stdout any more, so the job was stopped.";
                    return self.stop(Stop::new("stdout_closed", exit::STDOUT_CLOSED, why), inbox);
                }
                Err(RecvTimeoutError::Timeout) => {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        let limit = self.args.timeout.unwrap_or_default().as_secs();
                        let why = format!("The job was stopped at its time limit of {limit} seconds.");
                        return self.stop(Stop::new("time_limit", exit::LIMIT, why), inbox);
                    }
                    if wait.is_some_and(|w| Instant::now() >= w) {
                        self.waiting = None;
                        self.outwaited = true;
                        self.session.end_shells();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return self.stop(Stop::new("internal", exit::FAILED, "The job lost its input."), inbox);
                }
            }
        }
    }

    /// No turn runs and none is about to.
    fn at_rest(&self) -> bool {
        self.turn.is_none() && self.sent.is_empty()
    }

    /// Between turns: tells the model of background commands that ended, waits for those that
    /// run, and ends the job once stdin has closed.
    fn rest(&mut self) -> Option<i32> {
        if !self.prompted {
            return None;
        }
        let mut ended = Vec::new();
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
            self.send(text.into(), None);
            return None;
        }
        if !self.running_shells.is_empty() {
            self.waiting.get_or_insert_with(Instant::now);
            return None;
        }
        self.waiting = None;
        self.closed.then_some(self.last)
    }

    fn send(&mut self, prompt: claude_switch_agent::Prompt, uuid: Option<String>) {
        self.waiting = None;
        self.sent.push_back(uuid);
        self.session.send(prompt);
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
            Event::Taken(n) => {
                self.flush();
                for _ in 0..n {
                    let uuid = self.sent.pop_front().flatten();
                    self.turn().uuids.extend(uuid);
                }
            }
            Event::Text { message, text } => {
                if message != self.message || !self.thought.is_empty() {
                    self.flush();
                }
                self.model_spoke();
                self.message = message;
                self.text.push_str(&text);
            }
            Event::Reasoning { message, text } => {
                if message != self.message || !self.text.is_empty() {
                    self.flush();
                }
                self.model_spoke();
                self.message = message;
                self.thought.push_str(&text);
            }
            Event::ToolCall { message, id, name, input } => {
                self.flush();
                self.model_spoke();
                self.turn().answer.clear();
                self.note_shell_read(&id, &name, &input);
                let input = if input.is_object() { input } else { json!({"invalid": input}) };
                self.assistant(&message, json!({"type": "tool_use", "id": id, "name": name, "input": input}));
            }
            Event::ToolResult { id, output, is_error } => {
                self.flush();
                self.turn().new_call = true;
                if let Some(shell) = self.reading.remove(&id)
                    && output.starts_with("Status: ")
                    && !output.starts_with("Status: running")
                {
                    self.told.insert(shell);
                }
                let block = json!({"type": "tool_result", "tool_use_id": id, "content": output, "is_error": is_error});
                self.event_out(
                    "user",
                    json!({"message": {"role": "user", "content": [block]}, "parent_tool_use_id": null}),
                );
            }
            Event::Usage(u) => {
                let total = &mut self.turn().usage;
                total.input += u.input;
                total.output += u.output;
                total.cache_read += u.cache_read;
                total.cache_write += u.cache_write;
                if let Some(usd) = claude_switch_agent::probe::estimate_cost(self.format, &self.args.model, &u) {
                    *self.cost.get_or_insert(0.0) += usd;
                }
            }
            Event::Ask { id, name, input } => {
                let why = self.declined(&name, &input);
                self.deny(&id, &name, &input, None);
                self.session.answer(&id, Answer::Error(why));
            }
            Event::Children => {
                for child in self.session.children() {
                    for ask in child.asks {
                        let why = self.declined(&ask.name, &ask.input);
                        self.deny(&ask.id, &ask.name, &ask.input, Some(&child.call));
                        self.session.answer_child(&child.id, &ask.id, Answer::Error(why));
                    }
                }
            }
            Event::Shells => self.shells(),
            Event::Mcp => self.mcp(),
            Event::Unsent(texts) => {
                let kept = self.sent.len().saturating_sub(texts.len());
                self.sent.truncate(kept);
            }
            // Never here: `Config::wake` is off.
            Event::Title(_) | Event::Woke => {}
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

    fn model_spoke(&mut self) {
        let turn = self.turn();
        if std::mem::take(&mut turn.new_call) {
            turn.calls += 1;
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

    fn retry(&mut self, r: &Retry) {
        self.events();
        self.event_out(
            "system",
            json!({"subtype": "api_retry", "attempt": r.attempt, "max_retries": r.max, "error": r.error}),
        );
    }

    /// The model reads a background command's end itself when it asks for its output, or ends it.
    fn note_shell_read(&mut self, call: &str, name: &str, input: &Value) {
        if let (true, Some(shell)) = (name == "BashOutput", input["bash_id"].as_str()) {
            self.reading.insert(call.to_owned(), shell.to_owned());
        } else if let (true, Some(shell)) = (name == "KillShell", input["shell_id"].as_str()) {
            self.told.insert(shell.to_owned());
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

    fn deny(&mut self, id: &str, name: &str, input: &Value, parent: Option<&str>) {
        let mut denial = json!({"tool_name": name, "tool_use_id": id, "tool_input": input});
        if let Some(parent) = parent {
            denial["parent_tool_use_id"] = json!(parent);
        }
        self.turn().denied.push(denial);
    }

    /// What the model reads for a call that would have asked. The decision is the crate's rules'
    /// (it asked); this only says why, as far as that can be told.
    fn declined(&self, name: &str, input: &Value) -> String {
        let allowed = &self.args.allowed;
        let why = match name {
            "Bash" => {
                let checked = command_safety::check(Shell::here(), input["command"].as_str().unwrap_or_default());
                if checked.dangerous {
                    "the safety checks call this command dangerous.".to_owned()
                } else if self.args.mode == Mode::Auto {
                    "it would run or reach outside the sandbox.".to_owned()
                } else if allowed.commands.is_empty() {
                    "this job may not run commands. Use Read, Grep and Glob.".to_owned()
                } else {
                    format!(
                        "this job runs only commands that start with: {}. Each part of the command must be one of \
                         them, with no redirection, variable or substitution.",
                        allowed.commands.join("; ")
                    )
                }
            }
            "Write" | "Edit" => {
                if self.args.mode != Mode::DontAsk || allowed.edits {
                    "this job may change only files inside the working folder, and never .mcp.json or .claude/."
                        .to_owned()
                } else if allowed.paths.is_empty() {
                    "this job may not change files. Describe the change in your final message.".to_owned()
                } else {
                    format!("this job may change only these files: {}.", allowed.paths.join(", "))
                }
            }
            _ => format!("{name} was not allowed for this job."),
        };
        format!(
            "Not run: {why} Nobody is there to approve it, so do not repeat the call. Go on without it, and say in your \
             final message what was left undone."
        )
    }

    /// The turn's result event.
    fn result(&mut self, stop: Option<Stop>, subtype: Option<&str>) {
        let turn = self.turn.take().unwrap_or_else(Turn::new);
        self.last = stop.as_ref().map_or(exit::OK, |s| s.code);
        let u = turn.usage;
        let mut event = json!({
            "subtype": subtype.unwrap_or(if stop.is_some() { "error_during_execution" } else { "success" }),
            "is_error": stop.is_some(),
            "result": stop.as_ref().map_or_else(|| turn.answer.join("\n\n"), |s| s.message.clone()),
            "num_turns": turn.calls,
            "duration_ms": u64::try_from(turn.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "total_cost_usd": self.cost,
            "usage": {
                "input_tokens": u.input.saturating_sub(u.cache_read + u.cache_write),
                "cache_creation_input_tokens": u.cache_write,
                "cache_read_input_tokens": u.cache_read,
                "output_tokens": u.output,
            },
            "permission_denials": turn.denied,
            "user_message_uuids": turn.uuids,
        });
        if let Some(s) = &stop {
            event["error_kind"] = json!(s.kind);
            self.out.say(&s.message);
        }
        self.event_out("result", event);
    }

    /// Stops what runs, waits for it to wind up, and writes the last result.
    fn stop(mut self, stop: Stop, inbox: &Receiver<Msg>) -> i32 {
        self.session.stop();
        self.session.end_shells();
        let until = Instant::now() + WIND_UP;
        loop {
            let running = self.session.is_running();
            for event in self.session.drain() {
                // The result below stands for the stopped turn's.
                if !matches!(event, Event::Idle(_) | Event::Ask { .. }) {
                    self.event(event);
                }
            }
            let left = until.saturating_duration_since(Instant::now());
            if !running || left.is_zero() {
                break;
            }
            let _ = inbox.recv_timeout(left.min(Duration::from_millis(50)));
        }
        self.flush();
        if !self.running_shells.is_empty() {
            self.running_shells.clear();
            self.event_out("system", json!({"subtype": "background_tasks_changed", "tasks": []}));
        }
        let code = stop.code;
        let subtype = (stop.kind == "time_limit").then_some("error_timeout");
        self.result(Some(stop), subtype);
        code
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
