//! Detect work the main session still expects to hear from. Starts can predate the chat tail,
//! so stream the main transcript without retaining conversation rows or opening output files.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{header, mcp_start, start, status, status_xml, stopped_id, valid_id, waiting_notice};
use crate::transcript::{LineKind, blocks, chat, flag, incoming, message_line_with_meta, tail, tool_use};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundWork {
    Agent,
    Shell,
    Mcp,
    Workflow,
    /// Another tool's task Claude Code launched asynchronously (a remote agent, for one).
    Task,
}

#[derive(Clone)]
enum Call {
    Agent {
        background: bool,
    },
    Shell {
        background: bool,
    },
    Monitor {
        label: String,
        start_ms: Option<i64>,
    },
    /// An MCP call, with what a workers `run` call named (its worker, label and effort) and its
    /// launch timestamp.
    Mcp {
        worker_call: Option<std::sync::Arc<crate::bridge::WorkerCall>>,
        start_ms: Option<i64>,
    },
    /// A workers `result` call on these jobs.
    WorkerWait(Vec<String>),
    Workflow,
    Other,
    Send(String),
    Observe {
        task: String,
        stop: bool,
        monitor_only: bool,
    },
}

/// One run of an agent: its id (if known) and when the result that started it was recorded.
#[derive(Clone)]
struct Run {
    id: String,
    at: Option<i64>,
}

#[derive(Clone, Default)]
struct Work {
    calls: HashMap<String, Call>,
    /// The current run of an agent by the call that began it. A resume gets its own call id.
    agents: HashMap<String, Run>,
    known_agents: HashSet<String>,
    shells: HashSet<String>,
    monitors: MonitorCarry,
    mcp: BTreeMap<String, CarriedMcp>,
    /// Workflows and other asynchronous tasks: kind and launching call by task id.
    tasks: HashMap<String, (BackgroundWork, String)>,
}

/// Open monitors keyed by the process-wide task id. They can wake a waiting goal but
/// never contribute to the journal's ordinary work hold.
#[derive(Clone, Default)]
pub struct MonitorCarry {
    open: BTreeMap<String, Monitor>,
    // A return to the launching transcript must not revive a monitor ended in another one.
    ended: BTreeMap<String, (super::ShellStatus, Option<i64>)>,
    /// Open MCP tasks of the session left, by task id, for the panel and the goal of the session
    /// that follows: their reports name the task id there, their starts are not in it.
    mcp: BTreeMap<String, CarriedMcp>,
}

/// An MCP task started in a session the process left: its job, `server/tool` and start time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarriedMcp {
    pub job: String,
    pub name: String,
    pub start_ms: Option<i64>,
    /// The newest time a workers `result` answer said it still runs.
    pub alive_ms: Option<i64>,
    /// What its `run` call named, read from the left transcript: the session that follows holds
    /// no `run` call, and the left transcript may soon be in the Recycle Bin.
    pub worker_call: Option<std::sync::Arc<crate::bridge::WorkerCall>>,
    /// True only when the carried MCP task came from a verified `mcp__workers__run` call.
    pub worker_launch: bool,
}

impl CarriedMcp {
    /// Open by the same end rule as the panel's: [`super::UNSEEN_TASK_MS`] after its last sign of
    /// life. Without any time on record it cannot be judged and stays open.
    fn live(&self, now_ms: i64) -> bool {
        self.alive_ms.max(self.start_ms).is_none_or(|at| at.saturating_add(super::UNSEEN_TASK_MS) > now_ms)
    }
}

#[derive(Clone)]
struct Monitor {
    label: String,
    start_ms: Option<i64>,
    expires_ms: Option<i64>,
}

impl MonitorCarry {
    pub(in crate::transcript) fn mcp(&self) -> &BTreeMap<String, CarriedMcp> {
        &self.mcp
    }

    /// Rows before the destination transcript has received its first write.
    pub fn unreported_rows(&self, now_ms: i64) -> Vec<super::BackgroundShell> {
        self.rows(now_ms, &super::Background::default()).collect()
    }

    fn finish(&mut self, id: &str, status: super::ShellStatus, at: Option<i64>) {
        if self.open.remove(id).is_some() {
            self.ended.insert(id.into(), (status, at));
        }
    }

    pub(in crate::transcript) fn reconcile(&self, shell: &mut super::BackgroundShell) {
        if shell.is_monitor()
            && let Some(&end) = self.ended.get(&shell.id)
        {
            (shell.status, shell.end_ms) = end;
        }
    }

    pub(in crate::transcript) fn rows<'a>(
        &'a self,
        now_ms: i64,
        background: &'a super::Background,
    ) -> impl Iterator<Item = super::BackgroundShell> + 'a {
        self.open.iter().enumerate().map(move |(index, (id, monitor))| {
            let reported = background.status.get(id).map(|(_, status, end)| (*status, *end));
            let expired = monitor
                .expires_ms
                .filter(|&end| end <= now_ms)
                .map(|end| (super::ShellStatus::Finished(None), Some(end)));
            let (status, end_ms) = reported.or(expired).unwrap_or((super::ShellStatus::Running, None));
            super::BackgroundShell {
                // These rows have no byte offset in the new transcript. The snapshot is
                // immutable and sorted by task id, so their panel keys stay distinct and stable.
                tool: super::ItemId { offset: u64::MAX, block: index },
                kind: super::ShellKind::Monitor { expires_ms: monitor.expires_ms },
                id: id.clone(),
                command: monitor.label.clone(),
                output: String::new(),
                start_ms: monitor.start_ms,
                status,
                end_ms,
            }
        })
    }
}

/// Work still open when a session was left in the same process (`/clear`, `/resume`, an
/// in-place handover): it keeps running and reports into the session that follows.
#[derive(Clone, Default)]
pub struct BackgroundCarry(Work);

impl BackgroundCarry {
    pub fn monitors(&self) -> &MonitorCarry {
        &self.0.monitors
    }

    pub fn open(&self) -> Option<BackgroundWork> {
        // `carry_at` already dropped what had expired then.
        self.0.open(None)
    }
}

