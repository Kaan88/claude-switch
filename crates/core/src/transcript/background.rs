//! Background Bash and MCP task records. Never infer a process, path, or completion from disk.
//!
//! An MCP tool call that runs long is moved to the background by Claude Code. The transcript
//! then holds, and only holds: the tool's result naming the task ("MCP tool "server/tool"
//! started server-side task JOB. It was moved to the background as task ID ..."), a
//! `<task-notification>` user record when it ends (status, a summary "MCP task JOB (server/tool)
//! completed." and the result), and a TaskStop result with `task_type: "mcp_task"` when it was
//! stopped. Progress the server reports while it runs is kept by the CLI in memory only.
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::bridge::WorkerCall;

use serde_json::Value;

use super::incoming::{field, result};
use super::workflow::{WorkflowLaunch, WorkflowMeta};
use super::{AgentEnd, EndSource, ItemId, ToolState, chat};

#[cfg(test)]
mod monitor_tests;
mod sidechain;
mod watch;
pub(super) use sidechain::Sidechain;
pub use watch::{BackgroundCarry, BackgroundProgress, BackgroundWatch, BackgroundWork, MonitorCarry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellStatus {
    Running,
    Finished(Option<i32>),
    Killed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundShell {
    pub kind: ShellKind,
    pub tool: ItemId,
    pub id: String,
    pub command: String,
    pub output: String,
    pub status: ShellStatus,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    Command,
    Monitor { expires_ms: Option<i64> },
}

impl BackgroundShell {
    pub fn is_monitor(&self) -> bool {
        matches!(self.kind, ShellKind::Monitor { .. })
    }

    /// The next time this row can change even without a transcript write.
    pub fn monitor_expiry(&self) -> Option<i64> {
        match (self.status, self.kind) {
            (ShellStatus::Running, ShellKind::Monitor { expires_ms }) => expires_ms,
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpStatus {
    Running,
    Completed,
    Failed,
    Stopped,
    /// A notification arrived without a recognized outcome.
    Reported,
}

/// A background MCP task as the transcript records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpTask {
    /// The MCP tool call that started it.
    pub tool: ItemId,
    /// Claude Code's task id (what TaskStop takes).
    pub id: String,
    /// The server's own task id.
    pub job: String,
    /// `server/tool`.
    pub name: String,
    pub worker_call: Option<Arc<WorkerCall>>,
    /// True only when this task originated from a verified workers-bridge launch in this session's
    /// transcript (`mcp__workers__run` / `result` / `cancel`) or was carried from one across a
    /// handover. Never set by display-only bridge lookups or arbitrary MCP tools.
    pub worker_launch: bool,
    pub status: McpStatus,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    /// The notification's summary and result, when it ended with one (at most 64 KiB).
    pub summary: Option<String>,
    pub result: Option<String>,
    /// A task the transcript itself cannot end (one carried from the session a handover left,
    /// or a worker job known only from a `result` call on it) is closed as reported at this time
    /// when nothing has said more of it: a phantom must not hold the goal or the panel for ever.
    pub expires_ms: Option<i64>,
}

impl McpTask {
    /// Whether `job` read directly from the workers bridge matches this verified worker launch.
    pub fn matches_bridge_job(&self, job: &crate::bridge::Job) -> bool {
        if !self.worker_launch || job.id != self.job {
            return false;
        }
        if let Some(call) = &self.worker_call {
            if let (Some(expected), Some(actual)) = (&call.worker, &job.worker)
                && !expected.eq_ignore_ascii_case(actual)
            {
                return false;
            }
            if let (Some(expected), Some(actual)) = (&call.label, &job.label)
                && expected != actual
            {
                return false;
            }
        }
        if let Some(start_ms) = self.start_ms.filter(|&t| t > 0)
            && job.started_ms > 0
            && job.started_ms.saturating_add(60_000) < start_ms as u64
        {
            return false;
        }
        true
    }
}

/// How long a task without its own start in the transcript stays running after its last sign of
/// life (its start, or a `result` call that said it still runs). The workers' own limit is at
/// most a few hours; one not heard of for this long is taken as over.
pub const UNSEEN_TASK_MS: i64 = 4 * 3600 * 1000;

/// A worker job named by a `result` (or `cancel`) call whose start is not in this transcript:
/// it was started by the session a handover left, or before a `/clear`.
#[derive(Clone, Debug)]
struct JobSeen {
    /// The first call that named it: the row's place and identity (the goal's back-off keys on
    /// it, so it must not move with each look).
    first: ItemId,
    /// The newest call that said something of it.
    tool: ItemId,
    /// The newest time a call's result said it still runs, else the first call's time.
    alive_ms: Option<i64>,
    /// What a call's result said of its end.
    end: Option<McpEnd>,
}

/// What a tool call's result moved to the background (`toolUseResult.status: "async_launched"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchKind {
    /// An Agent call that runs in the background (also one Ctrl+B moved there).
    Agent,
    /// A Workflow call.
    Workflow,
}

/// A background agent or workflow as the transcript records it: started by its call's result,
/// over once a `<task-notification>` or a stop names its task id. Claude Code 2.1.332 writes
/// `{status: "async_launched", agentId, isAsync, …}` for an agent (the notification's task id is
/// the agent's id) and `{status: "async_launched", taskId, taskType: "local_workflow", runId, …}`
/// for a workflow; a TaskStop's result is `{task_id, task_type, message, command}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launched {
    /// The result that named it.
    pub at: ItemId,
    /// Claude Code's task id.
    pub id: String,
    pub kind: LaunchKind,
    /// Nothing has named it since: it may still run.
    pub open: bool,
    /// What a workflow's result says of its run (id, name, folder, script).
    pub workflow: Option<WorkflowLaunch>,
    /// The result's time.
    pub start_ms: Option<i64>,
    /// How a notification or a TaskStop ended it, and when.
    pub end: Option<(McpStatus, Option<i64>)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResultDetails {
    pub text: String,
    pub timestamp: Option<String>,
}

impl ResultDetails {
    /// Explicit saved-output labels, not paths scraped from surrounding prose.
    pub fn saved_paths(&self) -> impl Iterator<Item = &str> {
        self.text.lines().filter_map(saved_path).take(16)
    }
}

fn saved_path(line: &str) -> Option<&str> {
    let line = line.trim();
    let path = ["Saved to:", "Saved file:", "Image saved to:", "Wrote file:"]
        .iter()
        .find_map(|prefix| line.strip_prefix(prefix))?
        .trim();
    let path = ['`', '"'].into_iter().find_map(|quote| path.strip_prefix(quote)?.strip_suffix(quote)).unwrap_or(path);
    (!path.is_empty() && path.len() <= 4096 && !path.chars().any(char::is_control)).then_some(path)
}

#[derive(Default)]
pub(super) struct Background {
    /// Shell calls by tool use id: their row, command, start time and whether they asked to run
    /// in the background. One that did not is kept only until its result shows it stayed in
    /// the foreground.
    launches: BTreeMap<String, (ItemId, String, Option<i64>, bool)>,
    starts: BTreeMap<String, Start>,
    monitor_calls: BTreeMap<String, (ItemId, String, Option<i64>)>,
    monitor_starts: BTreeMap<String, (String, Option<i64>)>,
    status: BTreeMap<String, (ItemId, ShellStatus, Option<i64>)>,
    observers: BTreeMap<String, (String, bool)>,
    observations: BTreeMap<String, Observation>,
    /// MCP tool calls by tool use id: their row and start time.
    mcp_calls: BTreeMap<String, McpCall>,
    /// MCP tasks started, by task id: the call's row, start time, server task id and name.
    mcp_starts: BTreeMap<String, McpStart>,
    /// How each MCP task ended, by task id.
    mcp_ends: BTreeMap<String, McpEnd>,
    /// Even an unlabeled notification closes a matching MCP task. Retain just its status and
    /// position so it can match a start loaded later from an earlier page.
    notifications: BTreeMap<String, McpEnd>,
    /// Agents and workflows a call's result moved to the background, by task id: the result's
    /// row and what it is.
    launched: BTreeMap<String, (ItemId, LaunchKind)>,
    /// What a workflow's launch result says, and when, by task id.
    workflow_launches: BTreeMap<String, (WorkflowLaunch, Option<i64>)>,
    /// `Workflow` calls by tool use id: the meta of the inline script, when it had one.
    workflow_calls: BTreeMap<String, (ItemId, Option<WorkflowMeta>)>,
    /// Agent (or Task) calls by tool use id: whether they asked to run in the background.
    agent_calls: BTreeMap<String, bool>,
    /// The newest `<task-notification>` status by task id. A background agent's task id is its
    /// agent id (the `agent-<id>.jsonl` file's).
    agent_ends: BTreeMap<String, (ItemId, AgentEnd)>,
    /// The newest "is waiting on its own background work" notice by task id: where it stands in
    /// the transcript. Claude Code writes it each time an agent stops while its own shells,
    /// monitors or agents still run, and the same task id notifies again when it really ends.
    /// Ordered by position, never by time: one notice comes as a user record and again as a queued
    /// attachment, a moment apart (owner, 2026-12-01).
    agent_waits: BTreeMap<String, ItemId>,
    /// How long the agent had run (`<usage><duration_ms>`) by its newest waiting notice, and by
    /// its newest end notice with that notice's time, where they say. A queued waiting notice can
    /// be written after the end notice that followed it, as one was after a TaskStop (owner,
    /// 2026-12-09: "Waiting" for hours after the end); see [`Self::late_wait`].
    agent_wait_runs: BTreeMap<String, u64>,
    agent_end_runs: BTreeMap<String, (u64, i64)>,
    /// The newest successful TaskStop by task id, whether or not a notice is known yet: history
    /// pages in backwards, so a stop may be read before the notice it ends (owner: order by
    /// position, never by read order).
    agent_stops: BTreeMap<String, ItemId>,
    /// Where each SendMessage to an agent id stands. A stopped agent comes back only by one, so a
    /// waiting notice written after a stop (a queued one delivered late) reopens the agent only
    /// when a message lies between the two.
    agent_sends: BTreeMap<String, std::collections::BTreeSet<ItemId>>,
    /// The `name` an Agent call was given, by its tool call id, and (once it launched in the
    /// background) by the agent id: SendMessage may address an agent by either.
    agent_call_names: BTreeMap<String, String>,
    agent_names: BTreeMap<String, String>,
    /// The agent a launch result named, by the Agent call's id, so a name read after it still links.
    agent_launch_ids: BTreeMap<String, String>,
    /// `mcp__workers__result` and `cancel` calls by tool use id: their row, time, the jobs they
    /// name and whether they cancel.
    wait_calls: BTreeMap<String, (ItemId, Option<i64>, Vec<String>, bool)>,
    /// Worker jobs named by such calls, by job id.
    jobs_seen: BTreeMap<String, JobSeen>,
    /// MCP task notifications by the server's job id (the summary names it).
    job_ends: BTreeMap<String, McpEnd>,
}

#[derive(Clone)]
struct McpCall {
    tool: ItemId,
    time: Option<i64>,
    worker_call: Option<Arc<WorkerCall>>,
}

struct McpStart {
    call: McpCall,
    at: ItemId,
    job: String,
    name: String,
}

struct Observation {
    at: ItemId,
    details: ResultDetails,
    stopped: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct McpEnd {
    at: ItemId,
    status: McpStatus,
    time: Option<i64>,
    summary: Option<String>,
    result: Option<String>,
}

/// The most of an MCP task's result kept in memory.
const MCP_RESULT_MAX: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Start {
    id: String,
    output: String,
    /// The id is the one in the record's structured result, which Claude Code writes: not a
    /// line the command may have printed itself.
    sure: bool,
}

pub(super) fn bounded_text(content: &Value) -> String {
    const MAX: usize = 32 * 1024;
    let mut text = String::new();
    for raw in chat::result_text(content).take(32) {
        let cap = MAX.saturating_sub(text.len());
        if cap <= 1 {
            break;
        }
        let raw = &raw[..raw.floor_char_boundary(raw.len().min(cap - 1))];
        let start = raw.trim_start();
        if ![
            "Monitor started (task ",
            "Command running in background",
            "Command was moved to the background",
            "Stopped task ",
            "Successfully stopped task: ",
            "<retrieval_status>",
            "<task_id>",
            "MCP tool \"",
        ]
        .iter()
        .any(|prefix| start.starts_with(prefix))
            && !(start.starts_with('{') && start.contains("\"task_id\"") && start.contains("\"task_type\""))
            && ![b"https://".as_slice(), b"http://"]
                .into_iter()
                .any(|scheme| raw.as_bytes().windows(scheme.len()).any(|window| window.eq_ignore_ascii_case(scheme)))
            && !raw.lines().any(|line| saved_path(line).is_some())
            && !worker_status(start)
        {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(raw);
    }
    text
}

impl Background {
    pub(super) fn tool(&mut self, tool: &str, item: ItemId, name: &str, input: &Value, timestamp: Option<&str>) {
        if name.starts_with("mcp__") {
            // Only `run` on a recognized workers bridge names the job's worker, effort and folder;
            // `result`, `cancel` and `list` take a job id and would show an empty worker call.
            let worker_call = crate::bridge::is_worker_run_tool(name).then(|| Arc::new(WorkerCall::from_input(input)));
            self.mcp_calls
                .insert(tool.into(), McpCall { tool: item, time: timestamp.and_then(chat::clock_ms), worker_call });
        }
        if crate::bridge::is_worker_result_tool(name) || crate::bridge::is_worker_cancel_tool(name) {
            let mut jobs: Vec<String> = ["job", "job_id"]
                .iter()
                .filter_map(|key| input[*key].as_str())
                .chain(input["jobs"].as_array().into_iter().flatten().filter_map(Value::as_str))
                .filter(|job| valid_id(job))
                .map(str::to_owned)
                .take(32)
                .collect();
            jobs.dedup();
            if !jobs.is_empty() {
                let time = timestamp.and_then(chat::clock_ms);
                self.wait_calls.insert(tool.into(), (item, time, jobs, crate::bridge::is_worker_cancel_tool(name)));
            }
        }
        if name == "Workflow" {
            let meta = input["script"].as_str().and_then(super::workflow::parse_meta);
            self.workflow_calls.insert(tool.into(), (item, meta));
        }
        if name == "SendMessage"
            && let Some(to) =
                input["to"].as_str().or(input["recipient"].as_str()).filter(|s| !s.is_empty() && s.len() <= 128)
        {
            self.agent_sends.entry(to.into()).or_default().insert(item);
        }
        if matches!(name, "Agent" | "Task") {
            self.agent_calls.insert(tool.into(), input["run_in_background"] == true);
            if let Some(name) = input["name"].as_str().filter(|s| !s.is_empty() && s.len() <= 128) {
                self.agent_call_names.insert(tool.into(), name.into());
                if let Some(id) = self.agent_launch_ids.get(tool) {
                    self.agent_names.insert(id.clone(), name.into());
                }
            }
        }
        if name == "Monitor" {
            let label = monitor_label(input);
            self.monitor_calls.insert(tool.into(), (item, label, timestamp.and_then(chat::clock_ms)));
        }
        if matches!(name, "Bash" | "PowerShell")
            && let Some(command) = input["command"].as_str()
        {
            let asked = input["run_in_background"].as_bool() == Some(true);
            let command = command.chars().take(240).collect();
            self.launches.insert(tool.into(), (item, command, timestamp.and_then(chat::clock_ms), asked));
        }
        if matches!(name, "TaskOutput" | "TaskStop" | "KillShell" | "BashOutput")
            && let Some(id) = input["task_id"].as_str().or_else(|| input["shell_id"].as_str()).filter(|id| valid_id(id))
        {
            self.observers.insert(tool.into(), (id.into(), matches!(name, "TaskStop" | "KillShell")));
            self.observe_result(tool);
        }
    }

    /// Join a launch result to the original tool call, including when paging finds the call last.
    pub(super) fn mcp_started(&mut self, tool: &str, at: ItemId, details: &ResultDetails) {
        if let Some(call) = self.mcp_calls.get(tool)
            && let Some((name, job, id)) = mcp_start(&details.text)
            && self.mcp_starts.get(id).is_none_or(|old| old.at < at)
        {
            self.mcp_starts.insert(id.into(), McpStart { call: call.clone(), at, job: job.into(), name: name.into() });
        }
    }

    /// A `result` or `cancel` call's result: what it says of each job it named, read per job
    /// ([`job_word`]). A job the answer does not clearly end or keep running stays as it was.
    pub(super) fn waited(&mut self, tool: &str, details: &ResultDetails, ok: bool) {
        let Some((item, time, jobs, cancel)) = self.wait_calls.get(tool).cloned() else { return };
        let time = details.timestamp.as_deref().and_then(chat::clock_ms).or(time);
        let lone = jobs.len() == 1;
        for job in jobs {
            let word = match job_word(&details.text, &job) {
                // A cancel that went through ends it, whatever it says.
                _ if cancel && ok => JobWord::Ended(McpStatus::Stopped),
                _ if cancel => JobWord::Silent,
                JobWord::Silent if lone && ok => JobWord::Ended(McpStatus::Completed),
                // One job's answer marked as an error is its end (failed, timed out, lost, unknown).
                JobWord::Silent if lone => JobWord::Ended(McpStatus::Failed),
                word => word,
            };
            if word == JobWord::Silent && !self.jobs_seen.contains_key(&job) {
                continue;
            }
            let seen = self.jobs_seen.entry(job.clone()).or_insert(JobSeen {
                first: item,
                tool: item,
                alive_ms: time,
                end: None,
            });
            seen.first = seen.first.min(item);
            if item < seen.tool {
                // An older call read later (history pages backwards): it says nothing newer.
                continue;
            }
            match word {
                JobWord::Alive => {
                    seen.tool = item;
                    seen.alive_ms = time.max(seen.alive_ms);
                    seen.end = None;
                }
                JobWord::Ended(status) => {
                    seen.tool = item;
                    seen.end = Some(McpEnd { at: item, status, time, summary: None, result: None });
                }
                JobWord::Silent => {}
            }
        }
    }

    /// A shell call's result says Claude Code moved the command to the background.
    pub(super) fn moved(&mut self, tool: &str, start: Start) {
        self.starts.insert(tool.into(), start);
    }

    pub(super) fn result(&mut self, tool: &str, at: ItemId, details: &ResultDetails, structured: &Value, ok: bool) {
        // A shell call that neither asked for the background nor was moved there is over.
        if !self.starts.contains_key(tool) && self.launches.get(tool).is_some_and(|(_, _, _, asked)| !asked) {
            self.launches.remove(tool);
        }
        self.waited(tool, details, ok);
        if ok {
            self.mcp_started(tool, at, details);
            if let Some((id, timeout)) = monitor_start(&details.text, structured) {
                let expires = details
                    .timestamp
                    .as_deref()
                    .and_then(chat::clock_ms)
                    .zip(timeout)
                    .and_then(|(start, ms)| start.checked_add(ms));
                self.monitor_starts.insert(tool.into(), (id.into(), expires));
            }
        }
        if ok && structured["status"] == "async_launched" {
            let task = match structured["taskType"].as_str() {
                Some("local_workflow") => structured["taskId"].as_str().map(|id| (id, LaunchKind::Workflow)),
                None => structured["agentId"].as_str().map(|id| (id, LaunchKind::Agent)),
                Some(_) => None,
            };
            if let Some((id, kind)) = task.filter(|(id, _)| valid_id(id))
                && self.launched.get(id).is_none_or(|(old, _)| *old < at)
            {
                self.launched.insert(id.into(), (at, kind));
                if kind == LaunchKind::Agent {
                    self.agent_launch_ids.insert(tool.into(), id.into());
                }
                if kind == LaunchKind::Workflow {
                    let call = self.workflow_calls.get(tool).cloned();
                    match WorkflowLaunch::from_result(structured, call) {
                        Some(launch) => {
                            let time = details.timestamp.as_deref().and_then(chat::clock_ms);
                            self.workflow_launches.insert(id.into(), (launch, time));
                        }
                        None => {
                            self.workflow_launches.remove(id);
                        }
                    }
                }
                if let Some(name) = self.agent_call_names.get(tool).cloned() {
                    self.agent_names.insert(id.into(), name);
                }
            }
        }
        // A stop of any background task names it (`task_id`, `task_type`): it is over, as after
        // a notification.
        if ok
            && let Some((id, true)) = self.observers.get(tool)
            && stopped_id(&details.text, structured, id)
        {
            let id = id.clone();
            // A stop of an agent that waited ends it: nothing else would say so. Kept on its own,
            // judged against the notice only when both are known (`agent_end`).
            if valid_id(&id) && self.agent_stops.get(&id).is_none_or(|old| *old < at) {
                self.agent_stops.insert(id.clone(), at);
            }
            self.note_notification(at, &id, Some("stopped"), details.timestamp.as_deref());
            self.status(at, &id, ShellStatus::Killed, details.timestamp.as_deref());
        }
        let stopped = structured["task_id"].as_str().filter(|id| valid_id(id) && stopped_id("", structured, id));
        if ok
            && (self.observers.contains_key(tool)
                || stopped.is_some()
                || details.text.starts_with("Stopped task ")
                || details.text.starts_with("Successfully stopped task: ")
                || details.text.starts_with('{') && details.text.contains("\"task_type\"")
                || ["<retrieval_status>", "<task_id>"].iter().any(|p| details.text.trim_start().starts_with(p)))
        {
            // A history page may find the observing call after its result. Keep the
            // successful stop's id even when only the structured payload named it.
            self.observations
                .insert(tool.into(), Observation { at, details: details.clone(), stopped: stopped.map(str::to_owned) });
            self.observe_result(tool);
        }
    }

    /// How an Agent call that ran in the foreground ended, from its result. A background launch
    /// (`status: "async_launched"`, also when Ctrl+B moved a running call there) ends later, in a
    /// notification.
    pub(super) fn agent_result(
        &self,
        tool: &str,
        lines: &[String],
        structured: &Value,
        state: ToolState,
    ) -> Option<AgentEnd> {
        let background = *self.agent_calls.get(tool)?;
        if structured["status"] == "async_launched" || structured["isAsync"] == true {
            return None;
        }
        if background && structured.is_null() {
            return None;
        }
        Some(match state {
            ToolState::Running => return None,
            ToolState::Ok => AgentEnd::Finished,
            ToolState::Failed if lines.iter().any(|l| super::interrupted(l)) => AgentEnd::Interrupted,
            ToolState::Failed => AgentEnd::Failed,
        })
    }

    /// The agent's end from the session: the newest notification, or a TaskStop that came after
    /// its newest waiting notice (a stop is then the only end there is). A notification older
    /// than the newest notice was overtaken: the agent went on working after it. So was one with
    /// a SendMessage to the agent after it: the message revived it (owner, 2026-12-02, the
    /// "sprawl" agent finished and was sent rounds of fixes), until its next notification.
    ///
    /// `skip_late` drops a waiting notice [`Self::late_wait`] found late, once the caller has seen
    /// the agent's own file do nothing since its end.
    pub(super) fn agent_end(&self, id: &str, skip_late: bool) -> Option<(AgentEnd, EndSource)> {
        let wait = self.live_wait(id, skip_late);
        let note = self
            .agent_ends
            .get(id)
            .filter(|(at, _)| wait.is_none_or(|wait| wait < at))
            .filter(|(at, _)| !self.sent_since(id, at));
        let stop = self.agent_stops.get(id).filter(|_| wait.is_some_and(|wait| self.stop_ends(id, wait)));
        match (note, stop) {
            (Some((at, end)), Some(stop)) if at > stop => Some((*end, EndSource::Notification)),
            (_, Some(_)) => Some((AgentEnd::Stopped, EndSource::Stop)),
            (Some((_, end)), None) => Some((*end, EndSource::Notification)),
            (None, None) => None,
        }
    }

    /// The agent's newest notice says it waits on its own background work, and no later
    /// notification or stop ended it.
    pub(super) fn agent_waiting(&self, id: &str, skip_late: bool) -> bool {
        let Some(wait) = self.live_wait(id, skip_late) else { return false };
        let ended = |at: Option<&ItemId>| at.is_some_and(|at| at > wait);
        !ended(self.agent_ends.get(id).map(|(at, _)| at)) && !self.stop_ends(id, wait)
    }

    fn live_wait(&self, id: &str, skip_late: bool) -> Option<&ItemId> {
        let wait = self.agent_waits.get(id)?;
        (!(skip_late && self.late_wait(id).is_some())).then_some(wait)
    }

    /// The time of the agent's newest end notice when its newest waiting notice, though written
    /// after that end, says the agent had run no longer than the end does: the queued delivery of
    /// a wait from before the end, written late. Whether the agent did anything since that time
    /// is for its own file to say: a wait after a real resume is written after newer work there.
    pub(super) fn late_wait(&self, id: &str) -> Option<i64> {
        let wait = self.agent_waits.get(id)?;
        let (end, _) = self.agent_ends.get(id)?;
        let (end_run, end_ms) = self.agent_end_runs.get(id)?;
        let wait_run = self.agent_wait_runs.get(id)?;
        (end < wait && wait_run <= end_run).then_some(*end_ms)
    }

    /// The agent's stop ends the wait at `wait`: the stop is newer, or the notice came after it
    /// with no SendMessage between (a late delivery of a notice queued before the stop).
    fn stop_ends(&self, id: &str, wait: &ItemId) -> bool {
        let Some(stop) = self.agent_stops.get(id) else { return false };
        wait < stop || !self.resumed_between(id, stop, wait)
    }

    /// A SendMessage to the agent, by its id or by the name it was launched with, lies in `from..to`.
    fn resumed_between(&self, id: &str, from: &ItemId, to: &ItemId) -> bool {
        from < to && self.sent_in(id, *from..*to)
    }

    /// A SendMessage to the agent, by its id or by the name it was launched with, after `from`.
    fn sent_since(&self, id: &str, from: &ItemId) -> bool {
        self.sent_in(id, (std::ops::Bound::Excluded(*from), std::ops::Bound::Unbounded))
    }

    /// A SendMessage to the agent in `range`: by its id, or by the name it was launched with while
    /// that name was its own. A later agent launched with the same name takes the name over, so a
    /// message to it from then on is not this agent's (review of 8b75848: a failed agent would
    /// otherwise be revived by messages meant for its namesake, and run for ever).
    fn sent_in(&self, id: &str, range: impl std::ops::RangeBounds<ItemId> + Clone) -> bool {
        if self.agent_sends.get(id).is_some_and(|sends| sends.range(range.clone()).next().is_some()) {
            return true;
        }
        let Some(name) = self.agent_names.get(id) else { return false };
        let Some(sends) = self.agent_sends.get(name) else { return false };
        sends.range(range).any(|at| self.name_holder(name, at).is_none_or(|holder| holder == id))
    }

    /// The agent a message to `name` at `at` reaches: the newest launched with that name before
    /// it. `None` when no launch of that name is known (then each agent of the name counts).
    fn name_holder(&self, name: &str, at: &ItemId) -> Option<&str> {
        self.agent_names
            .iter()
            .filter(|(_, n)| n.as_str() == name)
            .filter_map(|(agent, _)| Some((self.launched.get(agent)?.0, agent.as_str())))
            .filter(|(launched, _)| launched < at)
            .max_by_key(|(launched, _)| *launched)
            .map(|(_, agent)| agent)
    }

    /// The agent's newest notification said it ended and a SendMessage to it came after: it was
    /// revived, and what its own files say from before the message (its sidecar's `finished`,
    /// which Claude Code does not clear) is no end.
    pub(super) fn agent_revived(&self, id: &str) -> bool {
        self.agent_ends.get(id).is_some_and(|(at, _)| self.sent_since(id, at)) && !self.agent_stopped(id)
    }

    /// A successful TaskStop of the agent that no SendMessage has undone since.
    pub(super) fn agent_stopped(&self, id: &str) -> bool {
        let Some(stop) = self.agent_stops.get(id) else { return false };
        !self.sent_in(id, *stop..)
    }

    fn note_wait(&mut self, at: ItemId, id: Option<&str>, run: Option<u64>) {
        if let Some(id) = id.filter(|id| valid_id(id))
            && self.agent_waits.get(id).is_none_or(|old| *old < at)
        {
            self.agent_waits.insert(id.into(), at);
            set_run(&mut self.agent_wait_runs, id, run);
        }
    }

    fn note_agent(&mut self, at: ItemId, id: &str, status: &str, run: Option<u64>, time: Option<&str>) {
        let Some(end) = agent_end_status(status) else { return };
        if valid_id(id) && self.agent_ends.get(id).is_none_or(|(old, _)| *old <= at) {
            self.agent_ends.insert(id.into(), (at, end));
            match run.zip(time.and_then(chat::clock_ms)) {
                Some(run) => self.agent_end_runs.insert(id.into(), run),
                None => self.agent_end_runs.remove(id),
            };
        }
    }

    fn observe_result(&mut self, tool: &str) {
        let Some((id, stop)) = self.observers.get(tool) else { return };
        let Some(Observation { at: item, details, stopped }) = self.observations.get(tool) else { return };
        let next = if *stop && (stopped.as_ref() == Some(id) || stopped_id(&details.text, &Value::Null, id)) {
            Some(ShellStatus::Killed)
        } else {
            status_xml(&details.text).filter(|(named, _)| named == id).map(|(_, status)| status)
        };
        if let Some(next) = next {
            let (item, id, time) = (*item, id.clone(), details.timestamp.clone());
            self.status(item, &id, next, time.as_deref());
        }
    }

    pub(super) fn status(&mut self, at: ItemId, id: &str, status: ShellStatus, time: Option<&str>) {
        if !valid_id(id) || status == ShellStatus::Running {
            return;
        }
        let time = time.and_then(chat::clock_ms);
        if let Some((old, previous, previous_time)) = self.status.get_mut(id) {
            if let (ShellStatus::Finished(code), ShellStatus::Finished(next)) = (&mut *previous, status) {
                if code.is_none() || at >= *old && next.is_some() {
                    *code = next;
                }
                if at < *old || previous_time.is_none() {
                    *previous_time = time.or(*previous_time);
                }
                *old = (*old).max(at);
                return;
            }
            if *old > at {
                return;
            }
        }
        self.status.insert(id.into(), (at, status, time));
    }

    pub(super) fn notification(&mut self, at: ItemId, value: &Value, task_payload: Option<&str>) -> bool {
        let time = value["timestamp"].as_str();
        let attachment = &value["attachment"];
        if let Some(raw) = task_payload {
            // Command output in an event can itself contain XML-looking text.
            let head = delivery_header(raw);
            if let Some(id) = expired_monitor(raw) {
                self.status(at, id, ShellStatus::Finished(None), time);
                return true;
            }
            if waiting_notice(field(head, "summary"), field(head, "note")) {
                self.note_wait(at, field(head, "task-id"), run_ms(raw));
                return true;
            }
            if field(head, "status").and_then(|s| status(s, None)).is_none() {
                return true;
            }
            if let Some((id, status)) = status_xml(head) {
                self.status(at, id, status, time);
            }
            if let Some((id, status)) = field(head, "task-id").zip(field(head, "status")) {
                self.note_agent(at, id, status, run_ms(raw), time);
            }
            let origin = if value["type"] == "attachment" { &attachment["origin"] } else { &value["origin"] };
            if let Some((id, end)) = mcp_notification(at, raw, origin, time) {
                if let Some(job) = end.summary.as_deref().and_then(summary_job) {
                    self.job_ends.insert(job.into(), end.clone());
                }
                self.mcp_end(id, end);
            } else if let Some(id) = field(head, "task-id").filter(|id| valid_id(id)) {
                self.note_notification(at, id, field(head, "status"), time);
            }
            return true;
        }
        if value["type"] == "system" && value["subtype"] == "task_notification" {
            let task = value["task_id"].as_str().or_else(|| value["taskId"].as_str());
            if waiting_notice(value["summary"].as_str(), value["note"].as_str()) {
                self.note_wait(at, task, value["usage"]["duration_ms"].as_u64());
                return true;
            }
            if value["status"].as_str().and_then(|s| status(s, None)).is_none() {
                return true;
            }
            if let Some((id, status)) = task.zip(
                value["status"]
                    .as_str()
                    .and_then(|s| status(s, value["exit_code"].as_i64().and_then(|c| i32::try_from(c).ok()))),
            ) {
                self.status(at, id, status, time);
            }
            if let Some((id, status)) = task.zip(value["status"].as_str()) {
                self.note_agent(at, id, status, value["usage"]["duration_ms"].as_u64(), time);
            }
            if let Some(id) = task.filter(|id| valid_id(id)) {
                self.note_notification(at, id, value["status"].as_str(), time);
            }
            return true;
        }
        false
    }

    fn note_notification(&mut self, at: ItemId, id: &str, status: Option<&str>, time: Option<&str>) {
        if self.notifications.get(id).is_none_or(|old| old.at < at) {
            let status = mcp_status(status);
            let time = time.and_then(chat::clock_ms);
            self.notifications.insert(id.into(), McpEnd { at, status, time, summary: None, result: None });
        }
    }

    fn mcp_end(&mut self, id: String, end: McpEnd) {
        // The latest record wins, but a stop does not hide the result an end brought.
        match self.mcp_ends.get(&id) {
            Some(old) if old.at > end.at => {}
            Some(old) if end.status == McpStatus::Stopped && old.result.is_some() => {}
            _ => {
                self.mcp_ends.insert(id, end);
            }
        }
    }

    /// The MCP tasks, running ones first, then newest first, with those the transcript holds no
    /// start of: the open ones `carried` from the session left before it, and worker jobs only a
    /// `result` call names (owner, 2026-12-04: a session opened from a handover showed none of
    /// the eight tasks the CLI counted). Those end by a notification, a call's answer, or
    /// [`UNSEEN_TASK_MS`] after their last sign of life.
    pub(super) fn mcp_tasks_with(&self, carried: &BTreeMap<String, watch::CarriedMcp>, now_ms: i64) -> Vec<McpTask> {
        let mut tasks = self.mcp_tasks();
        let known: std::collections::BTreeSet<&str> = self.mcp_starts.values().map(|s| s.job.as_str()).collect();
        let mut extra = Vec::new();
        for (index, (id, task)) in carried.iter().enumerate() {
            if self.mcp_starts.contains_key(id) || known.contains(task.job.as_str()) {
                continue;
            }
            let seen = self.jobs_seen.get(&task.job);
            let alive = seen.and_then(|s| s.alive_ms).max(task.alive_ms).max(task.start_ms);
            let end = self
                .mcp_ends
                .get(id)
                .or_else(|| self.notifications.get(id))
                .or_else(|| self.job_ends.get(&task.job))
                .or_else(|| seen.and_then(|s| s.end.as_ref()));
            let tool = ItemId { offset: u64::MAX, block: index };
            let mut row =
                unseen(tool, id.clone(), task.job.clone(), task.name.clone(), task.start_ms, alive, end, now_ms);
            row.worker_call.clone_from(&task.worker_call);
            row.worker_launch = task.worker_launch && crate::bridge::job_id(&format!("{}.json", task.job)).is_some();
            extra.push(row);
        }
        for (job, seen) in &self.jobs_seen {
            if known.contains(job.as_str()) || carried.values().any(|t| &t.job == job) {
                continue;
            }
            let end = self.job_ends.get(job).filter(|e| e.at > seen.tool).or(seen.end.as_ref());
            let mut row = unseen(
                seen.first,
                job.clone(),
                job.clone(),
                "workers/run".into(),
                seen.alive_ms,
                seen.alive_ms,
                end,
                now_ms,
            );
            // B5: a mere `result`/`cancel` lookup must never manufacture launch ownership.
            row.worker_launch = false;
            extra.push(row);
        }
        tasks.extend(extra);
        tasks.sort_by_key(|t| (t.status != McpStatus::Running, std::cmp::Reverse(t.tool)));
        tasks
    }

    /// The MCP tasks, running ones first, then newest first.
    pub(super) fn mcp_tasks(&self) -> Vec<McpTask> {
        let mut tasks: Vec<McpTask> = self
            .mcp_starts
            .iter()
            .map(|(id, start)| {
                let end = self
                    .mcp_ends
                    .get(id)
                    .filter(|end| end.at > start.at)
                    .or_else(|| self.notifications.get(id).filter(|end| end.at > start.at));
                McpTask {
                    tool: start.call.tool,
                    worker_call: start.call.worker_call.clone(),
                    worker_launch: start.call.worker_call.is_some()
                        && crate::bridge::job_id(&format!("{}.json", start.job)).is_some(),
                    id: id.clone(),
                    job: start.job.clone(),
                    name: start.name.clone(),
                    status: end.map_or(McpStatus::Running, |e| e.status),
                    start_ms: start.call.time,
                    end_ms: end.and_then(|e| e.time),
                    summary: end.and_then(|e| e.summary.clone()),
                    result: end.and_then(|e| e.result.clone()),
                    expires_ms: None,
                }
            })
            .collect();
        tasks.sort_unstable_by_key(|t| (t.status != McpStatus::Running, std::cmp::Reverse(t.tool)));
        tasks
    }

    /// The agents and workflows moved to the background, in transcript order.
    pub(super) fn launched(&self) -> Vec<Launched> {
        let mut launched: Vec<Launched> = self
            .launched
            .iter()
            .map(|(id, &(at, kind))| {
                let ended = self.notifications.get(id).filter(|end| end.at > at);
                let (workflow, start_ms) = match self.workflow_launches.get(id) {
                    Some((launch, time)) => (Some(launch.clone()), *time),
                    None => (None, None),
                };
                Launched {
                    at,
                    id: id.clone(),
                    kind,
                    open: ended.is_none(),
                    workflow,
                    start_ms,
                    end: ended.map(|end| (end.status, end.time)),
                }
            })
            .collect();
        launched.sort_unstable_by_key(|task| task.at);
        launched
    }

    pub(super) fn shells(&self, now_ms: i64) -> Vec<BackgroundShell> {
        let mut unique = BTreeMap::<&str, BackgroundShell>::new();
        let commands = self.launches.iter().filter_map(|(tool, (item, label, time, asked))| {
            let start = self.starts.get(tool).filter(|start| *asked || start.sure)?;
            Some((item, label, time, &start.id, start.output.as_str(), ShellKind::Command))
        });
        let monitors = self.monitor_calls.iter().filter_map(|(tool, (item, label, time))| {
            let (id, expires_ms) = self.monitor_starts.get(tool)?;
            Some((item, label, time, id, "", ShellKind::Monitor { expires_ms: *expires_ms }))
        });
        for (item, command, start_ms, id, output, kind) in commands.chain(monitors) {
            let (status, end_ms) = self
                .status
                .get(id)
                .filter(|(at, _, _)| at > item)
                .map(|(_, status, time)| (*status, *time))
                .unwrap_or_else(|| match kind {
                    ShellKind::Monitor { expires_ms: Some(end) } if end <= now_ms => {
                        (ShellStatus::Finished(None), Some(end))
                    }
                    _ => (ShellStatus::Running, None),
                });
            if unique.get(id.as_str()).is_none_or(|old| old.tool < *item) {
                unique.insert(
                    id,
                    BackgroundShell {
                        kind,
                        tool: *item,
                        id: id.clone(),
                        command: command.clone(),
                        output: output.into(),
                        status,
                        start_ms: *start_ms,
                        end_ms,
                    },
                );
            }
        }
        let mut shells = unique.into_values().collect::<Vec<_>>();
        shells.sort_unstable_by_key(|s| (s.status != ShellStatus::Running, std::cmp::Reverse(s.tool)));
        shells
    }
}

fn monitor_label(input: &Value) -> String {
    input["description"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or(input["command"].as_str())
        .unwrap_or("Monitor")
        .chars()
        .take(240)
        .collect()
}

/// "10m", "1h30m", "2h", "45s", "1h0m30s" in milliseconds: whole numbers each with `h`, `m` or `s`.
fn compound_ms(duration: &str) -> Option<i64> {
    let mut rest = duration.trim_end_matches([',', ')']);
    let mut total = 0i64;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit())?;
        let n = rest[..digits].parse::<i64>().ok()?;
        let unit = match rest[digits..].chars().next()? {
            's' => 1000,
            'm' => 60_000,
            'h' => 3_600_000,
            _ => return None,
        };
        total = total.checked_add(n.checked_mul(unit)?)?;
        rest = &rest[digits + 1..];
    }
    (total > 0).then_some(total)
}

/// A Monitor result, including transcript copies without structured metadata.
fn monitor_start<'a>(text: &'a str, structured: &'a Value) -> Option<(&'a str, Option<i64>)> {
    let notice = text.trim_start().strip_prefix("Monitor started (task ");
    let text_id = notice.and_then(|s| s.split_once([',', ')'])).map(|(id, _)| id);
    let id = structured["taskId"].as_str().filter(|_| structured["persistent"].is_boolean()).or(text_id)?;
    if !valid_id(id) || text_id.is_some_and(|other| other != id) {
        return None;
    }
    let timeout = structured["timeoutMs"]
        .as_i64()
        .or_else(|| compound_ms(notice?.split_once(", expires in ")?.1.split_whitespace().next()?));
    Some((id, timeout.filter(|&ms| ms > 0 && structured["persistent"] != true)))
}

fn delivery_header(payload: &str) -> &str {
    let head = header(payload);
    head.split_once("<event>").map_or(head, |(head, _)| head)
}

fn expired_monitor(payload: &str) -> Option<&str> {
    let (head, event) = header(payload).split_once("<event>")?;
    (field(head, "summary")?.starts_with("Monitor event:") && event.trim_start().starts_with("[Monitor expired after "))
        .then(|| field(head, "task-id"))
        .flatten()
}

fn valid_id(id: &str) -> bool {
    (1..=96).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The structured ID alone proves a move; the path is optional display information.
/// A text-only ordinary launch must be paired with a call requesting the background.
pub(super) fn start(content: &Value, structured: &Value) -> Option<Start> {
    if let Some(id) = structured["backgroundTaskId"].as_str() {
        if !valid_id(id) {
            return None;
        }
        let marks = [format!("(ID: {id})"), format!("with ID: {id}. ")];
        let path = structured["outputFile"].as_str().or(structured["outputPath"].as_str()).or_else(|| {
            chat::result_text(content).find_map(|text| {
                let at = marks.iter().filter_map(|mark| text.rfind(mark)).max()?;
                Some(text[at..].split_once("Output is being written to: ")?.1)
            })
        });
        return Some(path.and_then(|p| started(id, p, true)).unwrap_or_else(|| Start {
            id: id.into(),
            output: String::new(),
            sure: true,
        }));
    }
    chat::result_text(content).find_map(|text| {
        let text = text.trim_start();
        if let Some(rest) = text.strip_prefix("Command running in background with ID: ") {
            let (id, path) = rest.split_once(". Output is being written to: ")?;
            started(id, path, false)
        } else if structured.is_null() {
            let (id, rest) = text.strip_prefix("Command was moved to the background (ID: ")?.split_once(')')?;
            started(id, rest.split_once("Output is being written to: ")?.1, true)
        } else {
            None
        }
    })
}

/// The task and the file its output goes to, from what follows "Output is being written to: ".
fn started(id: &str, output: &str, sure: bool) -> Option<Start> {
    let output = output.lines().next()?;
    let output = output.split_once(". You will be notified when it completes").map_or(output, |(p, _)| p);
    let output = output.trim().strip_prefix('`').and_then(|p| p.strip_suffix('`')).unwrap_or(output.trim());
    let output = output.strip_suffix('.').unwrap_or(output);
    (valid_id(id) && (1..=4096).contains(&output.len()) && !output.chars().any(char::is_control)).then(|| Start {
        id: id.into(),
        output: output.into(),
        sure,
    })
}

/// How an agent's notification says it ended, by its `<status>`.
pub(super) fn agent_end_status(status: &str) -> Option<AgentEnd> {
    Some(match status {
        "completed" | "finished" => AgentEnd::Finished,
        "failed" | "error" => AgentEnd::Failed,
        "stopped" | "killed" | "cancelled" | "canceled" => AgentEnd::Stopped,
        _ => return None,
    })
}

fn set_run(runs: &mut BTreeMap<String, u64>, id: &str, run: Option<u64>) {
    match run {
        Some(run) => runs.insert(id.into(), run),
        None => runs.remove(id),
    };
}

/// The run time a notification's `<usage>` gives (after its `<result>`, which can itself hold
/// XML-looking text, so the last `<usage>` counts).
fn run_ms(payload: &str) -> Option<u64> {
    let (_, usage) = payload.rsplit_once("<usage>")?;
    field(usage, "duration_ms")?.parse().ok()
}

fn header(xml: &str) -> &str {
    let before_result = xml.split_once("<result>").map_or(xml, |(head, _)| head);
    before_result.split_once("<output>").map_or(before_result, |(head, _)| head)
}

fn agent_waiting(summary: Option<&str>) -> bool {
    summary.is_some_and(|line| {
        let line = line.trim().trim_end_matches('.');
        line.starts_with("Agent \"") && line.ends_with("\" is waiting on its own background work")
    })
}

/// A notice that an agent stopped with background work of its own still running: by its summary
/// or, should a later Claude Code reword that, by its note (2.1.332 writes both).
pub(super) fn waiting_notice(summary: Option<&str>, note: Option<&str>) -> bool {
    agent_waiting(summary)
        || note.is_some_and(|note| note.trim().starts_with("This agent stopped with background work of its own"))
}

/// `MCP tool "server/tool" started server-side task JOB. It was moved to the background as task
/// ID ...`: the name, the server's job and Claude Code's task id.
fn mcp_start(text: &str) -> Option<(&str, &str, &str)> {
    let rest = text.trim_start().strip_prefix("MCP tool \"")?;
    let (name, rest) = rest.split_once("\" started server-side task ")?;
    let (job, rest) = rest.split_once(". It was moved to the background as task ")?;
    let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len());
    let id = &rest[..end];
    let plain = |s: &str| (1..=200).contains(&s.len()) && !s.chars().any(|c| c.is_control() || c == '"');
    (plain(name) && plain(job) && !job.contains(' ') && valid_id(id)).then_some((name, job, id))
}

/// Whether a tool-result block contains Claude Code's server-side task launch record.
pub fn is_mcp_start_result(block: &Value) -> bool {
    block["type"] == "tool_result"
        && block["is_error"] != true
        && chat::result_text(&block["content"]).any(|text| mcp_start(text).is_some())
}

/// A `<task-notification>` of an MCP task: by its origin (`taskKind: mcp-task`) or its summary
/// ("MCP task JOB (server/tool) completed.").
fn mcp_notification(at: ItemId, raw: &str, origin: &Value, time: Option<&str>) -> Option<(String, McpEnd)> {
    let header = header(raw);
    let id = field(header, "task-id").filter(|id| valid_id(id))?;
    let summary = field(header, "summary");
    if origin["taskKind"] != "mcp-task" && !summary.is_some_and(|s| s.starts_with("MCP task ")) {
        return None;
    }
    let status = mcp_status(field(header, "status"));
    // The result is the notification's last part and may itself hold any text.
    let result = result(raw).map(|rest| rest[..rest.floor_char_boundary(MCP_RESULT_MAX)].to_owned());
    let summary = summary.map(|s| s.chars().take(400).collect());
    Some((id.into(), McpEnd { at, status, time: time.and_then(chat::clock_ms), summary, result }))
}

/// A task the transcript holds no start of, as a row: ended by `end`, else running until
/// [`UNSEEN_TASK_MS`] after `alive_ms`, then reported.
#[allow(clippy::too_many_arguments)]
fn unseen(
    tool: ItemId,
    id: String,
    job: String,
    name: String,
    start_ms: Option<i64>,
    alive_ms: Option<i64>,
    end: Option<&McpEnd>,
    now_ms: i64,
) -> McpTask {
    let expires_ms = alive_ms.map(|at| at.saturating_add(UNSEEN_TASK_MS));
    let (status, end_ms, expires_ms) = match (end, expires_ms) {
        (Some(end), _) => (end.status, end.time, None),
        (None, Some(expires)) if expires <= now_ms => (McpStatus::Reported, Some(expires), None),
        // No time at all: it cannot expire, so it is not shown as running.
        (None, None) => (McpStatus::Reported, None, None),
        (None, expires) => (McpStatus::Running, None, expires),
    };
    McpTask {
        tool,
        id,
        job,
        name,
        worker_call: None,
        worker_launch: false,
        status,
        start_ms,
        end_ms,
        summary: end.and_then(|e| e.summary.clone()),
        result: end.and_then(|e| e.result.clone()),
        expires_ms,
    }
}

/// A block of the workers' `result` answer that speaks of jobs: a line that starts with a job id
/// ("JOB still running …", "## JOB · done", "JOB: unknown", "JOB, JOB still running.") or the
/// server's "unknown job …".
fn worker_status(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        let line = line.strip_prefix("## ").unwrap_or(line);
        line.starts_with("job_") || line.starts_with("unknown job")
    })
}

/// What an answer of the workers' `result` says of one job (the bridge's own wording).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JobWord {
    /// "JOB still running …", "JOB still queued …", "A, JOB still running."
    Alive,
    /// "## JOB · state", "JOB: state, reply already returned …", "JOB: unknown", "unknown job JOB".
    Ended(McpStatus),
    /// Nothing about it.
    Silent,
}

