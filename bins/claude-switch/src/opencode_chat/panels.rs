//! What the chat's side panel shows: context usage and cost, MCP servers, to-dos, changed files,
//! agents, shells and worker jobs. All `Eq`, so comparing a `Status` stays exact.

use crate::opencode_chat::types::ModelRef;

pub(crate) const MAX_DIFF_FILES: usize = 256;
pub(crate) const MAX_PATCH_BYTES: usize = 512 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenBreakdown {
    pub input: u64,
    pub output: u64,
    pub reasoning: Option<u64>,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl TokenBreakdown {}

/// Context occupancy and cumulative spend for a session (survey §1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextUsage {
    pub writer: crate::compact_runner::WriterUsage,
    /// Latest eligible assistant step's total tokens (after last completed compaction, before revert).
    pub tokens: Option<u64>,
    /// Context window limit of the model used by that step (or current model when unmeasured).
    pub limit: Option<u64>,
    /// Rounded percentage `round(100 * tokens / limit)` when both are known and `limit > 0`.
    pub percent: Option<u32>,
    /// Per-bucket breakdown of the latest eligible assistant step.
    pub step_breakdown: Option<TokenBreakdown>,
    /// Model of the latest eligible assistant step.
    pub step_model: Option<ModelRef>,
    /// True after a completed compaction before the next measured assistant step arrives.
    pub compacted_waiting: bool,
    /// A restored estimate, independent of whether the cost is estimated.
    pub tokens_estimated: bool,
    /// Cumulative USD cost of root session + known descendants, in nano-dollars (1e-9 USD).
    pub total_cost_nanos: u64,
    pub root_cost_nanos: u64,
    pub descendant_cost_nanos: u64,
    pub descendant_count: usize,
    /// A native tab's cost is Switch's own estimate from catalogue prices (decision E9):
    /// `Some(true)` priced, `Some(false)` no price known for the model; `None`: OpenCode's figure.
    pub estimated: Option<bool>,
    pub side_tokens: u64,
    pub side_cost_nanos: Option<u64>,
}

impl ContextUsage {
    pub fn total_cost_usd(&self) -> f64 {
        self.total_cost_nanos.saturating_add(self.side_cost_nanos.unwrap_or(0)) as f64 / 1_000_000_000.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpStatus {
    Connected,
    Pending,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only the pane's tests make it; goes when the shared pane is cleaned up")
    )]
    Disabled,
    Failed(String, u64),
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only the pane's tests make it; goes when the shared pane is cleaned up")
    )]
    NeedsAuth(String),
    Other(String),
}