pub struct BackgroundWatch {
    path: PathBuf,
    floor: u64,
    tail: tail::Tail,
    work: Work,
    carried: Work,
    /// Before this attachment offset only reports for already-carried monitors are relevant.
    monitor_prefix: u64,
    unreadable: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BackgroundProgress {
    Scanning,
    /// Read to the end but the last record has no final newline yet (Claude Code is still
    /// writing it): poll again; what came before it is kept.
    Partial,
    Ready(Option<BackgroundWork>),
}

/// How far before a /resume'd transcript's floor a carried monitor's report is looked for.
const MONITOR_WINDOW: u64 = 4 * 1024 * 1024;

impl BackgroundWatch {
    pub fn new(path: &Path, floor: u64) -> io::Result<Self> {
        Self::carrying(path, floor, BackgroundCarry::default())
    }

    /// A watch that starts with the open work of the session this one followed.
    pub fn carrying(path: &Path, floor: u64, carry: BackgroundCarry) -> io::Result<Self> {
        let mut watch = Self {
            path: path.into(),
            floor,
            tail: tail::Tail::from_offset(path, floor)?,
            work: Work::default(),
            carried: Work::default(),
            monitor_prefix: 0,
            unreadable: false,
        };
        watch.inherit(carry);
        Ok(watch)
    }

    /// Starts a watch opened ahead of time from `carry`, the work open before its transcript.
    /// Only before its first poll; later the scanned records would not have seen it.
    pub fn inherit(&mut self, carry: BackgroundCarry) {
        if !carry.0.monitors.open.is_empty() && self.tail.offset() > 0 {
            // /resume may already have received the report when identity verification measures
            // the floor. Read those reports too, without admitting historical launches as work.
            // Only a tail window: the whole of a long session's history would be read again in
            // monitor-only mode while Scanning holds reminders and the rollover.
            self.monitor_prefix = self.tail.offset();
            if self.tail.rewind_unread_to(self.monitor_prefix.saturating_sub(MONITOR_WINDOW)).is_err() {
                self.tail.rewind_unread();
            }
        }
        self.work = carry.0.clone();
        self.carried = carry.0;
    }

    /// The work still open after the last poll, for the session that follows this one. Calls
    /// without a result are not carried: their results would be in this transcript.
    pub fn carry(&self) -> BackgroundCarry {
        self.carry_at(crate::usage::now_ms() as i64)
    }

    pub fn carry_at(&self, now_ms: i64) -> BackgroundCarry {
        let mut work = Work { calls: HashMap::new(), ..self.work.clone() };
        work.monitors.open.retain(|_, m| m.expires_ms.is_none_or(|end| end > now_ms));
        work.mcp.retain(|_, task| task.live(now_ms));
        work.monitors.mcp.clone_from(&work.mcp);
        BackgroundCarry(work)
    }

    pub fn matches(&self, path: &Path, floor: u64) -> bool {
        self.path == path && self.floor == floor
    }

    /// How far the transcript has been read: it moves while a record still being written grows.
    pub fn offset(&self) -> u64 {
        self.tail.offset()
    }

    /// Poll only appended bytes. If the budget expires, the next call resumes this scan.
    pub fn poll(&mut self, yield_now: impl Fn() -> bool) -> io::Result<BackgroundProgress> {
        // The open file, not the path: a left session's transcript stays readable after a delete.
        if self.tail.held_len()? > 2 * 1024 * 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript exceeds the 2 GiB handover limit"));
        }
        if self.tail.replaced()? {
            // The old offsets no longer identify the same records. Rebuild conservatively.
            self.tail = tail::Tail::from_offset(&self.path, 0)?;
            self.work = self.carried.clone();
            self.monitor_prefix = 0;
            self.unreadable = false;
        }
        let complete = self.tail.append_until(&yield_now, |offset, line| {
            let monitor_only = offset < self.monitor_prefix;
            if monitor_only && self.work.monitors.open.is_empty() {
                return;
            }
            let Some(line) = line else {
                if !monitor_only {
                    self.unreadable = true;
                }
                return;
            };
            if let Some((kind, record)) = message_line_with_meta(line)
                && !["isSidechain", "isCompactSummary", "isApiErrorMessage"].iter().any(|key| flag(&record, key))
                && record["parent_tool_use_id"].is_null()
                && record["parentToolUseId"].is_null()
            {
                self.work.record(kind, &record, monitor_only);
            }
        })?;
        if self.unreadable {
            Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript record exceeds 48 MiB"))
        } else if complete {
            Ok(BackgroundProgress::Ready(self.work.open(Some(crate::usage::now_ms() as i64))))
        } else if yield_now() {
            Ok(BackgroundProgress::Scanning)
        } else {
            Ok(BackgroundProgress::Partial)
        }
    }
}