pub(super) fn job_word(text: &str, job: &str) -> JobWord {
    let state = |word: &str| match word.trim_end_matches([',', '.']) {
        "done" => McpStatus::Completed,
        word => mcp_status(Some(word)),
    };
    for line in text.lines() {
        let line = line.trim_start();
        if let Some(rest) =
            line.strip_prefix("## ").and_then(|l| l.strip_prefix(job)).and_then(|r| r.strip_prefix(" · "))
        {
            return JobWord::Ended(state(rest.split_whitespace().next().unwrap_or("")));
        }
        if let Some(rest) = line.strip_prefix(job) {
            if rest.starts_with(" still running") || rest.starts_with(" still queued") {
                return JobWord::Alive;
            }
            if let Some(rest) = rest.strip_prefix(": ") {
                return JobWord::Ended(state(rest.split_whitespace().next().unwrap_or("")));
            }
        }
        // The task-mode second look: "A, B still running. Its reply is delivered …".
        if let Some((ids, _)) = line.split_once(" still running.")
            && ids.split(", ").any(|id| id == job)
            && ids.split(", ").all(valid_id)
        {
            return JobWord::Alive;
        }
        if let Some(ids) = line.strip_prefix("unknown jobs ").or_else(|| line.strip_prefix("unknown job "))
            && ids.split(" (").next().unwrap_or("").split(", ").any(|id| id == job)
        {
            return JobWord::Ended(McpStatus::Reported);
        }
    }
    JobWord::Silent
}

