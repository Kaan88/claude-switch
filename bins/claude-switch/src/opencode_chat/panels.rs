//! Read-only OpenCode side-panel data models and state tracker:
//! 1. Context usage & cost (including descendant sessions, matching OpenCode's TUI calculation).
//! 2. MCP server status (refreshed on `mcp.status.changed`, coalesced).
//! 3. To-do list projection (derived from the latest completed `todowrite` call before revert).
//! 4. Latest-turn changed files (`GET /api/session/{id}/diff`, invalidated on step/execution/revert).
//! 5. Magic Context sidebar & status detail popup (via standalone [`super::magic_context`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::opencode_chat::link::http::sanitize_bounded;
use crate::opencode_chat::magic_context::{
    DetailOutcome, SidebarOutcome, SidebarSnapshot, StatusDetail, UnavailableReason, project_directory_key,
};
use crate::opencode_chat::session::reducer::{AssistantPartKind, Conversation, MessageBody};
use crate::opencode_chat::session::tools::WireToolStatus;
use crate::opencode_chat::types::ModelRef;

const MAX_MCP_SERVERS: usize = 128;
const MAX_TODOS: usize = 256;
pub(crate) const MAX_DIFF_FILES: usize = 256;
pub(crate) const MAX_PATCH_BYTES: usize = 512 * 1024;
pub(super) const MAX_CHILDREN_PER_PAGE: usize = 64;
const MAX_CHILD_PAGES: usize = 8;

/// Coalescing debounce for bursty `mcp.status.changed` events at server startup.
pub(crate) const MCP_DEBOUNCE: Duration = Duration::from_millis(150);
/// Coalescing debounce for diff invalidation after tool/step/execution events.
pub(crate) const DIFF_DEBOUNCE: Duration = Duration::from_millis(180);
/// Minimum spacing between automatic Magic Context sidebar refreshes.
pub(crate) const MAGIC_DEBOUNCE: Duration = Duration::from_millis(400);

// ---- public snapshot types (all Eq so Status comparison stays exact) ------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenBreakdown {
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl TokenBreakdown {
    pub fn total(self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.reasoning)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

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
    Disabled,
    Failed(String),
    NeedsAuth(String),
    Other(String),
}