impl Work {
    fn record(&mut self, kind: LineKind, record: &Value, monitor_only: bool) {
        let mut delivery = false;
        for payload in incoming::task_payloads(kind, record) {
            delivery = true;
            if let Some(id) = super::expired_monitor(payload) {
                self.monitors.finish(id, super::ShellStatus::Finished(None), time(record));
                continue;
            }
            let header = super::delivery_header(payload);
            let field = |name| incoming::field(header, name);
            if !waiting_notice(field("summary"), field("note"))
                && field("status").and_then(|s| status(s, None)).is_some()
            {
                if let Some((id, state)) = status_xml(header) {
                    self.monitors.finish(id, state, time(record));
                }
                if !monitor_only {
                    self.report(field("task-id"), field("tool-use-id"), time(record));
                }
            }
        }
        if delivery {
            return;
        }
        if kind == LineKind::System && record["subtype"] == "task_notification" {
            let code = record["exit_code"].as_i64().and_then(|c| i32::try_from(c).ok());
            if !waiting_notice(record["summary"].as_str(), record["note"].as_str())
                && let Some(state) = record["status"].as_str().and_then(|s| status(s, code))
            {
                let task = record["task_id"].as_str().or(record["taskId"].as_str());
                if let Some(id) = task {
                    self.monitors.finish(id, state, time(record));
                }
                if !monitor_only {
                    self.report(task, record["tool_use_id"].as_str().or(record["toolUseId"].as_str()), time(record));
                }
            }
            return;
        }
        if flag(record, "isMeta") {
            return;
        }
        let content = &record["message"]["content"];
        if kind == LineKind::Assistant {
            for (tool, name, input) in blocks(content).filter_map(tool_use) {
                let call = match name {
                    _ if monitor_only && !matches!(name, "TaskOutput" | "TaskStop" | "KillShell" | "BashOutput") => {
                        continue;
                    }
                    "Agent" | "Task" => Call::Agent { background: input["run_in_background"] == true },
                    "Bash" | "PowerShell" => Call::Shell { background: input["run_in_background"] == true },
                    "Monitor" => Call::Monitor { label: super::monitor_label(input), start_ms: time(record) },
                    "SendMessage" => {
                        let Some(target) = input["to"].as_str().or(input["recipient"].as_str()).filter(|s| valid_id(s))
                        else {
                            continue;
                        };
                        Call::Send(target.into())
                    }
                    "TaskOutput" | "TaskStop" | "KillShell" | "BashOutput" => {
                        let Some(task) =
                            input["task_id"].as_str().or(input["shell_id"].as_str()).filter(|s| valid_id(s))
                        else {
                            continue;
                        };
                        if monitor_only && !self.monitors.open.contains_key(task) {
                            continue;
                        }
                        Call::Observe {
                            task: task.into(),
                            stop: matches!(name, "TaskStop" | "KillShell"),
                            monitor_only,
                        }
                    }
                    "Workflow" => Call::Workflow,
                    _ if crate::bridge::is_worker_result_tool(name) => Call::WorkerWait(
                        ["job", "job_id"]
                            .iter()
                            .filter_map(|key| input[*key].as_str())
                            .chain(input["jobs"].as_array().into_iter().flatten().filter_map(Value::as_str))
                            .filter(|job| valid_id(job))
                            .map(str::to_owned)
                            .take(32)
                            .collect(),
                    ),
                    _ if name.starts_with("mcp__") => Call::Mcp {
                        worker_call: crate::bridge::is_worker_run_tool(name)
                            .then(|| std::sync::Arc::new(crate::bridge::WorkerCall::from_input(input))),
                        start_ms: time(record),
                    },
                    _ => Call::Other,
                };
                self.calls.insert(tool.into(), call);
            }
        } else if kind == LineKind::User {
            let mut results = blocks(content).filter(|block| block["type"] == "tool_result").peekable();
            let first = results.next();
            let structured = if results.peek().is_none() { &record["toolUseResult"] } else { &Value::Null };
            for result in first.into_iter().chain(results) {
                let Some(tool) = result["tool_use_id"].as_str() else { continue };
                let Some(call) = self.calls.remove(tool) else { continue };
                if result["is_error"] != true {
                    self.result(tool, call, &result["content"], structured, time(record));
                }
            }
        }
    }

    fn result(&mut self, tool: &str, call: Call, content: &Value, structured: &Value, at: Option<i64>) {
        match call {
            Call::Agent { background }
                if structured["status"] == "async_launched"
                    || structured["isAsync"] == true
                    || structured.is_null() && (background || launch_text(content).is_some()) =>
            {
                let id = structured["agentId"].as_str().filter(|id| valid_id(id)).or_else(|| launch_text(content));
                self.start_agent(tool, id.unwrap_or_default(), at);
            }
            Call::Monitor { label, start_ms } => {
                let first = chat::result_text(content).next().unwrap_or_default();
                if let Some((id, timeout)) = super::monitor_start(first, structured) {
                    let expires_ms = at.zip(timeout).and_then(|(start, ms)| start.checked_add(ms));
                    self.monitors.open.insert(id.into(), Monitor { label, start_ms, expires_ms });
                }
            }
            Call::Workflow => {
                let task = launched_task(structured).or_else(|| {
                    chat::result_text(content).find_map(|text| {
                        let rest = text.trim_start().strip_prefix("Workflow launched in background. Task ID: ")?;
                        Some(rest.lines().next()?.trim()).filter(|id| valid_id(id))
                    })
                });
                if let Some(task) = task {
                    self.tasks.insert(task.into(), (BackgroundWork::Workflow, tool.into()));
                }
            }
            Call::Other => {
                if let Some(task) = launched_task(structured) {
                    self.tasks.insert(task.into(), (BackgroundWork::Task, tool.into()));
                }
            }
            Call::Send(target) => {
                let parsed;
                let data = if structured["success"].is_boolean() {
                    structured
                } else {
                    parsed = chat::result_text(content).find_map(|s| serde_json::from_str::<Value>(s).ok());
                    let Some(data) = &parsed else { return };
                    data
                };
                if data["success"] == true {
                    if let Some(id) =
                        data["resumedAgentId"].as_str().or(data["revivedAgentId"].as_str()).filter(|id| valid_id(id))
                    {
                        self.start_agent(tool, id, at);
                    } else if self.known_agents.contains(&target) && !self.agents.values().any(|run| run.id == target) {
                        self.start_agent(tool, &target, at);
                    }
                }
            }
            Call::Shell { background } => {
                if let Some(shell) = start(content, structured).filter(|s| background || s.sure) {
                    self.shells.insert(shell.id);
                }
            }
            Call::Mcp { worker_call, start_ms } => {
                if let Some((name, job, id)) = chat::result_text(content).find_map(mcp_start) {
                    let worker_launch =
                        worker_call.is_some() && crate::bridge::job_id(&format!("{job}.json")).is_some();
                    self.mcp.insert(
                        id.into(),
                        CarriedMcp {
                            job: job.into(),
                            name: name.into(),
                            start_ms: start_ms.or(at),
                            alive_ms: None,
                            worker_call,
                            worker_launch,
                        },
                    );
                }
            }
            Call::WorkerWait(jobs) => {
                let text: Vec<&str> = chat::result_text(content).collect();
                let text = text.join(
                    "
",
                );
                let lone = jobs.len() == 1;
                self.mcp.retain(|_, task| {
                    if !jobs.contains(&task.job) {
                        return true;
                    }
                    match super::job_word(&text, &task.job) {
                        super::JobWord::Alive => {
                            task.alive_ms = at.max(task.alive_ms);
                            true
                        }
                        super::JobWord::Ended(_) => false,
                        super::JobWord::Silent => !lone,
                    }
                });
            }
            Call::Observe { task, stop, monitor_only } => {
                let stopped = stop
                    && (stopped_id("", structured, &task)
                        || chat::result_text(content).any(|s| stopped_id(s, structured, &task)));
                let state = if stopped {
                    Some(super::ShellStatus::Killed)
                } else {
                    chat::result_text(content).find_map(|text| {
                        let (id, state) = status_xml(text)?;
                        (id == task
                            && !waiting_notice(incoming::field(text, "summary"), incoming::field(header(text), "note")))
                        .then_some(state)
                    })
                };
                if let Some(state) = state {
                    self.monitors.finish(&task, state, at);
                    if !monitor_only {
                        self.ended(Some(&task), None);
                    }
                }
            }
            _ => {}
        }
    }