/// The job a notification's summary names: "MCP task JOB (server/tool) completed."
fn summary_job(summary: &str) -> Option<&str> {
    let job = summary.strip_prefix("MCP task ")?.split_whitespace().next()?;
    valid_id(job).then_some(job)
}

fn mcp_status(status: Option<&str>) -> McpStatus {
    match status {
        Some("completed" | "finished") => McpStatus::Completed,
        Some("failed" | "error") => McpStatus::Failed,
        Some("stopped" | "killed" | "cancelled" | "canceled") => McpStatus::Stopped,
        _ => McpStatus::Reported,
    }
}

fn status_xml(text: &str) -> Option<(&str, ShellStatus)> {
    let text = header(text.trim());
    if !["<task-notification>", "<retrieval_status>", "<task_id>"].iter().any(|p| text.starts_with(p)) {
        return None;
    }
    let id = field(text, "task-id").or_else(|| field(text, "task_id"))?;
    let code =
        field(text, "exit-code").or_else(|| field(text, "exit_code")).and_then(|s| s.parse().ok()).or_else(|| {
            let summary = field(text, "summary")?;
            let (_, end) = summary.rsplit_once("(exit code ")?;
            end.strip_suffix(')')?.parse().ok()
        });
    Some((id, status(field(text, "status")?, code)?))
}