impl McpStatus {
    pub fn label(&self) -> &str {
        match self {
            McpStatus::Connected => "connected",
            McpStatus::Pending => "pending",
            McpStatus::Disabled => "disabled",
            McpStatus::Failed(_) => "failed",
            McpStatus::NeedsAuth(_) => "needs auth",
            McpStatus::Other(s) => s.as_str(),
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            McpStatus::Failed(e) | McpStatus::NeedsAuth(e) if !e.is_empty() => Some(e.as_str()),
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
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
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
    Loading,
    Ready(Vec<FileDiffItem>),
    Error(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MagicContextSidebarState {
    /// No live Magic Context plugin found for this directory -> section hidden.
    #[default]
    Hidden,
    /// Plugin present, but snapshot failed/disabled/malformed -> show "Unavailable", never zeros.
    Unavailable(UnavailableReason),
    Ready(Box<SidebarSnapshot>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MagicContextDetailState {
    #[default]
    Idle,
    Loading,
    Unavailable {
        reason: UnavailableReason,
        server_version: Option<String>,
    },
    Ready(Box<StatusDetail>),
}

/// Complete side-panel snapshot attached to [`crate::opencode_chat::types::Status`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelSnapshot {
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
    pub magic_sidebar: MagicContextSidebarState,
    pub magic_detail: MagicContextDetailState,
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
            || !matches!(self.magic_sidebar, MagicContextSidebarState::Hidden)
    }
}

// ---- hub <-> session Magic Context effect/reply messages ------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MagicContextRequest {
    Sidebar { folder: PathBuf, session: String },
    StatusDetail { folder: PathBuf, session: String, model_key: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MagicContextReply {
    Sidebar(SidebarOutcome),
    StatusDetail(DetailOutcome),
    /// Bounded Magic Context worker queue was full; clears in-flight state without clobbering
    /// existing sidebar data.
    Dropped {
        detail: bool,
    },
}

// ---- parsers --------------------------------------------------------------------------------

/// Parses `{input, output, reasoning, cache: {read, write}}`.
pub fn parse_token_breakdown(value: &Value) -> Option<TokenBreakdown> {
    let obj = value.as_object()?;
    let input = json_u64(obj.get("input")).unwrap_or(0);
    let output = json_u64(obj.get("output")).unwrap_or(0);
    let reasoning = json_u64(obj.get("reasoning")).unwrap_or(0);
    let cache = obj.get("cache").and_then(Value::as_object);
    let cache_read =
        cache.and_then(|c| json_u64(c.get("read"))).or_else(|| json_u64(obj.get("cacheRead"))).unwrap_or(0);
    let cache_write =
        cache.and_then(|c| json_u64(c.get("write"))).or_else(|| json_u64(obj.get("cacheWrite"))).unwrap_or(0);
    let has_any_key = obj.contains_key("input")
        || obj.contains_key("output")
        || obj.contains_key("reasoning")
        || obj.contains_key("cache");
    has_any_key.then_some(TokenBreakdown { input, output, reasoning, cache_read, cache_write })
}

/// Parses numeric USD cost into nano-dollars (`1 USD = 1_000_000_000`).
pub fn parse_cost_nanos(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some((n * 1_000_000_000.0).round().min(u64::MAX as f64) as u64)
}

fn json_u64(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 { Some(f.round().min(u64::MAX as f64) as u64) } else { None }
}

/// Extracts `(providerID, modelID) -> limit.context` from `GET /api/model`.
pub fn parse_model_limits(body: &Value) -> HashMap<(String, String), u64> {
    let mut out = HashMap::new();
    let Some(arr) = body.get("data").and_then(Value::as_array).or_else(|| body.as_array()) else {
        return out;
    };
    for item in arr.iter().take(2048) {
        let Some(obj) = item.as_object() else { continue };
        let Some(provider) = obj.get("providerID").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(id) = obj.get("id").or_else(|| obj.get("modelID")).and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(ctx) = obj.get("limit").and_then(|l| json_u64(l.get("context"))).filter(|&n| n > 0) {
            out.insert((provider.to_owned(), id.to_owned()), ctx);
        }
    }
    out
}

/// Parses `GET /api/mcp` `{location, data: [{name, title?, status}]}`.
pub fn parse_mcp_servers(body: &Value) -> Result<Vec<McpServer>, String> {
    let data = body.get("data").unwrap_or(body);
    let mut out = Vec::new();
    if let Some(arr) = data.as_array() {
        for item in arr.iter().take(MAX_MCP_SERVERS) {
            let Some(obj) = item.as_object() else { continue };
            let Some(name) = obj.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            let title =
                obj.get("title").and_then(Value::as_str).map(|s| sanitize_bounded(s, 128)).filter(|s| !s.is_empty());
            let status = parse_mcp_status(obj.get("status").unwrap_or(&Value::Null));
            out.push(McpServer { name: sanitize_bounded(name, 128), title, status });
        }
    } else if let Some(map) = data.as_object() {
        for (name, val) in map.iter().take(MAX_MCP_SERVERS) {
            if name.is_empty() {
                continue;
            }
            let status = parse_mcp_status(val);
            out.push(McpServer { name: sanitize_bounded(name, 128), title: None, status });
        }
    } else {
        return Err("Unexpected MCP response format.".to_owned());
    }
    out.sort_by_key(|a| a.display_name().to_ascii_lowercase());
    Ok(out)
}

fn parse_mcp_status(val: &Value) -> McpStatus {
    if let Some(s) = val.as_str() {
        return map_mcp_status_str(s, String::new());
    }
    let Some(obj) = val.as_object() else {
        return McpStatus::Other("unknown".to_owned());
    };
    let kind = obj.get("status").and_then(Value::as_str).unwrap_or("unknown");
    let error = obj.get("error").and_then(Value::as_str).map(|s| sanitize_bounded(s, 240)).unwrap_or_default();
    map_mcp_status_str(kind, error)
}

fn map_mcp_status_str(kind: &str, error: String) -> McpStatus {
    match kind {
        "connected" => McpStatus::Connected,
        "pending" => McpStatus::Pending,
        "disabled" => McpStatus::Disabled,
        "failed" => McpStatus::Failed(error),
        "needs_auth" | "needs_client_registration" => McpStatus::NeedsAuth(error),
        other => McpStatus::Other(sanitize_bounded(other, 48)),
    }
}

/// Parses a `todos` JSON array (`[{content, status}]`). Returns `Some(vec![])` for an empty array
/// so an empty completed `todowrite` clears the list.
pub fn parse_todos(val: &Value) -> Option<Vec<TodoItem>> {
    let arr = val.as_array()?;
    let mut out = Vec::with_capacity(arr.len().min(MAX_TODOS));
    for item in arr.iter().take(MAX_TODOS) {
        let Some(obj) = item.as_object() else { continue };
        let Some(content) = obj
            .get("content")
            .or_else(|| obj.get("title"))
            .and_then(Value::as_str)
            .map(|s| sanitize_bounded(s, 512))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let status = match obj.get("status").and_then(Value::as_str).unwrap_or("pending") {
            "in_progress" => TodoStatus::InProgress,
            "completed" => TodoStatus::Completed,
            "cancelled" | "canceled" => TodoStatus::Cancelled,
            _ => TodoStatus::Pending,
        };
        out.push(TodoItem { content, status });
    }
    Some(out)
}

/// Parses `GET /api/session/{id}/diff` `{data: [{file, patch, additions, deletions, status, more?}]}`.
pub fn parse_session_diff(body: &Value) -> Result<Vec<FileDiffItem>, String> {
    let Some(arr) = body.get("data").and_then(Value::as_array).or_else(|| body.as_array()) else {
        return Err("Unexpected diff response format.".to_owned());
    };
    let mut out = Vec::with_capacity(arr.len().min(MAX_DIFF_FILES));
    for item in arr.iter().take(MAX_DIFF_FILES) {
        let Some(obj) = item.as_object() else { continue };
        let Some(file) = obj.get("file").or_else(|| obj.get("path")).and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            continue;
        };
        let raw_patch = obj.get("patch").and_then(Value::as_str).unwrap_or("");
        let (patch, truncated_locally) = if raw_patch.len() > MAX_PATCH_BYTES {
            let mut end = MAX_PATCH_BYTES;
            while end > 0 && !raw_patch.is_char_boundary(end) {
                end -= 1;
            }
            (raw_patch[..end].to_owned(), true)
        } else {
            (raw_patch.to_owned(), false)
        };
        let additions = json_u64(obj.get("additions")).unwrap_or(0) as usize;
        let deletions = json_u64(obj.get("deletions")).unwrap_or(0) as usize;
        let status = match obj.get("status").and_then(Value::as_str) {
            Some("added") => FileDiffStatus::Added,
            Some("deleted") => FileDiffStatus::Deleted,
            _ => FileDiffStatus::Modified,
        };
        let more = obj.get("more").and_then(Value::as_bool).unwrap_or(false) || truncated_locally;
        out.push(FileDiffItem { file: file.to_owned(), patch, additions, deletions, status, more });
    }
    Ok(out)
}

/// Extracts child `(session_id, cost_nanos)` pairs and optional `cursor.next` from
/// `GET /api/session?parentID=...`.
pub fn parse_children_costs(body: &Value, expected_parent: &str) -> (Vec<(String, Option<u64>)>, Option<String>) {
    let Some(arr) = body.get("data").and_then(Value::as_array).or_else(|| body.as_array()) else {
        return (Vec::new(), None);
    };
    let mut rows = Vec::new();
    for item in arr.iter().take(MAX_CHILDREN_PER_PAGE) {
        let Some(obj) = item.as_object() else { continue };
        let Some(id) = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 512) else {
            continue;
        };
        if obj.get("parentID").and_then(Value::as_str) != Some(expected_parent) {
            continue;
        }
        let cost = obj.get("cost").and_then(parse_cost_nanos);
        rows.push((id.to_owned(), cost));
    }
    let next_cursor = body
        .get("cursor")
        .and_then(|c| c.get("next"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (rows, next_cursor)
}

// ---- PanelTracker (owned by session::Chat) --------------------------------------------------

/// Actions emitted by [`PanelTracker`] for `session::Chat` to schedule as HTTP / Magic Context calls.
#[derive(Default)]
pub(crate) struct PanelActions {
    pub fetch_mcp: bool,
    pub fetch_diff: bool,
    pub fetch_children: Vec<(String, Option<String>)>,
    pub fetch_magic_sidebar: Option<u64>,
    pub fetch_magic_detail: Option<u64>,
}

#[derive(Default)]
pub(crate) struct PanelTracker {
    folder_key: String,
    model_limits: HashMap<(String, String), u64>,
    root_cost_nanos: u64,
    descendant_costs: HashMap<String, u64>,
    descendant_total: u128,
    expired_count: usize,
    children_pages_loaded: HashMap<String, usize>,
    revert_message_id: Option<String>,

    context: ContextUsage,
    mcp: McpLoadState,
    todos: Vec<TodoItem>,
    diff: DiffLoadState,
    magic_sidebar: MagicContextSidebarState,
    magic_detail: MagicContextDetailState,

    mcp_refresh_at: Option<Instant>,
    diff_refresh_at: Option<Instant>,
    magic_refresh_at: Option<Instant>,
    magic_sidebar_in_flight: bool,
    magic_detail_in_flight: bool,
    magic_next_seq: u64,
    magic_sidebar_latest_seq: u64,
    magic_sidebar_applied_seq: u64,
    magic_detail_latest_seq: u64,
    magic_detail_applied_seq: u64,
}

impl PanelTracker {
    pub fn new(folder: &Path) -> Self {
        Self { folder_key: project_directory_key(&folder.to_string_lossy()), ..Self::default() }
    }

    fn alloc_magic_sidebar_seq(&mut self) -> u64 {
        self.magic_next_seq = self.magic_next_seq.saturating_add(1).max(1);
        let seq = self.magic_next_seq;
        self.magic_sidebar_latest_seq = seq;
        self.magic_sidebar_in_flight = true;
        seq
    }

    fn alloc_magic_detail_seq(&mut self) -> u64 {
        self.magic_next_seq = self.magic_next_seq.saturating_add(1).max(1);
        let seq = self.magic_next_seq;
        self.magic_detail_latest_seq = seq;
        self.magic_detail_in_flight = true;
        seq
    }

    pub fn on_connected(&mut self) -> PanelActions {
        self.mcp_refresh_at = None;
        self.diff_refresh_at = None;
        self.magic_refresh_at = None;
        self.magic_sidebar_in_flight = false;
        self.magic_detail_in_flight = false;
        self.children_pages_loaded.clear();
        PanelActions { fetch_mcp: true, ..PanelActions::default() }
    }

    pub fn on_session_sync(&mut self) -> PanelActions {
        if matches!(self.diff, DiffLoadState::Idle) {
            self.diff = DiffLoadState::Loading;
        }
        let fetch_magic_sidebar = (!self.magic_sidebar_in_flight).then(|| self.alloc_magic_sidebar_seq());
        PanelActions { fetch_diff: true, fetch_magic_sidebar, ..PanelActions::default() }
    }

    pub fn on_disconnected(&mut self) {
        self.mcp_refresh_at = None;
        self.diff_refresh_at = None;
        self.magic_refresh_at = None;
        self.magic_sidebar_in_flight = false;
        self.magic_detail_in_flight = false;
    }

    pub fn on_session_created(&mut self) -> PanelActions {
        self.diff = DiffLoadState::Idle;
        let seq = self.alloc_magic_sidebar_seq();
        PanelActions { fetch_magic_sidebar: Some(seq), ..PanelActions::default() }
    }

    pub fn apply_models_body(&mut self, body: &Value, conv: &Conversation, current_model: Option<&ModelRef>) {
        let parsed = parse_model_limits(body);
        if !parsed.is_empty() {
            self.model_limits = parsed;
            self.recompute_from_conversation(conv, current_model);
        }
    }

    pub fn apply_session_info(&mut self, body: &Value, conv: &Conversation, current_model: Option<&ModelRef>) {
        let data = body.get("data").filter(|v| v.is_object()).unwrap_or(body);
        let Some(obj) = data.as_object() else { return };
        if let Some(cost) = obj.get("cost").and_then(parse_cost_nanos) {
            self.root_cost_nanos = cost;
        }
        self.revert_message_id = obj
            .get("revert")
            .and_then(|r| r.get("messageID"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        self.recompute_from_conversation(conv, current_model);
    }

    pub fn apply_children_page(&mut self, parent: &str, body: &Value) -> PanelActions {
        let (rows, next_cursor) = parse_children_costs(body, parent);
        let mut actions = PanelActions::default();
        for (cid, cost) in rows {
            self.register_child(&cid, cost);
        }
        if let Some(cursor) = next_cursor
            && self.children_pages_loaded.get(parent).copied().unwrap_or(0) < MAX_CHILD_PAGES
        {
            *self.children_pages_loaded.entry(parent.into()).or_default() += 1;
            actions.fetch_children.push((parent.to_owned(), Some(cursor)));
        }
        self.sync_costs();
        actions
    }

    pub fn forget_child(&mut self, id: &str) {
        // Costs belong to the whole tree, including rows no longer in memory.
        self.children_pages_loaded.remove(id);
    }

    // The contribution stays in descendant_total. Once the recent eviction
    // window expires we can no longer deduplicate this session on rediscovery.
    pub fn expire_child(&mut self, id: &str) {
        if self.descendant_costs.remove(id).is_some() {
            self.expired_count = self.expired_count.saturating_add(1);
        }
    }

    pub fn register_child(&mut self, child_id: &str, cost: Option<u64>) {
        if child_id.is_empty() {
            return;
        }
        // Session costs are cumulative. Replace the last contribution on
        // rediscovery, preserving it when a page omits the cost field.
        let previous = self.descendant_costs.entry(child_id.to_owned()).or_default();
        if let Some(cost) = cost {
            self.descendant_total = self.descendant_total - u128::from(*previous) + u128::from(cost);
            *previous = cost;
        }
        self.sync_costs();
    }

    pub fn apply_mcp_reply(&mut self, result: Result<&Value, &str>) {
        match result {
            Ok(body) => match parse_mcp_servers(body) {
                Ok(servers) => self.mcp = McpLoadState::Ready(servers),
                Err(why) => self.mcp = McpLoadState::Error(why),
            },
            Err(why) => self.mcp = McpLoadState::Error(why.to_owned()),
        }
    }

    pub fn apply_diff_reply(&mut self, result: Result<&Value, &str>) {
        match result {
            Ok(body) => match parse_session_diff(body) {
                Ok(files) => self.diff = DiffLoadState::Ready(files),
                Err(why) => self.diff = DiffLoadState::Error(why),
            },
            Err(why) => self.diff = DiffLoadState::Error(why.to_owned()),
        }
    }

    pub fn apply_magic_reply(&mut self, seq: u64, reply: MagicContextReply) {
        match reply {
            MagicContextReply::Sidebar(outcome) => {
                if seq >= self.magic_sidebar_latest_seq {
                    self.magic_sidebar_in_flight = false;
                }
                if seq == 0 || seq <= self.magic_sidebar_applied_seq {
                    return;
                }
                self.magic_sidebar_applied_seq = seq;
                self.magic_sidebar = match outcome {
                    SidebarOutcome::NotPresent => MagicContextSidebarState::Hidden,
                    SidebarOutcome::Unavailable(reason) => MagicContextSidebarState::Unavailable(reason),
                    SidebarOutcome::Ready(snap) => MagicContextSidebarState::Ready(snap),
                };
            }
            MagicContextReply::StatusDetail(outcome) => {
                if seq >= self.magic_detail_latest_seq {
                    self.magic_detail_in_flight = false;
                }
                if seq == 0 || seq <= self.magic_detail_applied_seq {
                    return;
                }
                self.magic_detail_applied_seq = seq;
                self.magic_detail = match outcome {
                    DetailOutcome::NotPresent => MagicContextDetailState::Unavailable {
                        reason: UnavailableReason::RpcError(
                            "Magic Context plugin is not running for this directory.".into(),
                        ),
                        server_version: None,
                    },
                    DetailOutcome::Unavailable { reason, server_version } => {
                        MagicContextDetailState::Unavailable { reason, server_version }
                    }
                    DetailOutcome::Ready(detail) => MagicContextDetailState::Ready(detail),
                };
            }
            MagicContextReply::Dropped { detail: false } => {
                if seq >= self.magic_sidebar_latest_seq {
                    self.magic_sidebar_in_flight = false;
                }
            }
            MagicContextReply::Dropped { detail: true } => {
                if seq >= self.magic_detail_latest_seq {
                    self.magic_detail_in_flight = false;
                    if self.magic_detail == MagicContextDetailState::Loading {
                        self.magic_detail = MagicContextDetailState::Unavailable {
                            reason: UnavailableReason::RpcError("Magic Context worker busy — try Refresh.".into()),
                            server_version: None,
                        };
                    }
                }
            }
        }
    }

    /// Handles SSE events relevant to the side panels (usage, MCP, revert, diff invalidation, Magic Context).
    pub fn on_event(
        &mut self,
        now: Instant,
        ev_type: &str,
        event: &Value,
        root_session: Option<&str>,
        conv: &Conversation,
        current_model: Option<&ModelRef>,
    ) {
        let data = event.get("data").unwrap_or(&Value::Null);
        match ev_type {
            "session.usage.updated" => {
                let Some(sid) = data.get("sessionID").and_then(Value::as_str) else { return };
                if let Some(cost) = data.get("cost").and_then(parse_cost_nanos) {
                    if root_session == Some(sid) {
                        self.root_cost_nanos = cost;
                        self.sync_costs();
                    } else if self.descendant_costs.contains_key(sid) {
                        self.register_child(sid, Some(cost));
                    }
                }
            }
            "mcp.status.changed" => {
                if self.location_matches(event.get("location").or_else(|| data.get("location"))) {
                    self.schedule_mcp_refresh(now);
                }
            }
            "session.step.ended" => {
                if root_session.is_some() && data.get("sessionID").and_then(Value::as_str) == root_session {
                    self.recompute_from_conversation(conv, current_model);
                    self.schedule_diff_refresh(now);
                    self.schedule_magic_refresh(now);
                }
            }
            "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
                if root_session.is_some() && data.get("sessionID").and_then(Value::as_str) == root_session {
                    self.recompute_from_conversation(conv, current_model);
                    self.schedule_diff_refresh(now);
                    self.schedule_magic_refresh(now);
                }
            }
            "session.tool.success" => {
                if root_session.is_some() && data.get("sessionID").and_then(Value::as_str) == root_session {
                    self.recompute_from_conversation(conv, current_model);
                    if data
                        .get("metadata")
                        .and_then(|m| m.get("files"))
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty())
                    {
                        self.schedule_diff_refresh(now);
                    }
                }
            }
            "session.compacted" | "session.compaction.completed" | "session.compaction.ended" => {
                if root_session.is_some() && data.get("sessionID").and_then(Value::as_str) == root_session {
                    self.recompute_from_conversation(conv, current_model);
                    self.schedule_magic_refresh(now);
                }
            }
            "session.revert.staged" => {
                if root_session.is_some() && data.get("sessionID").and_then(Value::as_str) == root_session {
                    self.revert_message_id = data
                        .get("revert")
                        .and_then(|r| r.get("messageID"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    self.recompute_from_conversation(conv, current_model);
                    self.schedule_diff_refresh(now);
                }
            }
            "session.revert.cleared" | "session.revert.committed"
                if root_session.is_some() && data.get("sessionID").and_then(Value::as_str) == root_session =>
            {
                self.revert_message_id = None;
                self.recompute_from_conversation(conv, current_model);
                self.schedule_diff_refresh(now);
            }
            _ => {}
        }
    }

    pub fn request_magic_detail(&mut self) -> u64 {
        self.magic_detail = MagicContextDetailState::Loading;
        self.alloc_magic_detail_seq()
    }

    pub fn request_magic_sidebar(&mut self) -> u64 {
        self.alloc_magic_sidebar_seq()
    }

    pub fn on_tick(&mut self, now: Instant, has_session: bool) -> PanelActions {
        let mut actions = PanelActions::default();
        if self.mcp_refresh_at.is_some_and(|at| now >= at) {
            self.mcp_refresh_at = None;
            actions.fetch_mcp = true;
        }
        if self.diff_refresh_at.is_some_and(|at| now >= at) {
            self.diff_refresh_at = None;
            if has_session {
                actions.fetch_diff = true;
            }
        }
        if self.magic_refresh_at.is_some_and(|at| now >= at) {
            self.magic_refresh_at = None;
            if has_session && !self.magic_sidebar_in_flight {
                actions.fetch_magic_sidebar = Some(self.alloc_magic_sidebar_seq());
            }
        }
        actions
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        [self.mcp_refresh_at, self.diff_refresh_at, self.magic_refresh_at].into_iter().flatten().min()
    }

    /// Recomputes Context occupancy and To-dos in a single chronological pass over `conv`,
    /// honouring both the last completed compaction boundary and the staged revert boundary.
    pub fn recompute_from_conversation(&mut self, conv: &Conversation, current_model: Option<&ModelRef>) {
        let revert_id = self.revert_message_id.as_deref();
        let mut last_step: Option<(TokenBreakdown, Option<ModelRef>)> = None;
        let mut compacted_waiting = false;
        let mut latest_todos: Option<Vec<TodoItem>> = None;
        let mut step_cost_sum: u64 = 0;

        for msg in conv.messages() {
            if let MessageBody::Assistant(a) = &msg.body
                && let Some(c) = a.cost_nanos
            {
                step_cost_sum = step_cost_sum.saturating_add(c);
            }
            if revert_id == Some(msg.id.as_str()) {
                break;
            }
            match &msg.body {
                MessageBody::Compaction { completed: true, .. } => {
                    last_step = None;
                    compacted_waiting = true;
                }
                MessageBody::Assistant(a) => {
                    if let Some(tokens) = a.tokens
                        && tokens.total() > 0
                    {
                        last_step = Some((tokens, a.model.clone()));
                        compacted_waiting = false;
                    }
                    for part in &a.parts {
                        let AssistantPartKind::Tool(tool) = &part.kind else { continue };
                        if !is_todowrite_name(&tool.raw_name) {
                            continue;
                        }
                        if tool.status != WireToolStatus::Completed || tool.metadata_error {
                            continue;
                        }
                        if let Some(todos) = &tool.metadata_todos {
                            latest_todos = Some(todos.clone());
                        } else if let Some(todos) =
                            tool.input.as_ref().and_then(|v| v.get("todos")).and_then(parse_todos)
                        {
                            latest_todos = Some(todos);
                        }
                    }
                }
                _ => {}
            }
        }

        let (tokens, step_breakdown, step_model) = match last_step {
            Some((breakdown, model)) => (Some(breakdown.total()), Some(breakdown), model),
            None => (None, None, None),
        };
        let lookup_model = step_model.as_ref().or(current_model);
        let limit = lookup_model
            .and_then(|m| self.model_limits.get(&(m.provider.clone(), m.id.clone())).copied())
            .filter(|&n| n > 0);
        let percent = match (tokens, limit) {
            (Some(tok), Some(lim)) if lim > 0 => {
                Some(((tok as f64 / lim as f64) * 100.0).round().clamp(0.0, 999.0) as u32)
            }
            _ => None,
        };

        self.context.tokens = tokens;
        self.context.limit = limit;
        self.context.percent = percent;
        self.context.step_breakdown = step_breakdown;
        self.context.step_model = step_model;
        self.context.compacted_waiting = compacted_waiting;
        self.todos = latest_todos.unwrap_or_default();
        self.root_cost_nanos = self.root_cost_nanos.max(step_cost_sum);
        self.sync_costs();
    }

    pub fn snapshot(&self) -> PanelSnapshot {
        PanelSnapshot {
            shells: vec![],
            workers: vec![],
            children: Default::default(),
            flows: Default::default(),
            viewing: None,
            child_error: false,
            context: self.context.clone(),
            mcp: self.mcp.clone(),
            todos: self.todos.clone(),
            diff: self.diff.clone(),
            magic_sidebar: self.magic_sidebar.clone(),
            magic_detail: self.magic_detail.clone(),
        }
    }

    fn sync_costs(&mut self) {
        let desc_sum: u64 = u64::try_from(self.descendant_total).unwrap_or(u64::MAX);
        self.context.root_cost_nanos = self.root_cost_nanos;
        self.context.descendant_cost_nanos = desc_sum;
        self.context.descendant_count = self.expired_count.saturating_add(self.descendant_costs.len());
        self.context.total_cost_nanos = self.root_cost_nanos.saturating_add(desc_sum);
    }

    fn location_matches(&self, location: Option<&Value>) -> bool {
        let Some(dir) = location.and_then(|l| l.get("directory")).and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            return true;
        };
        project_directory_key(dir) == self.folder_key
    }

    fn schedule_mcp_refresh(&mut self, now: Instant) {
        if self.mcp_refresh_at.is_none() {
            self.mcp_refresh_at = Some(now + MCP_DEBOUNCE);
        }
    }

    fn schedule_diff_refresh(&mut self, now: Instant) {
        if self.diff_refresh_at.is_none() {
            self.diff_refresh_at = Some(now + DIFF_DEBOUNCE);
        }
    }

    fn schedule_magic_refresh(&mut self, now: Instant) {
        if self.magic_refresh_at.is_none() {
            self.magic_refresh_at = Some(now + MAGIC_DEBOUNCE);
        }
    }
}

fn is_todowrite_name(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "todowrite" | "todo_write")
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
}

impl Child {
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