    fn start_agent(&mut self, tool: &str, id: &str, at: Option<i64>) {
        if !id.is_empty() {
            self.known_agents.insert(id.into());
            self.agents.retain(|_, old| old.id != id);
        }
        self.agents.insert(tool.into(), Run { id: id.into(), at });
    }

    fn ended(&mut self, task: Option<&str>, tool: Option<&str>) {
        if let Some(id) = task {
            self.shells.remove(id);
            self.mcp.remove(id);
            self.agents.retain(|call, run| run.id != id || tool.is_some_and(|named| call != named));
        }
        self.tasks.retain(|id, (_, call)| Some(id.as_str()) != task && Some(call.as_str()) != tool);
        if let Some(tool) = tool {
            self.agents.remove(tool);
        }
    }

    fn report(&mut self, task: Option<&str>, tool: Option<&str>, at: Option<i64>) {
        if tool.is_some() {
            self.ended(task, tool);
        } else {
            self.ended_before(task, at);
        }
    }

    /// A report naming only the task: a run that began after it (a SendMessage revival) stays
    /// open. Without both times the report closes the run.
    fn ended_before(&mut self, task: Option<&str>, at: Option<i64>) {
        let Some(id) = task else { return };
        self.shells.remove(id);
        self.mcp.remove(id);
        self.tasks.remove(id);
        self.agents.retain(|_, run| run.id != id || run.at.zip(at).is_some_and(|(began, report)| began > report));
    }

    fn open(&self, now_ms: Option<i64>) -> Option<BackgroundWork> {
        let task = |kind| self.tasks.values().any(|(open, _)| *open == kind);
        if self.mcp.values().any(|task| now_ms.is_none_or(|now| task.live(now))) {
            Some(BackgroundWork::Mcp)
        } else if task(BackgroundWork::Workflow) {
            Some(BackgroundWork::Workflow)
        } else if !self.agents.is_empty() {
            Some(BackgroundWork::Agent)
        } else if task(BackgroundWork::Task) {
            Some(BackgroundWork::Task)
        } else if !self.shells.is_empty() {
            Some(BackgroundWork::Shell)
        } else {
            None
        }
    }
}

fn time(record: &Value) -> Option<i64> {
    record["timestamp"].as_str().and_then(chat::clock_ms)
}

/// Claude Code's asynchronous launch result (`status: async_launched` with the task id).
fn launched_task(structured: &Value) -> Option<&str> {
    (structured["status"] == "async_launched")
        .then(|| structured["taskId"].as_str().or(structured["task_id"].as_str()))
        .flatten()
        .filter(|id| valid_id(id))
}

/// The agent id of Claude Code's launch text: the first text block must start with the exact
/// "Async agent launched successfully." and name the id on its own `agentId:` line. A foreground
/// agent's answer that merely starts the same way names no id there.
fn launch_text(content: &Value) -> Option<&str> {
    let first = chat::result_text(content).next()?;
    first.trim_start().starts_with("Async agent launched successfully.").then(|| launched_agent_id(first)).flatten()
}