fn status(raw: &str, code: Option<i32>) -> Option<ShellStatus> {
    match raw {
        "completed" | "failed" | "finished" | "error" => Some(ShellStatus::Finished(code)),
        "stopped" | "killed" | "cancelled" | "canceled" => Some(ShellStatus::Killed),
        _ => None,
    }
}

fn stopped_task(text: &str, id: &str) -> bool {
    ["Stopped task ", "Successfully stopped task: ", "Task "].into_iter().any(|prefix| {
        let Some(rest) = text.trim_start().strip_prefix(prefix).and_then(|s| s.strip_prefix(id)) else { return false };
        if prefix == "Task " { rest == " is stopped." } else { rest.is_empty() || rest.starts_with([' ', '.', ':']) }
    })
}

/// Called only for a successful TaskStop / KillShell result, bound to its requested task.
fn stopped_id(text: &str, structured: &Value, id: &str) -> bool {
    let matches = |value: &Value| value["task_id"] == id && value["task_type"].as_str().is_some_and(|s| !s.is_empty());
    matches(structured)
        || stopped_task(text, id)
        || (text.trim_start().starts_with('{')
            && serde_json::from_str::<Value>(text).is_ok_and(|value| {
                matches(&value) || value["message"].as_str().is_some_and(|message| stopped_task(message, id))
            }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{ItemKind, Reader};
    use crate::util::testing::{TempDir, put};
    use serde_json::json;
    use std::io::Write;

    #[test]
    fn retains_plain_http_tool_results_for_the_outputs_projection() {
        let text = "Report at HTTP://example.test/report";
        assert_eq!(bounded_text(&json!([{"type":"text","text":text}])), text);
    }

    #[test]
    fn pairs_exact_background_bash_results_and_tracks_later_lifecycle_records() {
        let dir = TempDir::new("background-shells");
        let path = dir.0.join("session.jsonl");
        let tool = |id: &str, name, run| {
            json!({
                "type":"assistant","timestamp":"2026-11-26T03:45:01Z",
                "message":{"content":[{"id":id,"type":"tool_use","name":name,
                    "input":{"command":"test fixture --watch","run_in_background":run}
                }]}
            })
        };
        let result = |id: &str, task| {
            json!({
                "type":"user","timestamp":"2026-11-26T03:45:02Z",
                "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":
                    format!("Command running in background with ID: {task}. Output is being written to: C:\\tmp\\{task}.output")
                }]}
            })
        };
        let entries = [
            tool("good", "Bash", true),
            result("good", "b1"),
            tool("unflagged", "Bash", false),
            result("unflagged", "b2"),
            tool("other", "Write", true),
            result("other", "b3"),
            tool("started", "Bash", true),
        ];
        put(&path, &format!("{}\n", entries.map(|v| v.to_string()).join("\n")));
        let mut reader = Reader::open(&path, 1024 * 1024).unwrap();
        let [shell] = reader.background_shells().try_into().unwrap();
        assert_eq!(shell.status, ShellStatus::Running);
        assert_eq!(shell.id, "b1");
        assert_eq!(shell.output, r"C:\tmp\b1.output");
        assert!(matches!(reader.item(shell.tool).unwrap().kind, ItemKind::Tool { .. }));
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        let append = |file: &mut std::fs::File, id, status, code| {
            writeln!(file, "{}", json!({"type":"user","isMeta":true,"timestamp":"2026-11-26T03:45:46Z",
                "message":{"content":format!("<task-notification><task-id>{id}</task-id><status>{status}</status><summary>Command ended (exit code {code})</summary></task-notification>")}
            })).unwrap();
        };
        append(&mut file, "b2", "killed", 130);
        append(&mut file, "b1", "failed", 7);
        assert!(reader.poll().unwrap().background_changed);
        let [done] = reader.background_shells().try_into().unwrap();
        assert_eq!(done.status, ShellStatus::Finished(Some(7)));
        assert_eq!(done.end_ms.unwrap() - done.start_ms.unwrap(), 45_000);
        assert!(reader.items().all(|(_, item)| !matches!(item.kind, ItemKind::Prompt { .. })));
        append(&mut file, "b1", "killed", 130);
        reader.poll().unwrap();
        assert_eq!(reader.background_shells()[0].status, ShellStatus::Killed);
    }

    #[test]
    fn mcp_tasks_start_from_the_calls_result_and_end_by_notification_or_stop() {
        let dir = TempDir::new("background-mcp");
        let path = dir.0.join("session.jsonl");
        let call = |id: &str, at: &str| {
            json!({
                "type":"assistant","timestamp":at,
                "message":{"content":[{"id":id,"type":"tool_use","name":"mcp__fixture__long_job","input":{"prompt":"x"}}]}
            })
        };
        let started = |id: &str, job: &str, task: &str, at: &str| {
            json!({
                "type":"user","timestamp":at,
                "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":[{"type":"text","text":
                    format!("MCP tool \"fixture/long_job\" started server-side task {job}. It was moved to the background as task {task} and keeps running on the server; you'll receive a notification with the result when it completes, and you can keep working in the meantime. To stop it, use TaskStop with task_id \"{task}\".")
                }]}]}
            })
        };
        let entries = [
            call("one", "2026-11-26T10:00:00Z"),
            started("one", "job_1", "kfixture1", "2026-11-26T10:02:00Z"),
            call("two", "2026-11-26T10:05:00Z"),
            started("two", "job_2", "kfixture2", "2026-11-26T10:07:00Z"),
            call("three", "2026-11-26T10:08:00Z"),
            started("three", "job 3", "kfixture3", "2026-11-26T10:09:00Z"),
        ];
        put(&path, &format!("{}\n", entries.map(|v| v.to_string()).join("\n")));
        let mut reader = Reader::open(&path, 1024 * 1024).unwrap();
        let tasks = reader.mcp_tasks();
        assert_eq!(tasks.len(), 2, "a job id with a space is not the CLI's line");
        assert!(tasks.iter().all(|t| t.status == McpStatus::Running && t.name == "fixture/long_job"));
        assert_eq!(tasks[0].id, "kfixture2", "newest first");
        assert_eq!((tasks[1].job.as_str(), tasks[1].start_ms.is_some()), ("job_1", true));
        assert!(matches!(reader.item(tasks[1].tool).unwrap().kind, ItemKind::Tool { .. }));

        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        let notice = json!({
            "type":"user","timestamp":"2026-11-26T10:12:00Z",
            "origin":{"kind":"task-notification","producer":"session-task","taskKind":"mcp-task"},
            "message":{"role":"user","content":"<task-notification>\n<task-id>kfixture1</task-id>\n<status>completed</status>\n<summary>MCP task job_1 (fixture/long_job) completed.</summary>\n<result>\nAll **done**; see </result> above.\n</result>\n</task-notification>"}
        });
        let stop = json!({
            "type":"assistant","timestamp":"2026-11-26T10:13:00Z",
            "message":{"content":[{"id":"stop","type":"tool_use","name":"TaskStop","input":{"task_id":"kfixture2"}}]}
        });
        let stopped = json!({
            "type":"user","timestamp":"2026-11-26T10:13:01Z",
            "message":{"content":[{"type":"tool_result","tool_use_id":"stop","content":"{\"message\":\"Task kfixture2 is stopped.\"}"}]},
            "toolUseResult":{"message":"Task kfixture2 is stopped.","task_id":"kfixture2","task_type":"mcp_task","command":"fixture/long_job"}
        });
        for record in [notice, stop, stopped] {
            writeln!(file, "{record}").unwrap();
        }
        let changes = reader.poll().unwrap();
        assert!(changes.background_changed);
        assert!(reader.items().all(|(_, item)| !matches!(item.kind, ItemKind::Prompt { .. })), "a notice is no prompt");
        let tasks = reader.mcp_tasks();
        let done = tasks.iter().find(|t| t.id == "kfixture1").unwrap();
        assert_eq!(done.status, McpStatus::Completed);
        assert_eq!(done.end_ms.unwrap() - done.start_ms.unwrap(), 12 * 60_000, "from the call to the notice");
        assert_eq!(done.result.as_deref(), Some("All **done**; see </result> above."));
        assert_eq!(done.summary.as_deref(), Some("MCP task job_1 (fixture/long_job) completed."));
        let halted = tasks.iter().find(|t| t.id == "kfixture2").unwrap();
        assert_eq!((halted.status, halted.result.as_deref()), (McpStatus::Stopped, None));
        assert!(reader.background_shells().is_empty(), "MCP tasks are not shells");

        writeln!(file, "{}", json!({
            "type":"user","timestamp":"2026-11-26T10:20:00Z",
            "message":{"content":"<task-notification><task-id>kfixture2</task-id><status>failed</status><summary>MCP task job_2 (fixture/long_job) failed.</summary><result>boom</result></task-notification>"}
        })).unwrap();
        reader.poll().unwrap();
        let failed = reader.mcp_tasks().into_iter().find(|t| t.id == "kfixture2").unwrap();
        assert_eq!((failed.status, failed.result.as_deref()), (McpStatus::Failed, Some("boom")));
    }

    fn workers_result(id: &str, jobs: &[&str], at: &str) -> serde_json::Value {
        json!({"type":"assistant","timestamp":at,
            "message":{"content":[{"id":id,"type":"tool_use","name":"mcp__workers__result","input":{"jobs":jobs,"wait_seconds":0}}]}})
    }

    fn answer(id: &str, text: &str, at: &str) -> serde_json::Value {
        json!({"type":"user","timestamp":at,
            "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":[{"type":"text","text":text}]}]}})
    }

    fn clock(at: &str) -> i64 {
        chat::clock_ms(at).unwrap()
    }

    /// Owner, 2026-12-04: a session a handover opened in place showed Tasks 0 while the CLI
    /// counted eight background tasks. The jobs were started in the session left; the new one
    /// held only `result` calls and, later, their notifications.
    #[test]
    fn a_handed_over_session_shows_the_jobs_the_left_one_started_until_they_report() {
        let dir = TempDir::new("background-carry-mcp");
        let (old, new) = (dir.0.join("old.jsonl"), dir.0.join("new.jsonl"));
        let lines = |records: &[serde_json::Value]| {
            records
                .iter()
                .map(|r| {
                    format!(
                        "{r}
"
                    )
                })
                .collect::<String>()
        };
        put(
            &old,
            &lines(&[
                json!({"type":"assistant","timestamp":"2026-12-04T10:00:00Z",
                    "message":{"content":[{"id":"run","type":"tool_use","name":"mcp__workers__run","input":{"worker":"w","effort":"high","label":"review","prompt":"p"}}]}}),
                answer(
                    "run",
                    "MCP tool \"workers/run\" started server-side task job_ab_1-review. It was moved to the background as task kcarried1 and keeps running on the server; you'll receive a notification with the result when it completes.",
                    "2026-12-04T10:00:01Z",
                ),
            ]),
        );
        let mut watch = BackgroundWatch::new(&old, 0).unwrap();
        while watch.poll(|| false).unwrap() == BackgroundProgress::Scanning {}
        let carry = watch.carry_at(clock("2026-12-04T10:01:00Z"));
        assert_eq!(carry.open(), Some(BackgroundWork::Mcp));
        // The watch's own hold ends by the same rule as the panel's row.
        let late = clock("2026-12-04T10:00:01Z") + UNSEEN_TASK_MS;
        assert_eq!(watch.carry_at(late).open(), None, "no phantom holds the goal for ever");
        // The original goes to the Recycle Bin after a handover: what was read of it stays.
        std::fs::remove_file(&old).unwrap();

        put(
            &new,
            &lines(&[
                workers_result("w1", &["job_ab_1-review"], "2026-12-04T10:30:00Z"),
                answer("w1", "job_ab_1-review still running 1800s, last output 3s ago", "2026-12-04T10:30:01Z"),
            ]),
        );
        let mut reader = Reader::open(&new, 1024 * 1024).unwrap();
        let now = clock("2026-12-04T10:31:00Z");
        let tasks = reader.mcp_tasks_with(carry.monitors(), now);
        assert_eq!(tasks.len(), 1, "the carried task, not a second one for its `result` call: {tasks:?}");
        let task = &tasks[0];
        assert_eq!(
            (task.id.as_str(), task.job.as_str(), task.status),
            ("kcarried1", "job_ab_1-review", McpStatus::Running)
        );
        assert_eq!(task.name, "workers/run");
        assert_eq!(task.expires_ms, Some(clock("2026-12-04T10:30:01Z") + UNSEEN_TASK_MS), "from its last sign of life");
        let call = task.worker_call.as_deref().expect("the `run` call's worker, label and effort come with it");
        assert_eq!(
            (call.worker.as_deref(), call.effort.as_deref(), call.label.as_deref()),
            (Some("w"), Some("high"), Some("review"))
        );
        // Without the carry the `result` call alone still shows the job, under its job id.
        let alone = reader.mcp_tasks_with(&MonitorCarry::default(), now);
        assert_eq!(alone.len(), 1);
        assert_eq!((alone[0].id.as_str(), alone[0].status), ("job_ab_1-review", McpStatus::Running));
        assert_eq!(alone[0].worker_call, None, "the window fills it from the calls it kept (`bridge::calls`)");

        let mut file = std::fs::OpenOptions::new().append(true).open(&new).unwrap();
        writeln!(
            file,
            "{}",
            json!({"type":"user","timestamp":"2026-12-04T10:40:00Z",
            "origin":{"kind":"task-notification","taskKind":"mcp-task"},
            "message":{"role":"user","content":"<task-notification>
<task-id>kcarried1</task-id>
<status>completed</status>
<summary>MCP task job_ab_1-review (workers/run) completed.</summary>
<result>ok</result>
</task-notification>"}})
        )
        .unwrap();
        reader.poll().unwrap();
        let task = reader.mcp_tasks_with(carry.monitors(), now).remove(0);
        assert_eq!((task.status, task.result.as_deref(), task.expires_ms), (McpStatus::Completed, Some("ok"), None));
    }

    #[test]
    fn a_job_only_a_result_call_names_runs_while_it_says_so_and_ends_by_its_answer_or_the_end_rule() {
        let dir = TempDir::new("background-unseen-job");
        let path = dir.0.join("session.jsonl");
        let lines = |records: &[serde_json::Value]| {
            records
                .iter()
                .map(|r| {
                    format!(
                        "{r}
"
                    )
                })
                .collect::<String>()
        };
        put(
            &path,
            &lines(&[
                workers_result("w1", &["job_x_1-a", "job_x_2-b"], "2026-12-04T10:00:00Z"),
                answer(
                    "w1",
                    "job_x_1-a still running 69s, last output 20s ago
job_x_2-b still running 69s, last output 3s ago
2 still running. Call `result` again to keep waiting.",
                    "2026-12-04T10:00:02Z",
                ),
            ]),
        );
        let mut reader = Reader::open(&path, 1024 * 1024).unwrap();
        let alive = clock("2026-12-04T10:00:02Z");
        let none = MonitorCarry::default();
        let tasks = reader.mcp_tasks_with(&none, alive + 1000);
        assert_eq!(tasks.len(), 2);
        assert!(tasks.iter().all(|t| t.status == McpStatus::Running && t.expires_ms == Some(alive + UNSEEN_TASK_MS)));
        // Nothing more heard of them: the end rule closes them.
        let late = reader.mcp_tasks_with(&none, alive + UNSEEN_TASK_MS);
        assert!(late.iter().all(|t| t.status == McpStatus::Reported && t.expires_ms.is_none()), "{late:?}");

        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        for record in [
            workers_result("w2", &["job_x_1-a", "job_x_2-b"], "2026-12-04T11:00:00Z"),
            answer(
                "w2",
                "## job_x_2-b · failed
boom
job_x_1-a still running 3600s, last output 1s ago",
                "2026-12-04T11:00:01Z",
            ),
        ] {
            writeln!(file, "{record}").unwrap();
        }
        reader.poll().unwrap();
        let tasks = reader.mcp_tasks_with(&none, alive + UNSEEN_TASK_MS);
        let a = tasks.iter().find(|t| t.job == "job_x_1-a").unwrap();
        let b = tasks.iter().find(|t| t.job == "job_x_2-b").unwrap();
        assert_eq!((a.status, b.status), (McpStatus::Running, McpStatus::Failed), "a later sign of life keeps it");
        for record in [
            workers_result("w3", &["job_x_1-a"], "2026-12-04T11:30:00Z"),
            answer("w3", "[{\"finding\":1}]", "2026-12-04T11:30:01Z"),
        ] {
            writeln!(file, "{record}").unwrap();
        }
        reader.poll().unwrap();
        let a = reader.mcp_tasks_with(&none, alive).into_iter().find(|t| t.job == "job_x_1-a").unwrap();
        assert_eq!(a.status, McpStatus::Completed, "a lone job's reply without a header is its end");
    }

    /// Each answer shape of the workers bridge (`server.mjs`, `result`), read per job.
    #[test]
    fn the_workers_answers_are_read_per_job() {
        use JobWord::*;
        let still = "job_a_1-x still running 69s, last output 20s ago, last tool shell (limit 5400s, idle 1200s, 2700s with a tool in flight). Call `result` again to keep waiting (one call, no status message in between).";
        let queued = "job_a_1-x still queued (waiting for a slot), last output 2s ago (limit 5400s, idle 1200s, 1200s with a tool in flight)";
        let repeat = "job_a_1-x: done, reply already returned (result { job: \"job_a_1-x\" } returns it again)
job_a_2-y still running 120s (limit 5400s, idle 1200s, 1200s with a tool in flight)
job_a_3-z still queued, last output 1s ago (limit 5400s, idle 1200s, 1200s with a tool in flight)
2 still running. Call `result` again to keep waiting (one call, no status message in between).";
        let parts = "## job_a_1-x · failed
boom

job_a_2-y: unknown
job_a_3-z still running 5s (limit 1s, idle 1s, 1s with a tool in flight)
1 still running. Call `result` again.";
        let task_look = "job_a_1-x, job_a_2-y still running. Its reply is delivered to you when it ends. Do not look again: carry on with other work, or end the turn if nothing else is left.";
        let unknown = "unknown jobs job_a_1-x, job_a_2-y (no state in C:/state; any edits made are still on disk)";
        for (text, job, word) in [
            (still, "job_a_1-x", Alive),
            (queued, "job_a_1-x", Alive),
            (repeat, "job_a_1-x", Ended(McpStatus::Completed)),
            (repeat, "job_a_2-y", Alive),
            (repeat, "job_a_3-z", Alive),
            (parts, "job_a_1-x", Ended(McpStatus::Failed)),
            (parts, "job_a_2-y", Ended(McpStatus::Reported)),
            (parts, "job_a_3-z", Alive),
            (task_look, "job_a_1-x", Alive),
            (task_look, "job_a_2-y", Alive),
            (task_look, "job_a_3-z", Silent),
            (unknown, "job_a_2-y", Ended(McpStatus::Reported)),
            ("All done.", "job_a_1-x", Silent),
            ("job_a_1-xy still running 5s", "job_a_1-x", Silent),
        ] {
            assert_eq!(job_word(text, job), word, "{job} in {text}");
            assert!(text == "All done." || worker_status(text), "kept for reading: {text}");
        }
    }

    #[test]
    fn a_repeated_look_an_error_answer_and_a_queued_job_keep_each_job_as_it_is() {
        let dir = TempDir::new("background-worker-answers");
        let path = dir.0.join("session.jsonl");
        let lines = |records: &[serde_json::Value]| {
            records
                .iter()
                .map(|r| {
                    format!(
                        "{r}
"
                    )
                })
                .collect::<String>()
        };
        let error = |id: &str, text: &str, at: &str| json!({"type":"user","timestamp":at,"message":{"content":[{"type":"tool_result","tool_use_id":id,"is_error":true,"content":[{"type":"text","text":text}]}]}});
        put(
            &path,
            &lines(&[
                workers_result("w1", &["job_r_1-a", "job_r_2-b", "job_r_3-c"], "2026-12-04T10:00:00Z"),
                answer(
                    "w1",
                    "job_r_1-a: done, reply already returned (result { job: \"job_r_1-a\" } returns it again)
job_r_2-b still running 60s (limit 5400s, idle 1200s, 1200s with a tool in flight)
job_r_3-c still queued (limit 5400s, idle 1200s, 1200s with a tool in flight)
2 still running. Call `result` again.",
                    "2026-12-04T10:00:01Z",
                ),
                workers_result("w2", &["job_r_4-d"], "2026-12-04T10:01:00Z"),
                error(
                    "w2",
                    "status: failed
boom",
                    "2026-12-04T10:01:01Z",
                ),
                workers_result("w3", &["job_r_2-b", "job_r_3-c"], "2026-12-04T10:10:00Z"),
                answer(
                    "w3",
                    "job_r_2-b, job_r_3-c still running. Its reply is delivered to you when it ends.",
                    "2026-12-04T10:10:01Z",
                ),
            ]),
        );
        let reader = Reader::open(&path, 1024 * 1024).unwrap();
        let now = clock("2026-12-04T10:20:00Z");
        let tasks = reader.mcp_tasks_with(&MonitorCarry::default(), now);
        let of = |job: &str| tasks.iter().find(|t| t.job == job).unwrap();
        assert_eq!(of("job_r_1-a").status, McpStatus::Completed);
        assert_eq!(of("job_r_2-b").status, McpStatus::Running);
        assert_eq!(of("job_r_3-c").status, McpStatus::Running, "queued is alive");
        assert_eq!(
            (of("job_r_4-d").status, of("job_r_4-d").expires_ms),
            (McpStatus::Failed, None),
            "an error answer ends it"
        );
        // The row keeps the first call's place: its identity does not move with each look.
        let first = of("job_r_2-b").tool;
        assert!(first < of("job_r_4-d").tool, "{first:?}");
        assert_eq!(of("job_r_2-b").expires_ms, Some(clock("2026-12-04T10:10:01Z") + UNSEEN_TASK_MS));
    }

    #[test]
    fn an_unknown_status_keeps_the_task_open_and_a_terminal_report_closes_only_its_task() {
        let dir = TempDir::new("background-mcp-notifications");
        let path = dir.0.join("session.jsonl");
        let start = |tool: &str, id| {
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":tool,"content":[
                {"type":"text","text":format!("MCP tool \"workers/run\" started server-side task job_demo. It was moved to the background as task {id} and keeps running on the server.")}
            ]}]}})
        };
        let notice = |id, status| {
            json!({"type":"user","turnOrigin":"task_notification","origin":{"kind":"task-notification"},
                "message":{"content":format!("<task-notification><task-id>{id}</task-id><status>{status}</status></task-notification>")}})
        };
        let rows = |values: Vec<Value>| values.into_iter().map(|row| row.to_string() + "\n").collect::<String>();
        let call = |id: &str, name: &str| {
            json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":id,"name":name,"input":{}}
            ]}})
        };
        put(
            &path,
            &rows(vec![
                notice("kone", "completed"),
                call("one", "mcp__workers__run"),
                start("one", "kone"),
                call("two", "mcp__workers__run"),
                start("two", "ktwo"),
                call("grep", "Bash"),
                start("grep", "kfixture"),
                start("unknown", "kunpaired"),
            ]),
        );
        let mut reader = Reader::open(&path, 8192).unwrap();
        assert_eq!(reader.mcp_tasks().len(), 2, "the same text from Bash or an unpaired result opens nothing");
        assert!(
            reader.mcp_tasks().iter().all(|task| task.status == McpStatus::Running),
            "old report, before the start"
        );
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        let before = reader.chat().latest;
        write!(file, "{}", rows(vec![notice("other", "failed"), notice("kone", "unexpected")])).unwrap();
        assert!(reader.poll().unwrap().background_changed);
        assert!(reader.mcp_tasks().iter().all(|t| t.status == McpStatus::Running));
        write!(file, "{}", rows(vec![notice("kone", "finished")])).unwrap();
        reader.poll().unwrap();
        let [running, done] = reader.mcp_tasks().try_into().unwrap();
        assert_eq!((running.id.as_str(), running.status), ("ktwo", McpStatus::Running));
        assert_eq!((done.id.as_str(), done.status), ("kone", McpStatus::Completed));
        assert_eq!(reader.chat().latest, before, "a delivery leaves the composer's gate signal alone");
        assert!(reader.chat().delivery.is_some(), "no summary needed to start a delivery turn");
        assert_eq!(reader.chat().prompt, None, "the new turn is not a human prompt");
    }

    #[test]
    fn only_a_workers_run_call_carries_a_worker_call() {
        let dir = TempDir::new("background-worker-call");
        let path = dir.0.join("session.jsonl");
        let mut rows = String::new();
        for (id, name) in
            [("one", "mcp__workers__run"), ("two", "mcp__workers__result"), ("three", "mcp__workers__list")]
        {
            let call = json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":id,"name":name,"input":{"worker":"w1"}}
            ]}});
            let start = json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":[
                {"type":"text","text":format!("MCP tool \"workers/x\" started server-side task job_{id}. It was moved to the background as task k{id} and keeps running on the server.")}
            ]}]}});
            rows.push_str(&format!(
                "{call}
{start}
"
            ));
        }
        put(&path, &rows);
        let reader = Reader::open(&path, 8192).unwrap();
        let calls: Vec<_> = reader.mcp_tasks().iter().map(|t| (t.id.clone(), t.worker_call.is_some())).collect();
        assert_eq!(calls.len(), 3, "{calls:?}");
        for (id, has) in calls {
            assert_eq!(has, id == "kone", "{id}");
        }
    }

    #[test]
    fn background_agents_and_workflows_are_open_from_their_launch_until_a_notification_or_a_stop() {
        let dir = TempDir::new("background-launched");
        let path = dir.0.join("session.jsonl");
        let call = |id: &str, name: &str| json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":{}}]}});
        // As Claude Code 2.1.332 records them: the launch in the result's `toolUseResult`.
        let result = |tool: &str, structured: Value| {
            json!({"type":"user","toolUseResult":structured,"message":{"content":[
                {"type":"tool_result","tool_use_id":tool,"content":[{"type":"text","text":"Running in the background."}]}
            ]}})
        };
        let agent = |tool: &str, id: &str| {
            result(tool, json!({"status":"async_launched","agentId":id,"isAsync":true,"canReadOutputFile":true}))
        };
        let workflow = |tool: &str, id: &str| {
            result(tool, json!({"status":"async_launched","taskId":id,"taskType":"local_workflow","runId":"wf_1"}))
        };
        let notice = |id: &str| {
            json!({"type":"user","turnOrigin":"task_notification","origin":{"kind":"task-notification"},
                "message":{"content":format!("<task-notification>\n<task-id>{id}</task-id>\n<tool-use-id>t</tool-use-id>\n<status>completed</status>\n<summary>Done</summary>\n</task-notification>")}})
        };
        let queued = |id: &str| {
            json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification",
                "prompt":format!("<task-notification>\n<task-id>{id}</task-id>\n<status>failed</status>\n</task-notification>")}})
        };
        let stop = |tool: &str, id: &str| {
            result(
                tool,
                json!({"message":format!("Successfully stopped task: {id}"),"task_id":id,
                    "task_type":"local_workflow","command":"review"}),
            )
        };
        let rows = |values: Vec<Value>| values.into_iter().map(|row| row.to_string() + "\n").collect::<String>();
        put(
            &path,
            &rows(vec![
                // A report recorded before the launch says nothing about it.
                notice("aone"),
                call("t1", "Agent"),
                agent("t1", "aone"),
                call("t2", "Agent"),
                agent("t2", "atwo"),
                call("t3", "Workflow"),
                workflow("t3", "wone"),
                call("t4", "Workflow"),
                workflow("t4", "wtwo"),
                // A foreground agent's result, a shell's and an unknown kind open nothing.
                call("t5", "Agent"),
                result("t5", json!({"status":"completed","agentId":"athree"})),
                call("t6", "Bash"),
                result("t6", json!({"backgroundTaskId":"bshell","outputFile":"C:/tmp/out"})),
                call("t7", "Monitor"),
                result("t7", json!({"status":"async_launched","taskId":"mone","taskType":"monitor_ws"})),
            ]),
        );
        let mut reader = Reader::open(&path, 8192).unwrap();
        let open = |reader: &Reader| {
            reader.launched().into_iter().filter(|t| t.open).map(|t| (t.id, t.kind)).collect::<Vec<_>>()
        };
        assert_eq!(
            open(&reader),
            [
                ("aone".to_owned(), LaunchKind::Agent),
                ("atwo".to_owned(), LaunchKind::Agent),
                ("wone".to_owned(), LaunchKind::Workflow),
                ("wtwo".to_owned(), LaunchKind::Workflow)
            ]
        );
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        // A report that starts a turn, one handed into a running turn, and a stop.
        let mut stop_call = call("t8", "TaskStop");
        stop_call["message"]["content"][0]["input"] = json!({"task_id":"wtwo"});
        let more = vec![notice("aone"), queued("wone"), stop_call, stop("t8", "wtwo")];
        write!(file, "{}", rows(more)).unwrap();
        assert!(reader.poll().unwrap().background_changed);
        assert_eq!(open(&reader), [("atwo".to_owned(), LaunchKind::Agent)]);
        assert_eq!(reader.launched().len(), 4, "the reported ones are kept, closed");
    }

    #[test]
    fn a_turn_claude_code_starts_by_itself_is_a_delivery_and_a_typed_prompt_is_not() {
        use crate::transcript::PriorTurn;
        let dir = TempDir::new("background-turn-origins");
        let path = dir.0.join("session.jsonl");
        let rows = |values: Vec<Value>| values.into_iter().map(|row| row.to_string() + "\n").collect::<String>();
        let answer = json!({"type":"assistant","message":{"stop_reason":"end_turn",
            "content":[{"type":"text","text":"Done."}]}});
        let hello = json!({"type":"user","turnOrigin":"human","message":{"content":"Hello"}});
        put(&path, &rows(vec![hello, answer.clone()]));
        let mut reader = Reader::open(&path, 8192).unwrap();
        assert_eq!(reader.chat().delivery, None, "the user's own prompt");
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        // As Claude Code 2.1.332 writes a wake-up Claude scheduled, its own continuation and a
        // notice of its own: records of its own that show nothing and start a turn.
        for (origin, meta, text) in [
            ("scheduled", true, "Check the build."),
            ("auto_continuation", true, "Your claude.ai usage limit has reset. Continue the task you were working on."),
            ("system", true, "[Cross-session idle notice] another session is idle"),
            ("host_synthetic", false, "<system-reminder>The session moved.</system-reminder>"),
        ] {
            let before = reader.chat();
            let wake = json!({"type":"user","isMeta":meta,"turnOrigin":origin,"message":{"content":text}});
            write!(file, "{}", rows(vec![wake])).unwrap();
            reader.poll().unwrap();
            let after = reader.chat();
            assert!(after.delivery > before.delivery, "{origin}");
            assert!(after.delivery > after.latest.map(|(at, _)| at), "{origin}: the turn before it is not the newest");
            assert_eq!(after.prompt, before.prompt, "{origin}: not a prompt of the user's");
            let start = after.delivery.unwrap();
            write!(file, "{}", rows(vec![answer.clone()])).unwrap();
            reader.poll().unwrap();
            let end = reader.chat().latest.unwrap().0;
            assert_eq!(reader.chat().turn_end_before(start, end + 1), PriorTurn::Ended(end), "{origin}");
            // The turn before it ended before the delivery, not with the delivery's answer.
            let prior = before.latest.unwrap().0;
            assert_eq!(reader.chat().turn_end_before(prior - 1, end + 1), PriorTurn::Ended(prior), "{origin}");
        }
        // Claude Code's other records of its own (a Stop hook's feedback) start no turn, nor does
        // the summary of a compaction made inside such a turn, which carries the turn's origin.
        let before = reader.chat().delivery;
        let feedback = json!({"type":"user","isMeta":true,"message":{"content":"Stop hook feedback: run the tests"}});
        let summary = json!({"type":"user","isCompactSummary":true,"isVisibleInTranscriptOnly":true,
            "turnOrigin":"scheduled","message":{"content":"This session is being continued from a previous conversation."}});
        write!(file, "{}", rows(vec![feedback, summary])).unwrap();
        reader.poll().unwrap();
        assert_eq!(reader.chat().delivery, before);
    }

    #[test]
    fn a_powershell_launch_and_a_command_moved_to_the_background_while_it_ran_are_background_shells() {
        let dir = TempDir::new("background-moved");
        let path = dir.0.join("session.jsonl");
        let call = |id: &str, name: &str, input: Value| json!({"type":"assistant","message":{"content":[{"id":id,"type":"tool_use","name":name,"input":input}]}});
        let result = |id: &str, structured: Value, text: String| {
            json!({"type":"user","toolUseResult":structured,
                "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":text}]}})
        };
        let tail = "You will be notified when it completes. It is running now: do not start a second copy while \
                    it runs.\nSession cwd remains C:\\work";
        // As Claude Code 2.1.332 writes them.
        let asked = |task: &str| {
            format!(
                "Command running in background with ID: {task}. Output is being written to: C:\\tmp\\{task}.output. {tail}"
            )
        };
        let timed_out = |task: &str| {
            format!(
                "Compiling fixture v0.1.0\nCommand did not complete within its 120s timeout and was moved to the \
                 background (ID: {task}). Output is being written to: C:\\tmp\\{task}.output. {tail}"
            )
        };
        let for_a_message = |task: &str| {
            format!(
                "Command was moved to the background (ID: {task}) so that a message that arrived while it was \
                 running can reach you; it was not interrupted. Output is being written to: C:\\tmp\\{task}.output. {tail}"
            )
        };
        let by_user = |task: &str| {
            format!(
                "Command was manually backgrounded by user with ID: {task}. Output is being written to: C:\\tmp\\{task}.output."
            )
        };
        let run = json!({"command":"cargo test","run_in_background":true});
        let plain = json!({"command":"cargo test"});
        let entries = [
            call("t1", "PowerShell", run),
            result("t1", json!({"backgroundTaskId":"b1"}), asked("b1")),
            call("t2", "Bash", plain.clone()),
            result("t2", json!({"backgroundTaskId":"b2","timedOutAfterMs":120_000}), timed_out("b2")),
            call("t3", "PowerShell", plain.clone()),
            result("t3", json!({"backgroundTaskId":"b3","backgroundedToDeliverMessage":true}), for_a_message("b3")),
            call("t4", "Bash", plain.clone()),
            result("t4", json!({"backgroundTaskId":"b4","backgroundedByUser":true}), by_user("b4")),
            // A command that only printed such a notice ran in the foreground: Claude Code's own
            // record of the result names no task, or another one.
            call("t5", "Bash", plain.clone()),
            result("t5", json!({"stdout":"x","interrupted":false}), timed_out("b5")),
            call("t6", "Bash", plain.clone()),
            result("t6", json!({"stdout":"x","interrupted":false}), asked("b6")),
            call("t7", "Bash", plain.clone()),
            result("t7", json!({"backgroundTaskId":"b7"}), timed_out("b9") + "\nall done"),
            // An ordinary command that ended.
            call("t8", "Bash", plain),
            result("t8", json!({"stdout":"ok","interrupted":false}), "ok".into()),
        ];
        put(&path, &format!("{}\n", entries.map(|v| v.to_string()).join("\n")));
        let mut reader = Reader::open(&path, 1024 * 1024).unwrap();
        let shells = reader.background_shells();
        let mut found = shells.iter().map(|s| (s.id.as_str(), s.output.as_str(), s.status)).collect::<Vec<_>>();
        found.sort_unstable_by(|a, b| a.0.cmp(b.0));
        assert_eq!(
            found,
            [
                ("b1", r"C:\tmp\b1.output", ShellStatus::Running),
                ("b2", r"C:\tmp\b2.output", ShellStatus::Running),
                ("b3", r"C:\tmp\b3.output", ShellStatus::Running),
                ("b4", r"C:\tmp\b4.output", ShellStatus::Running),
                ("b7", "", ShellStatus::Running), // b9's output is not b7's.
            ]
        );
        // Each ends by its notification like any other.
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        for id in ["b2", "b3"] {
            let notice = json!({"type":"user","isMeta":true,"message":{"content":format!(
                "<task-notification><task-id>{id}</task-id><status>completed</status><summary>Command ended (exit code 0)</summary></task-notification>")}});
            writeln!(file, "{notice}").unwrap();
        }
        assert!(reader.poll().unwrap().background_changed);
        let running = reader
            .background_shells()
            .into_iter()
            .filter(|s| s.status == ShellStatus::Running)
            .map(|s| s.id)
            .collect::<Vec<_>>();
        assert_eq!(running.len(), 3);
        assert!(running.contains(&"b1".to_owned()) && running.contains(&"b4".to_owned()));
    }

    #[test]
    fn b5_cliworkers_carried_launch_time_and_lookup_non_ownership() {
        let dir = TempDir::new("b5-cliworkers");
        let orig = dir.0.join("orig.jsonl");
        let launch_ts = "2026-12-21T10:00:00Z";
        let result_ts = "2026-12-21T10:00:05Z";
        let orig_lines = [
            json!({
                "type": "assistant", "timestamp": launch_ts,
                "message": {"content": [
                    {"id": "cw1", "type": "tool_use", "name": "mcp__cliworkers__run",
                     "input": {"worker": "codex", "label": "lint", "prompt": "run lint"}}
                ]}
            }),
            json!({
                "type": "user", "timestamp": result_ts,
                "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "cw1",
                     "content": "MCP tool \"cliworkers/run\" started server-side task job_cw1_1-lint. It was moved to the background as task k_cw1."}
                ]}
            }),
        ];
        put(&orig, &format!("{}\n", orig_lines.map(|v| v.to_string()).join("\n")));

        // 1. Direct transcript recognizes mcp__cliworkers__run as a verified worker_launch.
        let r_orig = Reader::open(&orig, 1 << 20).unwrap();
        let launched = r_orig.mcp_tasks().into_iter().find(|t| t.job == "job_cw1_1-lint").expect("cliworkers launch");
        assert!(launched.worker_launch, "mcp__cliworkers__run must set worker_launch");
        assert_eq!(launched.worker_call.as_ref().and_then(|c| c.worker.as_deref()), Some("codex"));
        let expected_start_ms = chat::clock_ms(launch_ts).unwrap();
        assert_eq!(launched.start_ms, Some(expected_start_ms));

        // 2. BackgroundWatch carries the verified cliworkers launch with its original launch time.
        let mut watch = BackgroundWatch::new(&orig, 0).unwrap();
        loop {
            match watch.poll(|| false).unwrap() {
                BackgroundProgress::Ready(w) => {
                    assert!(w.is_some(), "expected running carried cliworkers job");
                    break;
                }
                BackgroundProgress::Scanning => continue,
                BackgroundProgress::Partial => panic!("unexpected partial"),
            }
        }
        let carry = watch.carry();
        let carried_entry = carry.monitors().mcp().get("k_cw1").expect("carried cliworkers task");
        assert!(carried_entry.worker_launch, "carried mcp__cliworkers__run must retain worker_launch");
        assert_eq!(carried_entry.start_ms, Some(expected_start_ms), "carried task must preserve launch timestamp");

        // 3. In the successor transcript (20 minutes later), a `result` lookup on the carried job
        //    keeps original launch provenance while a `result` lookup on a FOREIGN job NEVER
        //    manufactures worker_launch ownership.
        let succ = dir.0.join("succ.jsonl");
        let later_ts = "2026-12-21T10:20:00Z";
        let succ_lines = [
            json!({
                "type": "assistant", "timestamp": later_ts,
                "message": {"content": [
                    {"id": "r1", "type": "tool_use", "name": "mcp__cliworkers__result",
                     "input": {"job": "job_cw1_1-lint", "wait_seconds": 0}},
                    {"id": "r2", "type": "tool_use", "name": "mcp__workers__result",
                     "input": {"job": "job_foreign_9-other", "wait_seconds": 0}}
                ]}
            }),
            json!({
                "type": "user", "timestamp": later_ts,
                "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "r1", "content": "job_cw1_1-lint: running"},
                    {"type": "tool_result", "tool_use_id": "r2", "content": "job_foreign_9-other: running"}
                ]}
            }),
        ];
        put(&succ, &format!("{}\n", succ_lines.map(|v| v.to_string()).join("\n")));
        let r_succ = Reader::open(&succ, 1 << 20).unwrap();
        let now_ms = chat::clock_ms(later_ts).unwrap();
        let tasks = r_succ.mcp_tasks_with(carry.monitors(), now_ms);

        let make_done_job = |id: &str, worker: Option<&str>, label: Option<&str>| crate::bridge::Job {
            id: id.into(),
            label: label.map(str::to_owned),
            worker: worker.map(str::to_owned),
            model: None,
            effort: None,
            effort_default: false,
            directory: std::path::PathBuf::new(),
            dir: dir.0.clone(),
            state: crate::bridge::State::Done,
            owner_gone: false,
            started_ms: expected_start_ms as u64,
            running_ms: Some(expected_start_ms as u64),
            finished_ms: Some((expected_start_ms + 1_200_000) as u64),
            last_event_ms: None,
            last_tool: None,
            in_flight: None,
            waiting: None,
            owner: Some(1),
            child_pid: None,
            saved_ms: now_ms as u64,
            log: std::path::PathBuf::new(),
        };

        let carried_task = tasks.iter().find(|t| t.job == "job_cw1_1-lint").expect("carried task");
        assert!(carried_task.worker_launch, "carried handover descendant keeps worker_launch");
        assert_eq!(
            carried_task.start_ms,
            Some(expected_start_ms),
            "carried task compares against original launch time"
        );
        let bridge_job = make_done_job("job_cw1_1-lint", Some("codex"), Some("lint"));
        assert!(
            carried_task.matches_bridge_job(&bridge_job),
            "long-running carried job must match bridge job using original launch time even after a 20m lookup"
        );

        let foreign_task = tasks.iter().find(|t| t.job == "job_foreign_9-other").expect("observed foreign job");
        assert!(!foreign_task.worker_launch, "mere result lookup must NEVER set worker_launch");
        let foreign_bridge_job = make_done_job("job_foreign_9-other", None, None);
        assert!(
            !foreign_task.matches_bridge_job(&foreign_bridge_job),
            "unproved foreign job observed via result must NOT match for goal attribution"
        );
    }
}