impl McpStatus {
    pub fn label(&self) -> &str {
        match self {
            McpStatus::Connected => "connected",
            McpStatus::Pending => "pending",
            McpStatus::Disabled => "disabled",
            McpStatus::Failed(..) => "failed",
            McpStatus::NeedsAuth(_) => "needs auth",
            McpStatus::Other(s) => s.as_str(),
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            McpStatus::Failed(e, _) | McpStatus::NeedsAuth(e) if !e.is_empty() => Some(e.as_str()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub title: Option<String>,
    pub status: McpStatus,
}

impl McpServer {
    pub fn display_name(&self) -> &str {
        self.title.as_deref().filter(|s| !s.is_empty()).unwrap_or(&self.name)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum McpLoadState {
    #[default]
    Loading,
    Ready(Vec<McpServer>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only the pane's tests make it; goes when the shared pane is cleaned up")
    )]
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileDiffStatus {
    Added,
    Deleted,
    Modified,
}

impl FileDiffStatus {
    pub fn label(self) -> &'static str {
        match self {
            FileDiffStatus::Added => "added",
            FileDiffStatus::Deleted => "deleted",
            FileDiffStatus::Modified => "modified",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileDiffItem {
    pub file: String,
    pub patch: String,
    pub additions: usize,
    pub deletions: usize,
    pub status: FileDiffStatus,
    /// True when OpenCode truncated the patch.
    pub more: bool,
}

impl FileDiffItem {
    pub(crate) fn revision(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        self.hash(&mut hash);
        hash.finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffComment {
    pub location: String,
    pub revision: u64,
}

impl DiffComment {
    pub(crate) fn matches(&self, diff: &DiffLoadState) -> bool {
        matches!(diff, DiffLoadState::Ready(files) if files.iter().any(|file| file.revision() == self.revision))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DiffLoadState {
    #[default]
    Idle,
    Ready(Vec<FileDiffItem>),
}

/// Complete side-panel snapshot attached to [`crate::opencode_chat::types::Status`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelSnapshot {
    pub work: PanelWork,
    pub shells: Vec<Shell>,
    /// Worker jobs this chat's calls started, oldest first.
    pub workers: Vec<WorkerRun>,
    pub children: std::sync::Arc<Vec<Child>>,
    /// The chat's workflows, oldest first (native agent).
    pub flows: std::sync::Arc<Vec<FlowRun>>,
    pub viewing: Option<String>,
    pub child_error: bool,
    pub context: ContextUsage,
    pub mcp: McpLoadState,
    pub todos: Vec<TodoItem>,
    pub diff: DiffLoadState,
}

impl PanelSnapshot {
    /// True when the side panel has meaningful data to show automatically on wide screens.
    pub fn has_content(&self) -> bool {
        !self.shells.is_empty()
            || !self.children.is_empty()
            || !self.flows.is_empty()
            || !self.workers.is_empty()
            || self.context.tokens.is_some()
            || self.context.total_cost_nanos > 0
            || self.context.compacted_waiting
            || !self.todos.is_empty()
            || matches!(&self.diff, DiffLoadState::Ready(files) if !files.is_empty())
            || matches!(&self.mcp, McpLoadState::Ready(servers) if !servers.is_empty())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChildState {
    Running,
    Waiting,
    Finished,
    Failed,
    Stopped,
    #[default]
    Unknown,
}
impl ChildState {
    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Child {
    pub workflow_managed: bool,
    pub model: Option<super::types::ModelRef>,
    pub id: String,
    pub parent: String,
    pub name: String,
    pub title: String,
    pub state: ChildState,
    pub started: i64,
    pub ended: Option<i64>,
    /// The call in the conversation that started it.
    pub call: String,
    /// What it did and used since its latest start in this window; empty for one of before.
    pub work: ChildWork,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChildWork {
    pub last_tool: Option<String>,
    /// The start of what it writes, or wrote last.
    pub start: Option<std::sync::Arc<str>>,
    /// The end of that text, which is its latest.
    pub text: Option<std::sync::Arc<str>>,
    /// Its last message, or why there is none, once it ended.
    pub result: Option<std::sync::Arc<str>>,
    pub usage: Option<claude_switch_agent::Usage>,
    /// What its calls cost by the catalogue's prices, when each has one.
    pub cost_nanos: Option<u64>,
}

/// What a box of the Agents page asks of the window around the chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkAction {
    /// A worker job's page with its whole result.
    Result(String, Option<std::path::PathBuf>),
    /// A worker job's page with the message box ready to type in.
    Message(String, Option<std::path::PathBuf>),
    /// End a worker job whose process the user confirmed.
    Stop { job: String, dir: std::path::PathBuf, owner: u32, pid: u32 },
    /// A subagent's page. `full`: with its whole result.
    Agent { id: String, full: bool },
}

/// A subagent as its page shows it.
#[derive(Clone, Debug)]
pub struct AgentView {
    pub child: Child,
    pub facts: Vec<(&'static str, String)>,
    /// Its call is in the loaded conversation.
    pub call: bool,
}

impl AgentView {
    /// It can be messaged and stopped by itself: a workflow's agent is its workflow's.
    pub fn controllable(&self) -> bool {
        self.child.state.active() && !self.child.workflow_managed
    }
}

impl Child {
    /// Whether the conversation's rows and header say the same of both. What a subagent does
    /// meanwhile is only in the panel and on its page.
    pub fn drawn_alike(&self, other: &Child) -> bool {
        let Child { workflow_managed, model, id, parent, name, title, state, started, ended, call, work: _ } = self;
        (workflow_managed, model, id, parent, name)
            == (&other.workflow_managed, &other.model, &other.id, &other.parent, &other.name)
            && (title, state, started, ended, call)
                == (&other.title, &other.state, &other.started, &other.ended, &other.call)
    }

    /// The open agent's header: its name and the first line of its task (marked "…" when more
    /// follows), then its state, model and effort, kept apart so a long task cannot hide them.
    pub fn header(&self) -> (String, String) {
        let mut lines = self.title.trim().lines();
        let first = lines.next().unwrap_or("").trim();
        let more = if lines.next().is_some() { "…" } else { "" };
        let title = if first.is_empty() { self.name.clone() } else { format!("{} · {first}{more}", self.name) };
        let mut facts = vec![format!("{:?}", self.state)];
        facts.extend(self.model.as_ref().map(|m| crate::effort_label::join([Some(m.id.as_str()), Some(m.effort())])));
        facts.push("Read only".into());
        (title, facts.join(" · "))
    }
}

/// Where a native chat's workflow stands (`claude_switch_agent::workflows::FlowState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowRunState {
    Running,
    /// No new agent starts; those that run finish.
    Paused,
    Done,
    Failed,
    Stopped,
    /// It reached its limit of tokens or agents.
    Limit,
    /// The session closed while it ran.
    Interrupted,
}

impl FlowRunState {
    /// An engine drives it: it can be paused and stopped.
    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }

    /// It ended without being done and can go on with the replies it has.
    pub fn resumable(self) -> bool {
        matches!(self, Self::Failed | Self::Stopped | Self::Limit | Self::Interrupted)
    }
}

/// What the user does to a workflow from its card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowAct {
    Pause,
    Resume,
    Stop,
}

/// A workflow of a native chat for the Agents tab. `run` is the form Claude tabs list Claude
/// Code's own workflows in (one phase for each step of the plan), so that both draw the same card
/// and the same rows; the rest is what only the native engine knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowRun {
    pub run: claude_switch_core::transcript::WorkflowRun,
    pub state: FlowRunState,
    /// Why it ended as it did.
    pub note: String,
    /// Tokens counted against its limit (input not read from the cache, and output), and the limit.
    pub spent: u64,
    pub limit: u64,
    /// Input read from the cache, over all its runs.
    pub cached: u64,
    /// Agents counted against its limit, and the limit.
    pub agents: (u32, u32),
    /// What the run under way is expected to take at the least: the agents its steps would start
    /// with what they found, the most its plan can start, and tokens of the kind its limit
    /// counts. None until the run was sized, and once it is over.
    pub expected: Option<(u32, u32, u64)>,
    /// It ended because a step is sized above its whole limit of tokens: Resume would end the
    /// same way.
    pub too_large: bool,
}

/// A job of the workers bridge that a call in this chat started: `cliworkers.run` inside a Code
/// Mode script, or the MCP tool `cliworkers_run` (`session::worker_runs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerRun {
    /// The job id the run's answer named ("started job_… on worker …").
    pub job: String,
    /// The tool call that started it (a script's, for a run inside one).
    pub call: String,
    /// The run call's label, worker, effort and folder; the answer's worker when the call named
    /// none (it ran on the default).
    pub input: claude_switch_core::bridge::WorkerCall,
    /// When its call started (Unix ms, OpenCode's clock).
    pub started: Option<i64>,
    /// The bridge's state file of the job, as the window last read it from any of the bridge's
    /// folders. The session leaves it empty; the pane fills it in.
    pub state: Option<std::sync::Arc<claude_switch_core::bridge::Job>>,
}

impl WorkerRun {
    /// It runs: its file says queued or running and its owner is there. A job whose file was not
    /// found (yet), or whose owner went, does not count as running.
    pub fn live(&self) -> bool {
        self.state.as_ref().is_some_and(|j| j.live())
    }

    /// Its label (the bridge's file's once read, else the call's), else its id.
    pub fn name(&self) -> &str {
        self.state.as_ref().and_then(|j| j.label.as_deref()).or(self.input.label.as_deref()).unwrap_or(&self.job)
    }

    /// The worker it runs on (the bridge's file's once read, else the call's).
    pub fn worker(&self) -> Option<&str> {
        self.state.as_ref().and_then(|j| j.worker.as_deref()).or(self.input.worker.as_deref())
    }

    /// When it started running, by its file, else by its call.
    pub fn started_ms(&self) -> Option<i64> {
        let file = self.state.as_ref().map(|j| j.running_ms.unwrap_or(j.started_ms));
        file.and_then(|ms| i64::try_from(ms).ok()).filter(|&ms| ms > 0).or(self.started)
    }

    /// When it ended, by its file.
    pub fn ended_ms(&self) -> Option<i64> {
        self.state.as_ref().and_then(|j| j.finished_ms).and_then(|ms| i64::try_from(ms).ok())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    pub id: String,
    pub state: ChildState,
    pub ended: Option<i64>,
    pub script: bool,
    pub is_call: bool,
    pub title: String,
    pub started: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelRequest {
    Read { id: String, call: String },
    StopShell { id: String, call: String },
    StopChild { id: String, started: i64 },
    RetryMcp { name: String, generation: u64 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelWork {
    pub mask_revision: usize,
    /// Shell ID to its launch call. No output paths are accepted from the transcript.
    pub calls: std::collections::BTreeMap<String, String>,
    pub output: Option<(String, String, std::sync::Arc<str>)>,
    pub notice: Option<&'static str>,
}

impl PanelSnapshot {
    pub fn record_shell_calls(&mut self, all: &[claude_switch_agent::tools::shells::ShellInfo]) {
        self.work.calls = all.iter().map(|s| (s.id.clone(), s.call.clone())).collect();
        // A running preview is never the final read. Invalidate it once on completion.
        if self.work.output.as_ref().is_some_and(|(id, call, _)| {
            self.work.calls.get(id) != Some(call)
                || (self.shells.iter().any(|s| &s.id == id && s.state.active())
                    && all.iter().any(|s| &s.id == id && s.ended.is_some()))
        }) {
            self.work.output = None;
        }
    }
}