/// The `agentId: <id>` line of an "Async agent launched" result.
fn launched_agent_id(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix("agentId: ")?;
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))).unwrap_or(rest.len());
        Some(&rest[..end]).filter(|id| valid_id(id))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::TempDir;
    use serde_json::json;
    use std::fs::File;
    use std::io::Write;

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}})
    }

    fn result(id: &str, content: Value, data: Value) -> Value {
        json!({"type":"user","toolUseResult":data,"message":{"content":[
            {"type":"tool_result","tool_use_id":id,"content":content}]}})
    }

    fn notify(id: &str, status: &str) -> Value {
        notice(id, None, status, "")
    }

    fn notice(id: &str, tool: Option<&str>, status: &str, summary: &str) -> Value {
        let tool = tool.map_or_else(String::new, |id| format!("<tool-use-id>{id}</tool-use-id>\n"));
        json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":
            format!("<task-notification>\n<task-id>{id}</task-id>\n{tool}<status>{status}</status>\n<summary>{summary}</summary>\n</task-notification>")}})
    }

    fn open(path: &Path) -> io::Result<Option<BackgroundWork>> {
        match BackgroundWatch::new(path, 0)?.poll(|| false)? {
            BackgroundProgress::Ready(open) => Ok(open),
            _ => panic!("an unbudgeted scan must finish"),
        }
    }

    #[test]
    fn two_reports_in_one_delivery_close_both_jobs() {
        let dir = TempDir::new("two-reports");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |r| writeln!(file, "{r}").unwrap();
        let mut blocks = Vec::new();
        for id in ["b1", "b2"] {
            append(call(id, "PowerShell", json!({"command":"build"})));
            append(result(id, json!("no output path"), json!({"backgroundTaskId":id})));
            blocks.push(json!({"type":"text","text":notify(id,"completed")["message"]["content"]}));
        }
        assert_eq!(open(&path).unwrap(), Some(BackgroundWork::Shell));
        append(json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":blocks}}));
        assert_eq!(open(&path).unwrap(), None);
    }

    #[test]
    fn review_chat_and_watch_agree_on_id_only_moves_and_terminal_reports() {
        use crate::transcript::{Reader, ShellStatus};
        let dir = TempDir::new("goal-parity");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |r| writeln!(file, "{r}").unwrap();
        append(call("ps", "PowerShell", json!({"command":"build"})));
        append(result("ps", json!("no output path"), json!({"backgroundTaskId":"b1"})));
        let chat =
            || Reader::open(&path, 8192).unwrap().background_shells().iter().any(|s| s.status == ShellStatus::Running);
        assert!(chat() && open(&path).unwrap() == Some(BackgroundWork::Shell));
        append(call("stop", "TaskStop", json!({"task_id":"b1"})));
        append(result("stop", json!("stopped"), json!({"task_id":"b1","task_type":"local_bash"})));
        assert!(!chat() && open(&path).unwrap().is_none());
    }

    #[test]
    fn review_progress_and_agent_wait_reports_leave_the_launch_open_in_both_readers() {
        use crate::transcript::Reader;
        let dir = TempDir::new("goal-agent-progress");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |r| writeln!(file, "{r}").unwrap();
        append(call("a", "Agent", json!({})));
        append(result("a", json!("started"), json!({"agentId":"fixture","status":"async_launched"})));
        for (status, summary) in
            [("running", "running"), ("completed", "Agent \"fixture\" is waiting on its own background work")]
        {
            append(notice("fixture", Some("a"), status, summary));
            assert_eq!(open(&path).unwrap(), Some(BackgroundWork::Agent));
            assert!(Reader::open(&path, 8192).unwrap().launched()[0].open);
        }
        append(notice("fixture", Some("a"), "completed", "finished"));
        assert_eq!(open(&path).unwrap(), None);
        assert!(!Reader::open(&path, 8192).unwrap().launched()[0].open);
    }

    #[test]
    fn review_report_body_and_unrelated_stop_result_cannot_close_work() {
        use crate::transcript::Reader;
        let dir = TempDir::new("goal-task-header");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |r| writeln!(file, "{r}").unwrap();
        append(call("wf", "Workflow", json!({})));
        append(result(
            "wf",
            json!("started"),
            json!({"status":"async_launched","taskId":"fixture","taskType":"local_workflow"}),
        ));
        append(json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":
            "<task-notification><task-id>other</task-id><status>completed</status><result>Example: <tool-use-id>wf</tool-use-id></result></task-notification>"}}));
        assert_eq!(open(&path).unwrap(), Some(BackgroundWork::Workflow));
        append(call("stop", "TaskStop", json!({"task_id":"other"})));
        append(result("stop", json!("not this task"), json!({"task_id":"fixture","task_type":"local_workflow"})));
        assert!(Reader::open(&path, 8192).unwrap().launched()[0].open);
    }

    #[test]
    fn review_task_output_is_not_a_completion_header() {
        use crate::transcript::{Reader, ShellStatus};
        let dir = TempDir::new("goal-observe-output");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        for record in [
            call("shell", "Bash", json!({"command":"build"})),
            result("shell", json!("started"), json!({"backgroundTaskId":"b1"})),
            call("query", "TaskOutput", json!({"task_id":"b1"})),
            result(
                "query",
                json!(
                    "<retrieval_status>not_ready</retrieval_status>\n<task_id>b1</task_id>\n<output>example: <status>completed</status></output>"
                ),
                Value::Null,
            ),
        ] {
            writeln!(file, "{record}").unwrap();
        }
        let chat = Reader::open(&path, 8192).unwrap().background_shells()[0].status;
        assert_eq!((chat, open(&path).unwrap()), (ShellStatus::Running, Some(BackgroundWork::Shell)));
        for record in [
            call("again", "TaskOutput", json!({"task_id":"b1"})),
            result(
                "again",
                json!("<task_id>b1</task_id><status>completed</status><output>still running</output>"),
                Value::Null,
            ),
        ] {
            writeln!(file, "{record}").unwrap();
        }
        let chat = Reader::open(&path, 8192).unwrap().background_shells()[0].status;
        assert_eq!((chat, open(&path).unwrap()), (ShellStatus::Finished(None), None));
    }

    #[test]
    fn old_launches_stay_open_until_their_own_terminal_notification() {
        let dir = TempDir::new("background-watch");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |value: Value| writeln!(file, "{value}").unwrap();
        append(notify("mcp-id", "completed")); // Before the launch doesn't close it.
        append(call("mcp", "mcp__workers__run", json!({})));
        append(result(
            "mcp",
            json!([{"type":"text","text":
                "MCP tool \"workers/run\" started server-side task job_fixture. It was moved to the background as task mcp-id and keeps running on the server."
            }]),
            Value::Null,
        ));
        append(call("agent", "Agent", json!({"run_in_background": false})));
        append(result("agent", json!("Async agent launched"), json!({"status":"async_launched","agentId":"agent-id"})));
        append(call("shell", "PowerShell", json!({"run_in_background":true})));
        append(result(
            "shell",
            json!("Command running in background with ID: shell-id. Output is being written to: C:\\fixture\\out"),
            Value::Null,
        ));
        append(json!({"type":"assistant","message":{"content":"x".repeat(530 * 1024),"stop_reason":"end_turn"}}));
        let open = || open(&path).unwrap();
        assert_eq!(open(), Some(BackgroundWork::Mcp));
        append(notify("some-other-id", "completed"));
        append(notify("mcp-id", "running"));
        assert_eq!(open(), Some(BackgroundWork::Mcp));
        append(notify("mcp-id", "failed"));
        assert_eq!(open(), Some(BackgroundWork::Agent));
        append(notify("agent-id", "killed"));
        assert_eq!(open(), Some(BackgroundWork::Shell));
        append(notify("shell-id", "completed"));
        assert_eq!(open(), None);
        assert_eq!(
            BackgroundWatch::new(&path, 0).unwrap().poll(|| true).unwrap(),
            BackgroundProgress::Scanning,
            "an interrupted check never reports all clear"
        );
    }

    #[test]
    fn tool_results_without_the_matching_launch_do_not_count_as_background_work() {
        let dir = TempDir::new("not-background-watch");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let fake =
            "MCP tool \"fixture/job\" started server-side task job. It was moved to the background as task other.";
        for record in [
            call("read", "Read", json!({})),
            result("read", json!(fake), Value::Null),
            call("print", "Bash", json!({"command":"print the sample notice"})),
            result(
                "print",
                json!("Command running in background with ID: sample. Output is being written to: sample.output"),
                json!({"stdout":"sample notice","interrupted":false}),
            ),
            call("agent", "Agent", json!({"run_in_background":true})),
            result("agent", json!("finished"), json!({"status":"completed","agentId":"agent"})),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":fake}]}}),
        ] {
            writeln!(file, "{record}").unwrap();
        }
        assert_eq!(open(&path).unwrap(), None);
        write!(file, "{{").unwrap();
        let partial = BackgroundWatch::new(&path, 0).unwrap().poll(|| false).unwrap();
        assert_eq!(partial, BackgroundProgress::Partial, "never all clear while a record is half written");
    }

    #[test]
    fn agent_waits_then_finishes_and_can_be_revived_with_a_new_call_id() {
        let dir = TempDir::new("agent-wait");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |v: Value| writeln!(file, "{v}").unwrap();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        append(call("agent", "Agent", json!({})));
        append(result("agent", json!("Async agent launched"), json!({"status":"async_launched","agentId":"agent-id"})));
        append(notice(
            "agent-id",
            Some("agent"),
            "completed",
            "Agent \"fixture\" is waiting on its own background work",
        ));
        let running = BackgroundProgress::Ready(Some(BackgroundWork::Agent));
        assert_eq!(watch.poll(|| false).unwrap(), running);
        append(call("output", "TaskOutput", json!({"task_id":"agent-id"})));
        append(result(
            "output",
            json!(
                "<task_id>agent-id</task_id><status>completed</status><summary>Agent \"fixture\" is waiting on its own background work</summary>"
            ),
            Value::Null,
        ));
        assert_eq!(watch.poll(|| false).unwrap(), running);
        append(notice("agent-id", None, "completed", "Agent \"fixture\" finished"));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        append(call("failed-send", "SendMessage", json!({"to":"agent-id"})));
        append(result("failed-send", json!("not sent"), json!({"success":false,"resumedAgentId":"agent-id"})));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        append(call("send", "SendMessage", json!({"to":"agent-id","recipient":"agent-id"})));
        append(result(
            "send",
            json!([{"type":"text","text":"{\"success\":true,\"resumedAgentId\":\"agent-id\"}"}]),
            Value::Null,
        ));
        append(notice("agent-id", Some("agent"), "completed", "Agent \"fixture\" finished"));
        assert_eq!(watch.poll(|| false).unwrap(), running, "an old report must not close the revived run");
        append(notice("agent-id", Some("send"), "completed", "Agent \"fixture\" finished"));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    #[test]
    fn automatic_shell_moves_and_confirmed_task_stops_need_no_output_path_or_notification() {
        let dir = TempDir::new("background-moved");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |v: Value| writeln!(file, "{v}").unwrap();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        for (tool, task, text, data) in [
            (
                "shell-a",
                "shell-id-a",
                "Command was moved to the background (ID: shell-id-a) so that a message can reach you; it was not interrupted. Output is being written to: C:\\fixture\\out",
                Value::Null,
            ),
            ("shell-b", "shell-id-b", "No separate output path", json!({"backgroundTaskId":"shell-id-b"})),
        ] {
            append(call(tool, "Bash", json!({})));
            append(result(tool, json!(text), data));
            assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Shell)));
            append(call("stop", "TaskStop", json!({"task_id":task})));
            append(result("stop", json!("not the task"), json!({"task_id":"another-task","task_type":"local_bash"})));
            assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Shell)));
            append(call("stop", "TaskStop", json!({"task_id":task})));
            let details = json!({"message":format!("Successfully stopped task: {task} (fixture)"),"task_id":task,"task_type":"local_bash"});
            append(if tool == "shell-a" {
                result("stop", json!([{"type":"text","text":details.to_string()}]), Value::Null)
            } else {
                result("stop", json!("stopped"), details)
            });
            assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        }
        append(call("agent", "Agent", json!({})));
        append(result("agent", json!("Async agent launched"), json!({"status":"async_launched","agentId":"agent-id"})));
        append(call("stop-agent", "TaskStop", json!({"task_id":"agent-id"})));
        append(result(
            "stop-agent",
            json!("Successfully stopped task: agent-id (fixture)"),
            json!({"task_id":"agent-id","task_type":"local_agent"}),
        ));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        append(notify("agent-id", "killed"));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    #[test]
    fn attachment_ignores_previous_process_and_budgeted_polls_resume_from_their_cursor() {
        let dir = TempDir::new("background-cursor");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let shell = |id: &str, task: &str| {
            [call(id, "Bash", json!({})), result(id, json!(""), json!({"backgroundTaskId":task}))]
        };
        for record in shell("old", "old-id") {
            writeln!(file, "{record}").unwrap();
        }
        write!(file, "{{").unwrap(); // A record started before attachment should not be parsed.
        let floor = file.metadata().unwrap().len();
        let mut watch = BackgroundWatch::new(&path, floor).unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Partial, "wait for the final newline");
        writeln!(file, "}}").unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        for record in shell("new", "new-id") {
            writeln!(file, "{record}").unwrap();
        }
        let budget = std::cell::Cell::new(0);
        assert_eq!(
            watch
                .poll(|| {
                    let n = budget.get();
                    budget.set(n + 1);
                    n > 0
                })
                .unwrap(),
            BackgroundProgress::Scanning,
        );
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Shell)));
        assert_eq!(
            watch.poll(|| true).unwrap(),
            BackgroundProgress::Ready(Some(BackgroundWork::Shell)),
            "no scan of unchanged data"
        );
        writeln!(file, "{}", notify("new-id", "completed")).unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    fn at(mut record: Value, time: &str) -> Value {
        record["timestamp"] = json!(time);
        record
    }

    fn system(task: &str, tool: Option<&str>, time: &str) -> Value {
        let mut record = json!({"type":"system","subtype":"task_notification","task_id":task,"status":"completed",
            "summary":"Agent \"fixture\" finished","timestamp":time});
        if let Some(tool) = tool {
            record["tool_use_id"] = json!(tool);
        }
        record
    }

    #[test]
    fn a_report_without_a_call_closes_only_runs_that_began_before_it() {
        let dir = TempDir::new("background-system-report");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |v: Value| writeln!(file, "{v}").unwrap();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        let running = BackgroundProgress::Ready(Some(BackgroundWork::Agent));
        append(call("agent", "Agent", json!({})));
        append(at(
            result("agent", json!("Async agent launched"), json!({"status":"async_launched","agentId":"agent-id"})),
            "2026-11-28T10:00:00.000Z",
        ));
        append(call("send", "SendMessage", json!({"to":"agent-id"})));
        append(at(
            result("send", json!("sent"), json!({"success":true,"resumedAgentId":"agent-id"})),
            "2026-11-28T10:05:00.000Z",
        ));
        // Written after the revival, but about the first run (its time is earlier).
        append(system("agent-id", None, "2026-11-28T10:04:59.000Z"));
        assert_eq!(watch.poll(|| false).unwrap(), running, "the revived run is still open");
        append(at(notify("agent-id", "completed"), "2026-11-28T10:04:59.000Z"));
        assert_eq!(watch.poll(|| false).unwrap(), running, "same earlier report in a notification envelope");
        append(system("agent-id", None, "2026-11-28T10:09:00.000Z"));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));

        // A report naming its call closes exactly that run, whatever its time.
        append(call("again", "SendMessage", json!({"to":"agent-id"})));
        append(at(
            result("again", json!("sent"), json!({"success":true,"resumedAgentId":"agent-id"})),
            "2026-11-28T11:00:00.000Z",
        ));
        append(system("agent-id", Some("send"), "2026-11-28T12:00:00.000Z"));
        assert_eq!(watch.poll(|| false).unwrap(), running, "a report of the earlier call");
        append(system("agent-id", Some("again"), "2026-11-28T10:00:00.000Z"));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));

        // Records without times keep closing the run, as before.
        append(call("untimed", "Agent", json!({})));
        append(result("untimed", json!("Async agent launched"), json!({"status":"async_launched","agentId":"other"})));
        assert_eq!(watch.poll(|| false).unwrap(), running);
        append(json!({"type":"system","subtype":"task_notification","task_id":"other","status":"failed"}));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    #[test]
    fn an_agent_launch_without_a_structured_result_is_named_by_its_text() {
        let dir = TempDir::new("background-agent-text");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |v: Value| writeln!(file, "{v}").unwrap();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        let text = "Async agent launched successfully. (This tool result is internal metadata.)\n\
                    agentId: a6d59cb537d111745 (internal ID - do not mention to user. Use SendMessage with to: 'a6d59cb537d111745')";
        // Neither marked to run in the background nor with a structured result: the text says so.
        append(call("agent", "Agent", json!({})));
        append(result("agent", json!([{"type":"text","text":text}]), Value::Null));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Agent)));
        append(
            json!({"type":"system","subtype":"task_notification","task_id":"a6d59cb537d111745","status":"completed"}),
        );
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None), "closed by its agent id alone");
        assert_eq!(launched_agent_id("agentId: bad id"), Some("bad"));
        assert_eq!(launched_agent_id("no agent here"), None);
        // An ordinary foreground answer is not a launch, nor is one that only starts like it, names
        // an id elsewhere, or names it in a later block.
        for (tool, content) in [
            ("fg", json!("The answer is 4.")),
            (
                "fg-like",
                json!(
                    "Async agent launched in the fixture, as asked.
agentId: own-id"
                ),
            ),
            ("fg-no-id", json!("Async agent launched successfully. No id here.")),
            (
                "fg-later",
                json!([{"type":"text","text":"Report: all good."},
                    {"type":"text","text":"Async agent launched successfully.
agentId: later-id"}]),
            ),
        ] {
            append(call(tool, "Agent", json!({})));
            append(result(tool, content, Value::Null));
            assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None), "{tool}");
        }
        // Marked to run in the background, it is a launch, but an id only from the launch text.
        append(call("bg", "Agent", json!({"run_in_background":true})));
        append(result(
            "bg",
            json!([{"type":"text","text":"Started.
agentId: not-from-here"}]),
            Value::Null,
        ));
        append(json!({"type":"system","subtype":"task_notification","task_id":"not-from-here","status":"completed"}));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Agent)));
        append(notice("anything", Some("bg"), "completed", ""));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None), "its call closes it");
    }

    #[test]
    fn a_watch_opened_before_its_transcript_is_deleted_still_reads_it_to_the_end() {
        let dir = TempDir::new("background-deleted");
        let path = dir.0.join("left.jsonl");
        let mut file = File::create(&path).unwrap();
        writeln!(file, "{}", call("agent", "Agent", json!({"run_in_background":true}))).unwrap();
        writeln!(
            file,
            "{}",
            result("agent", json!("Async agent launched"), json!({"status":"async_launched","agentId":"a1"}))
        )
        .unwrap();
        drop(file);
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Agent)));
        assert!(BackgroundWatch::new(&path, 0).is_err(), "gone before a watch opened it: unreadable");
        // A watch opened ahead of time takes the carried work before its first poll.
        let later = dir.0.join("later.jsonl");
        File::create(&later).unwrap();
        let mut ahead = BackgroundWatch::new(&later, 0).unwrap();
        ahead.inherit(watch.carry());
        assert_eq!(ahead.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Agent)));
    }

    #[test]
    fn workflows_and_other_async_tasks_hold_until_their_notification() {
        let dir = TempDir::new("background-workflow");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |v: Value| writeln!(file, "{v}").unwrap();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        append(call("wf", "Workflow", json!({"script":"..."})));
        append(result(
            "wf",
            json!("Workflow launched in background. Task ID: w1ongvg0h\nSummary: fixture"),
            json!({"status":"async_launched","taskId":"w1ongvg0h","taskType":"local_workflow"}),
        ));
        append(call("wf-text", "Workflow", json!({})));
        append(result("wf-text", json!("Workflow launched in background. Task ID: w2text\nSummary: x"), Value::Null));
        append(call("remote", "RemoteAgent", json!({})));
        append(result(
            "remote",
            json!("started"),
            json!({"status":"async_launched","taskId":"r1","taskType":"remote_agent"}),
        ));
        append(call("read", "Read", json!({})));
        append(result("read", json!("Workflow launched in background. Task ID: fake"), json!({"status":"done"})));
        let workflow = BackgroundProgress::Ready(Some(BackgroundWork::Workflow));
        assert_eq!(watch.poll(|| false).unwrap(), workflow);
        append(notice("w1ongvg0h", Some("wf"), "completed", "Dynamic workflow \"fixture\" completed"));
        assert_eq!(watch.poll(|| false).unwrap(), workflow, "the text-only launch is still running");
        append(notice("w2text", None, "failed", ""));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Task)));
        append(call("stop", "TaskStop", json!({"task_id":"r1"})));
        append(result(
            "stop",
            json!("Successfully stopped task: r1"),
            json!({"task_id":"r1","task_type":"remote_agent"}),
        ));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    #[test]
    fn work_open_when_the_session_was_left_carries_into_the_one_that_follows() {
        let dir = TempDir::new("background-carry");
        let old = dir.0.join("old.jsonl");
        let new = dir.0.join("new.jsonl");
        let mut file = File::create(&old).unwrap();
        for record in [
            call("toolu_agent", "Agent", json!({"run_in_background":true})),
            result(
                "toolu_agent",
                json!("Async agent launched"),
                json!({"status":"async_launched","agentId":"a6d59cb537d111745"}),
            ),
            call("shell", "Bash", json!({})),
            result("shell", json!(""), json!({"backgroundTaskId":"shell-id"})),
            call("pending", "Agent", json!({"run_in_background":true})),
        ] {
            writeln!(file, "{record}").unwrap();
        }
        let mut before = BackgroundWatch::new(&old, 0).unwrap();
        assert_eq!(before.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Agent)));
        let carry = before.carry();
        assert!(carry.0.calls.is_empty(), "a call without its result is not carried");

        // The new session starts with /clear; the agent and the shell report into it.
        let mut file = File::create(&new).unwrap();
        writeln!(
            file,
            "{}",
            json!({"type":"system","subtype":"local_command","content":"<command-name>/clear</command-name>"})
        )
        .unwrap();
        let mut watch = BackgroundWatch::carrying(&new, 0, carry.clone()).unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Agent)));
        assert_eq!(BackgroundWatch::new(&new, 0).unwrap().poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        writeln!(file, "{}", notice("a6d59cb537d111745", Some("toolu_agent"), "completed", "Agent \"x\" finished"))
            .unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Shell)));
        drop(file);
        // A replaced transcript is rescanned from the carried work, not from nothing.
        std::fs::write(&new, "").unwrap();
        let mut file = File::create(&new).unwrap();
        writeln!(file, "{}", json!({"type":"user","message":{"content":"replaced"}})).unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Agent)));
        writeln!(file, "{}", notify("a6d59cb537d111745", "completed")).unwrap();
        writeln!(file, "{}", notify("shell-id", "completed")).unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    #[test]
    #[ignore = "read-only check; set CS_BACKGROUND_BEFORE and CS_BACKGROUND_AFTER to a session and the one its /clear started"]
    fn carry_across_a_real_clear() {
        let before = PathBuf::from(std::env::var_os("CS_BACKGROUND_BEFORE").unwrap());
        let after = PathBuf::from(std::env::var_os("CS_BACKGROUND_AFTER").unwrap());
        let mut old = BackgroundWatch::new(&before, 0).unwrap();
        let open = old.poll(|| false).unwrap();
        let mut watch = BackgroundWatch::carrying(&after, 0, old.carry()).unwrap();
        let mut fresh = BackgroundWatch::new(&after, 0).unwrap();
        eprintln!(
            "before: {open:?}; after, carried: {:?}; after, alone: {:?}",
            watch.poll(|| false),
            fresh.poll(|| false)
        );
        let mut agents: Vec<_> = old.work.agents.values().map(|run| run.id.clone()).collect();
        agents.sort();
        eprintln!("agents open before /clear: {agents:?}");
        let mut left: Vec<_> = watch.work.agents.values().map(|run| run.id.clone()).collect();
        left.sort();
        eprintln!("agents still open after: {left:?}");
    }

    #[test]
    #[ignore = "read-only measurement; set CS_BACKGROUND_TRANSCRIPT to a local main transcript"]
    fn measure_background_watch_on_a_real_transcript() {
        let path = PathBuf::from(std::env::var_os("CS_BACKGROUND_TRANSCRIPT").unwrap());
        let bytes = std::fs::metadata(&path).unwrap().len();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        let start = std::time::Instant::now();
        let mut slices = 0;
        loop {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            slices += 1;
            if matches!(watch.poll(|| std::time::Instant::now() >= until).unwrap(), BackgroundProgress::Ready(_)) {
                break;
            }
        }
        let elapsed = start.elapsed();
        let start = std::time::Instant::now();
        for _ in 0..10 {
            assert!(matches!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(_)));
        }
        eprintln!(
            "{bytes} bytes: {slices} scan slices, {elapsed:?} total, {:?} per unchanged poll",
            start.elapsed() / 10
        );
    }
}
