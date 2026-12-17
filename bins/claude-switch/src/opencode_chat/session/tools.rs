//! OpenCode tool projection: name mapping for Switch's icons and verbs, unified diff hunks,
//! bounded output, and Code Mode (`execute`/`codemode`) inner-call unpacking.

use std::collections::{BTreeMap, BTreeSet};

use claude_switch_core::transcript::{Hunk, Item, ItemKind, Patch, ToolCard, ToolState};
use serde_json::Value;

/// Maximum displayed tool output per call (256 KiB, per docs/OPENCODE-CHAT-PLAN.md §7).
pub(super) const MAX_TOOL_OUTPUT_BYTES: usize = 256 * 1024;
/// Maximum retained bytes for a tool call's parsed `input` JSON value.
pub(super) const MAX_TOOL_INPUT_BYTES: usize = 256 * 1024;
/// Maximum retained bytes per Code Mode inner call's parsed `input` JSON value.
const MAX_INNER_INPUT_BYTES: usize = 16 * 1024;
/// Maximum retained bytes per Code Mode inner call's output/error text.
const MAX_INNER_OUTPUT_BYTES: usize = 32 * 1024;
/// Maximum combined retained bytes across all inner calls of a single tool part.
const MAX_INNER_CALLS_TOTAL_BYTES: usize = 1024 * 1024;
/// Maximum combined retained bytes across all file patches of a single tool part.
const MAX_FILES_TOTAL_BYTES: usize = 1024 * 1024;
const MAX_JSON_DEPTH: usize = 16;
const TRUNCATED_SUFFIX: &str = "\n… (output truncated at 256 KiB)";
const INNER_TRUNCATED_SUFFIX: &str = "\n… (output truncated)";

/// Maximum lines kept across hunks of one edit patch (matches `crates/core/src/transcript/chat.rs`).
const MAX_PATCH_LINES: usize = 60;
const MAX_PREVIEW_LINES: usize = 10;
const MAX_LINE_CHARS: usize = 240;
const MAX_PATH_BYTES: usize = 4096;
const MAX_SUMMARY_CHARS: usize = 320;
const MAX_COMMAND_CHARS: usize = 8192;
const MAX_INNER_CALLS_RAW: usize = 512;
const COMPACT_THRESHOLD: usize = 10;
/// Maximum number of emitted rows per top-level tool part (must stay below reducer's block stride).
pub(super) const MAX_TOOL_ROWS: usize = 48;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InnerCall {
    pub child: Option<String>,
    pub tool: String,
    pub status: String,
    pub input: Option<Value>,
    pub output: String,
    /// When this call was first seen running in a live progress of a call already followed
    /// (that progress's `created`); `None` when no reliable start is known.
    pub started: Option<i64>,
}

impl InnerCall {
    pub(super) fn approx_bytes(&self) -> usize {
        self.child.as_ref().map_or(0, String::len)
            + self.tool.len()
            + self.status.len()
            + self.input.as_ref().map_or(0, json_approx_bytes)
            + self.output.len()
            + 64
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FilePatch {
    pub file: String,
    pub patch: String,
    pub additions: Option<usize>,
    pub deletions: Option<usize>,
}

/// Wire-level state of one tool call inside an assistant message.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ToolPart {
    pub id: String,
    pub raw_name: String,
    pub child: Option<String>,
    /// Partial JSON text streamed before `session.tool.called`.
    pub input_text: String,
    pub input: Option<Value>,
    pub output: String,
    pub error: Option<String>,
    pub status: WireToolStatus,
    pub metadata_error: bool,
    pub files: Vec<FilePatch>,
    pub inner_calls: Vec<InnerCall>,
    pub metadata_todos: Option<Vec<crate::opencode_chat::panels::TodoItem>>,
    pub created_ms: Option<i64>,
    pub ran_ms: Option<i64>,
    pub completed_ms: Option<i64>,
    /// A shell call's final `metadata.status` and `exit`: "running" when the call returned and
    /// left its shell running in the background, an exit code when the shell ended with it.
    pub shell_status: Option<String>,
    pub shell_exit: Option<i64>,
    /// The shell this call runs (`metadata.shellID` of its progress).
    pub shell_id: Option<String>,
    /// View only: the turn ended and this call's own shell had exited, so the working line and
    /// the Shells tab no longer count it as running. Its status waits for the history's word.
    pub shell_gone: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WireToolStatus {
    #[default]
    Streaming,
    Running,
    Completed,
    Error,
}

impl ToolPart {
    pub(super) fn new(id: String, raw_name: String, created_ms: Option<i64>) -> Self {
        Self { id, raw_name, created_ms, ..Self::default() }
    }

    /// Stores a bounded copy of a tool call's `input` JSON so resident memory stays within budget.
    pub(super) fn set_input(&mut self, value: &Value) {
        if !value.is_null() {
            self.input = Some(bound_json_value(value, MAX_TOOL_INPUT_BYTES));
        }
    }

    pub(super) fn is_codemode(&self) -> bool {
        is_codemode_name(&self.raw_name)
    }

    /// The call has its final state (`completed` or `error`); OpenCode never moves it back.
    pub(super) fn is_settled(&self) -> bool {
        matches!(self.status, WireToolStatus::Completed | WireToolStatus::Error)
    }

    /// A settled shell call (not a script) whose own end says its shell ended with it: OpenCode
    /// gives the exit code, or a final status other than "running" (a shell moved to the
    /// background). `Some(true)` when it failed.
    pub(super) fn shell_ended(&self) -> Option<bool> {
        if !self.is_settled() || self.is_codemode() {
            return None;
        }
        let ended = self.shell_exit.is_some() || self.shell_status.as_deref().is_some_and(|s| s != "running");
        let failed =
            self.status == WireToolStatus::Error || self.metadata_error || self.shell_exit.is_some_and(|e| e != 0);
        ended.then_some(failed)
    }

    pub(super) fn duration_ms(&self) -> Option<u64> {
        let end = self.completed_ms?;
        let start = self.ran_ms.or(self.created_ms)?;
        u64::try_from(end.saturating_sub(start)).ok()
    }

    /// Merge metadata from a progress, terminal, or snapshot frame.
    /// Does NOT clear existing `inner_calls` or `files` when omitted (the first Code Mode
    /// progress frames carry only `{"background": true}`). `seen_at` is when a call new to the
    /// list started running, when that is known (see [`carry_inner_starts`]).
    pub(super) fn apply_metadata(&mut self, metadata: Option<&Value>, seen_at: Option<i64>) {
        let Some(meta) = metadata.and_then(Value::as_object) else { return };
        if let Some(id) = meta.get("sessionID").and_then(Value::as_str).filter(|id| id.len() <= 512) {
            self.child = Some(id.into());
        }
        if let Some(err) = meta.get("error").and_then(Value::as_bool) {
            self.metadata_error = err;
        }
        if let Some(status) = meta.get("status").and_then(Value::as_str).filter(|s| s.len() <= 32) {
            self.shell_status = Some(status.to_owned());
        }
        if let Some(exit) = meta.get("exit").and_then(Value::as_i64) {
            self.shell_exit = Some(exit);
        }
        if let Some(id) = meta.get("shellID").and_then(Value::as_str).filter(|s| s.len() <= 128) {
            self.shell_id = Some(id.to_owned());
        }
        if let Some(calls) = meta.get("toolCalls").and_then(Value::as_array) {
            let mut calls = parse_inner_calls(calls);
            carry_inner_starts(&mut calls, &self.inner_calls, seen_at);
            self.inner_calls = calls;
        }
        if let Some(files) = meta.get("files").and_then(Value::as_array) {
            let parsed = parse_file_patches(files);
            if !parsed.is_empty() {
                self.files = parsed;
            }
        }
        if let Some(todos_val) = meta.get("todos")
            && let Some(todos) = crate::opencode_chat::panels::parse_todos(todos_val)
        {
            self.metadata_todos = Some(todos);
        }
    }

    /// Parse a tool part from a `GET /api/session/{id}/message` snapshot's `content[]` entry.
    pub(super) fn from_snapshot(part: &Value) -> Option<Self> {
        let id = part.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
        let raw_name = part.get("name").and_then(Value::as_str).unwrap_or("tool").to_owned();
        let mut tool = Self::new(id, raw_name, None);
        if let Some(time) = part.get("time").and_then(Value::as_object) {
            tool.created_ms = time.get("created").and_then(Value::as_i64);
            tool.ran_ms = time.get("ran").and_then(Value::as_i64);
            tool.completed_ms = time.get("completed").and_then(Value::as_i64);
        }
        let Some(state) = part.get("state").and_then(Value::as_object) else {
            return Some(tool);
        };
        tool.status = match state.get("status").and_then(Value::as_str) {
            Some("streaming") => WireToolStatus::Streaming,
            Some("running") => WireToolStatus::Running,
            Some("completed") => WireToolStatus::Completed,
            Some("error") => WireToolStatus::Error,
            _ => WireToolStatus::Running,
        };
        if let Some(input) = state.get("input") {
            if let Some(s) = input.as_str() {
                tool.input_text = truncate_bytes(s, MAX_COMMAND_CHARS);
                if let Ok(parsed) = serde_json::from_str::<Value>(s)
                    && parsed.is_object()
                {
                    tool.set_input(&parsed);
                }
            } else if !input.is_null() {
                tool.set_input(input);
            }
        }
        if let Some(content) = state.get("content") {
            let text = extract_content_text(content);
            if !text.is_empty() {
                tool.output = truncate_output(&text);
            }
        }
        if let Some(err) = state.get("error") {
            tool.error = extract_error_text(err).map(|e| truncate_output(&e));
        }
        tool.apply_metadata(state.get("metadata"), None);
        Some(tool)
    }

    pub(super) fn approx_bytes(&self) -> usize {
        self.id.len()
            + self.raw_name.len()
            + self.input_text.len()
            + self.input.as_ref().map_or(0, json_approx_bytes)
            + self.output.len()
            + self.error.as_ref().map_or(0, String::len)
            + self.files.iter().map(|f| f.file.len() + f.patch.len() + 48).sum::<usize>()
            + self.inner_calls.iter().map(InnerCall::approx_bytes).sum::<usize>()
            + 128
    }

    /// Project this wire tool call into one or more Switch `Item`s (1 row for normal tools,
    /// 1 "Script" row + unpacked inner call rows for `execute`/`codemode`).
    pub(super) fn project(&self, timestamp: Option<String>) -> Vec<Item> {
        if self.is_codemode() { self.project_codemode(timestamp) } else { vec![self.project_direct(timestamp)] }
    }

    fn effective_state(&self) -> ToolState {
        match self.status {
            WireToolStatus::Streaming | WireToolStatus::Running => ToolState::Running,
            WireToolStatus::Error => ToolState::Failed,
            WireToolStatus::Completed => {
                let inner_failed =
                    self.inner_calls.iter().any(|c| matches!(c.status.as_str(), "error" | "interrupted"));
                if self.metadata_error || inner_failed { ToolState::Failed } else { ToolState::Ok }
            }
        }
    }

    fn project_direct(&self, timestamp: Option<String>) -> Item {
        let state = self.effective_state();
        let input = self.input.as_ref();
        let mapped = map_tool_name(&self.raw_name, input);
        let output = combine_output(&self.output, self.error.as_deref());
        let (summary, file_path, card) = build_tool_view(&mapped, input, &self.input_text, &output, state, &self.files);
        Item {
            timestamp,
            kind: ItemKind::Tool {
                id: self.id.clone(),
                name: mapped,
                summary,
                file_path,
                state,
                duration_ms: self.duration_ms(),
                pictures: Vec::new(),
                subagent: self.child.clone(),
                card,
                denial: None,
            },
        }
    }

    fn project_codemode(&self, timestamp: Option<String>) -> Vec<Item> {
        let state = self.effective_state();
        let code = self.input.as_ref().and_then(|v| v.get("code").and_then(Value::as_str)).unwrap_or(&self.input_text);
        let code_bounded = truncate_bytes(code, MAX_COMMAND_CHARS);
        let summary = first_non_empty_line(&code_bounded)
            .map(|l| short_chars(l, MAX_SUMMARY_CHARS))
            .unwrap_or_else(|| "Code Mode script".to_owned());
        let output = combine_output(&self.output, self.error.as_deref());
        let result = output_lines(&output);
        let card = Some(ToolCard::Shell {
            command: if code_bounded.is_empty() { "Code Mode script".to_owned() } else { code_bounded },
            result,
        });

        let mut rows = Vec::with_capacity(1 + self.inner_calls.len().min(COMPACT_THRESHOLD + 4));
        rows.push(Item {
            timestamp: timestamp.clone(),
            kind: ItemKind::Tool {
                id: self.id.clone(),
                name: "Script".to_owned(),
                summary,
                file_path: None,
                state,
                duration_ms: self.duration_ms(),
                pictures: Vec::new(),
                subagent: None,
                card,
                denial: None,
            },
        });

        let projected_inner = self.project_inner_calls(&timestamp);
        rows.extend(projected_inner.into_iter().take(MAX_TOOL_ROWS - 1));
        rows
    }

    fn project_inner_calls(&self, timestamp: &Option<String>) -> Vec<Item> {
        if self.inner_calls.is_empty() {
            return Vec::new();
        }
        let duration = self.duration_ms();
        let mut raw_entries: Vec<InnerRow> = self
            .inner_calls
            .iter()
            .enumerate()
            .map(|(idx, call)| {
                // A settled script settles its calls: its last `toolCalls` list can still hold
                // a call as "running" (the list was taken before that call's own end), and
                // OpenCode counts it as done. The Shells panel reads them the same way.
                let state = match (call.status.as_str(), self.status) {
                    ("error" | "interrupted", _) => ToolState::Failed,
                    ("completed", _) => ToolState::Ok,
                    (_, WireToolStatus::Error) => ToolState::Failed,
                    (_, WireToolStatus::Completed) => ToolState::Ok,
                    _ => ToolState::Running,
                };
                let input = call.input.as_ref();
                let mapped = map_tool_name(&call.tool, input);
                let matching_files = matching_files_for_inner(&mapped, input, &self.files);
                let (summary, file_path, card) =
                    build_tool_view(&mapped, input, "", &call.output, state, &matching_files);
                InnerRow {
                    child: call.child.clone(),
                    id: format!("{}:{idx}", self.id),
                    name: mapped,
                    summary,
                    file_path,
                    state,
                    card,
                    count: 1,
                }
            })
            .collect();

        if raw_entries.len() > COMPACT_THRESHOLD {
            raw_entries = compact_inner_rows(raw_entries, &self.id);
        }

        raw_entries
            .into_iter()
            .map(|r| {
                let summary = if r.count > 1 {
                    if r.summary.is_empty() {
                        format!("×{}", r.count)
                    } else {
                        format!("{} (×{})", r.summary, r.count)
                    }
                } else {
                    r.summary
                };
                Item {
                    timestamp: timestamp.clone(),
                    kind: ItemKind::Tool {
                        id: r.id,
                        name: r.name,
                        summary,
                        file_path: if r.count > 1 { None } else { r.file_path },
                        state: r.state,
                        duration_ms: duration,
                        pictures: Vec::new(),
                        subagent: r.child,
                        card: r.card,
                        denial: None,
                    },
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug)]
struct InnerRow {
    child: Option<String>,
    id: String,
    name: String,
    summary: String,
    file_path: Option<String>,
    state: ToolState,
    card: Option<ToolCard>,
    count: usize,
}

/// Above 10 inner calls: collapse consecutive equal completed calls, and if still above 10,
/// keep every failed and running call visible while summarizing excess completed calls by tool
/// name with counts.
fn compact_inner_rows(rows: Vec<InnerRow>, parent_id: &str) -> Vec<InnerRow> {
    // Pass 1: collapse consecutive equal Ok calls (never collapse Running or Failed).
    let mut collapsed: Vec<InnerRow> = Vec::with_capacity(rows.len());
    for row in rows {
        let same_as_prev = row.name != "Agent"
            && row.state == ToolState::Ok
            && collapsed.last().is_some_and(|prev| {
                prev.state == ToolState::Ok
                    && prev.name == row.name
                    && prev.summary == row.summary
                    && prev.file_path == row.file_path
                    && prev.card.is_none()
                    && row.card.is_none()
            });
        if same_as_prev {
            if let Some(prev) = collapsed.last_mut() {
                prev.count += row.count;
            }
        } else {
            collapsed.push(row);
        }
    }
    if collapsed.len() <= COMPACT_THRESHOLD {
        return collapsed;
    }

    // Pass 2: collapse non-adjacent equal Ok calls in first-seen order.
    let mut deduped: Vec<InnerRow> = Vec::with_capacity(collapsed.len());
    let mut ok_index: BTreeMap<(String, String), usize> = BTreeMap::new();
    for row in collapsed {
        if row.name != "Agent" && row.state == ToolState::Ok && row.card.is_none() {
            let key = (row.name.clone(), row.summary.clone());
            if let Some(&pos) = ok_index.get(&key) {
                deduped[pos].count += row.count;
                continue;
            }
            ok_index.insert(key, deduped.len());
        }
        deduped.push(row);
    }
    if deduped.len() <= COMPACT_THRESHOLD {
        return deduped;
    }

    // Pass 3: keep every Failed and Running row unconditionally (up to MAX_TOOL_ROWS - 2),
    // keep the leading Ok rows that fit within COMPACT_THRESHOLD - 1, and roll up the rest into
    // one counted summary row so the list stays compact and readable.
    let special_count = deduped.iter().filter(|r| r.state != ToolState::Ok).count();
    let ok_budget = COMPACT_THRESHOLD.saturating_sub(1).saturating_sub(special_count);
    let mut out = Vec::with_capacity(COMPACT_THRESHOLD.max(special_count + 1));
    let mut ok_kept = 0usize;
    // Inputs already obey MAX_INNER_CALLS_RAW, MAX_PATH_BYTES and the aggregate
    // inner-call byte budget. Move the paths into the projection only once.
    let mut edited_paths = BTreeSet::new();
    let mut other_calls = BTreeMap::<String, usize>::new();
    let mut rolled_total = 0usize;
    let mut rolled_by_tool: BTreeMap<String, usize> = BTreeMap::new();
    for row in deduped {
        if row.name == "Agent" || row.state != ToolState::Ok {
            out.push(row);
        } else if ok_kept < ok_budget {
            ok_kept += 1;
            out.push(row);
        } else {
            rolled_total += row.count;
            if matches!(row.name.as_str(), "Edit" | "Write")
                && let Some(path) = row.file_path
            {
                edited_paths.insert(path);
            } else {
                *other_calls.entry(row.name.clone()).or_default() += row.count;
            }
            *rolled_by_tool.entry(row.name).or_default() += row.count;
        }
    }
    if rolled_total > 0 {
        let breakdown: Vec<String> =
            rolled_by_tool.into_iter().map(|(name, n)| if n > 1 { format!("{name} ×{n}") } else { name }).collect();
        out.push(InnerRow {
            child: None,
            id: format!("{parent_id}:more"),
            name: "Script".to_owned(),
            summary: format!("{rolled_total} more calls ({})", breakdown.join(", ")),
            file_path: None,
            state: ToolState::Ok,
            card: Some(ToolCard::Rollup {
                edited_paths: edited_paths.into_iter().collect(),
                other_calls: other_calls.into_iter().collect(),
            }),
            count: 1,
        });
    }
    out
}

pub(super) fn is_codemode_name(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "execute" | "codemode")
}

/// Map OpenCode tool names to the names `view/ui/rows.rs` recognizes for icons and verbs.
pub(super) fn map_tool_name(raw: &str, input: Option<&Value>) -> String {
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "shell" | "bash" | "powershell" | "terminal" => "Bash".to_owned(),
        "read" | "read_file" | "view" => "Read".to_owned(),
        "edit" | "str_replace" | "patch" | "apply_patch" => "Edit".to_owned(),
        "write" | "write_file" | "create" => "Write".to_owned(),
        "grep" | "search" | "ripgrep" => "Grep".to_owned(),
        "glob" | "list" | "find" | "ls" => "Glob".to_owned(),
        "webfetch" | "web_fetch" | "fetch" => "WebFetch".to_owned(),
        "websearch" | "web_search" => "WebSearch".to_owned(),
        "todowrite" | "todo_write" | "todoread" | "todo" | "task_list" | "taskcreate" | "taskupdate" | "tasks" => {
            "TodoWrite".to_owned()
        }
        "subagent" | "agent" | "task" => "Agent".to_owned(),
        "question" | "ask_user_question" => "AskUserQuestion".to_owned(),
        "execute" | "codemode" => "Script".to_owned(),
        "bun" => match input.and_then(|v| v.get("method").and_then(Value::as_str)).map(str::to_ascii_lowercase) {
            Some(ref m) if matches!(m.as_str(), "shell" | "spawn" | "exec" | "$") => "Bash".to_owned(),
            Some(ref m) if matches!(m.as_str(), "read" | "file") => "Read".to_owned(),
            Some(ref m) if m == "write" => "Write".to_owned(),
            Some(ref m) if m == "fetch" => "WebFetch".to_owned(),
            Some(m) if !m.is_empty() => short_chars(&format!("Bun.{m}"), 120),
            _ => "Bun".to_owned(),
        },
        _ => short_chars(raw, 120),
    }
}

fn build_tool_view(
    mapped: &str,
    input: Option<&Value>,
    raw_input: &str,
    output: &str,
    state: ToolState,
    files: &[FilePatch],
) -> (String, Option<String>, Option<ToolCard>) {
    match mapped {
        "Bash" => {
            let cmd = input
                .and_then(|v| v.get("command").or_else(|| v.get("cmd")).and_then(Value::as_str))
                .unwrap_or(raw_input);
            let cmd_bounded = truncate_bytes(cmd, MAX_COMMAND_CHARS);
            let summary = short_chars(cmd_bounded.trim(), MAX_SUMMARY_CHARS);
            let card = Some(ToolCard::Shell { command: cmd_bounded, result: output_lines(output) });
            (summary, None, card)
        }
        "Read" => {
            let path = extract_path(input);
            let summary = path.clone().unwrap_or_else(|| short_chars(raw_input, MAX_SUMMARY_CHARS));
            let card = shell_output_card(&summary, output);
            (summary, path, card)
        }
        "Edit" | "Write" => {
            let path = extract_path(input)
                .or_else(|| files.first().map(|f| f.file.clone()).filter(|p| p.len() <= MAX_PATH_BYTES));
            let summary = path.clone().unwrap_or_else(|| short_chars(raw_input, MAX_SUMMARY_CHARS));
            let card = build_edit_card(mapped, path.as_deref(), input, state, files);
            (summary, path, card)
        }
        "Grep" => {
            let pattern =
                input.and_then(|v| v.get("pattern").or_else(|| v.get("query")).and_then(Value::as_str)).unwrap_or("");
            let path = extract_path(input);
            let summary = match (pattern.is_empty(), path) {
                (false, Some(p)) => short_chars(&format!("{pattern} in {p}"), MAX_SUMMARY_CHARS),
                (false, None) => short_chars(pattern, MAX_SUMMARY_CHARS),
                (true, Some(p)) => short_chars(&p, MAX_SUMMARY_CHARS),
                (true, None) => short_chars(raw_input, MAX_SUMMARY_CHARS),
            };
            let card = shell_output_card(&summary, output);
            (summary, None, card)
        }
        "Glob" => {
            let pattern =
                input.and_then(|v| v.get("pattern").or_else(|| v.get("glob")).and_then(Value::as_str)).unwrap_or("");
            let path = extract_path(input);
            let summary = match (pattern.is_empty(), path) {
                (false, Some(p)) => short_chars(&format!("{pattern} in {p}"), MAX_SUMMARY_CHARS),
                (false, None) => short_chars(pattern, MAX_SUMMARY_CHARS),
                (true, Some(p)) => short_chars(&p, MAX_SUMMARY_CHARS),
                (true, None) => short_chars(raw_input, MAX_SUMMARY_CHARS),
            };
            let card = shell_output_card(&summary, output);
            (summary, None, card)
        }
        "WebFetch" => {
            let url = input.and_then(|v| v.get("url").and_then(Value::as_str)).unwrap_or(raw_input);
            let summary = short_chars(url, MAX_SUMMARY_CHARS);
            let card = shell_output_card(&summary, output);
            (summary, None, card)
        }
        "WebSearch" => {
            let query = input.and_then(|v| v.get("query").and_then(Value::as_str)).unwrap_or(raw_input);
            let summary = short_chars(query, MAX_SUMMARY_CHARS);
            let card = shell_output_card(&summary, output);
            (summary, None, card)
        }
        "TodoWrite" => {
            let summary = input
                .and_then(|v| v.get("todos").or_else(|| v.get("tasks")).and_then(Value::as_array))
                .map(|a| format!("{} items", a.len()))
                .unwrap_or_default();
            let card = shell_output_card(&summary, output);
            (summary, None, card)
        }
        "Agent" => {
            let desc = input.and_then(|v| v.get("description").and_then(Value::as_str)).filter(|s| !s.is_empty());
            let agent = input.and_then(|v| v.get("agent").or_else(|| v.get("subagent_type")).and_then(Value::as_str));
            let summary = match (agent, desc) {
                (Some(a), Some(d)) => short_chars(&format!("{a}: {d}"), MAX_SUMMARY_CHARS),
                (None, Some(d)) => short_chars(d, MAX_SUMMARY_CHARS),
                (Some(a), None) => short_chars(a, MAX_SUMMARY_CHARS),
                (None, None) => short_chars(raw_input, MAX_SUMMARY_CHARS),
            };
            let card = shell_output_card(&summary, output);
            (summary, None, card)
        }
        "AskUserQuestion" => {
            let summary = input
                .and_then(|v| v.get("questions").and_then(Value::as_array))
                .and_then(|arr| arr.first())
                .and_then(|q| q.get("question").or_else(|| q.get("header")).and_then(Value::as_str))
                .map(|s| short_chars(s, MAX_SUMMARY_CHARS))
                .unwrap_or_default();
            let card = shell_output_card(&summary, output);
            (summary, None, card)
        }
        _ => {
            let summary = first_string_field(input)
                .map(|s| short_chars(s, MAX_SUMMARY_CHARS))
                .unwrap_or_else(|| short_chars(raw_input, MAX_SUMMARY_CHARS));
            let card = shell_output_card(&summary, output);
            (summary, None, card)
        }
    }
}

fn shell_output_card(header: &str, output: &str) -> Option<ToolCard> {
    if output.trim().is_empty() {
        return None;
    }
    Some(ToolCard::Shell { command: short_chars(header, MAX_SUMMARY_CHARS), result: output_lines(output) })
}

fn build_edit_card(
    mapped: &str,
    path: Option<&str>,
    input: Option<&Value>,
    state: ToolState,
    files: &[FilePatch],
) -> Option<ToolCard> {
    let path = path.filter(|p| !p.is_empty() && p.len() <= MAX_PATH_BYTES)?;
    let file_patch = files.iter().find(|f| f.file == path).or_else(|| files.first());
    let hunks = if state == ToolState::Failed {
        Vec::new()
    } else {
        file_patch.map(|f| parse_unified_patch(&f.patch)).unwrap_or_default()
    };

    let (preview_added, preview_removed, preview_lines) = edit_preview_from_input(mapped, input);
    let (patch_added, patch_removed, patch_preview) =
        if !hunks.is_empty() { counts_and_preview_from_hunks(&hunks) } else { (0, 0, Vec::new()) };
    let added =
        file_patch.and_then(|f| f.additions).unwrap_or(if !hunks.is_empty() { patch_added } else { preview_added });
    let removed =
        file_patch.and_then(|f| f.deletions).unwrap_or(if !hunks.is_empty() { patch_removed } else { preview_removed });
    let lines = if !preview_lines.is_empty() { preview_lines } else { patch_preview };
    let patch = (!hunks.is_empty()).then(|| Box::new(Patch { hunks }));

    Some(ToolCard::Edit { path: path.to_owned(), added, removed, lines, patch })
}

fn edit_preview_from_input(mapped: &str, input: Option<&Value>) -> (usize, usize, Vec<String>) {
    let Some(input) = input else { return (0, 0, Vec::new()) };
    let (old_str, new_str) = if mapped == "Write" {
        ("", input.get("content").and_then(Value::as_str).unwrap_or(""))
    } else {
        let old = input.get("oldString").or_else(|| input.get("old_string")).and_then(Value::as_str).unwrap_or("");
        let new = input.get("newString").or_else(|| input.get("new_string")).and_then(Value::as_str).unwrap_or("");
        (old, new)
    };
    if old_str.is_empty() && new_str.is_empty() {
        return (0, 0, Vec::new());
    }
    let (mut old, mut new) = (old_str.lines(), new_str.lines());
    while let (Some(a), Some(b)) = (old.clone().next(), new.clone().next()) {
        if a != b {
            break;
        }
        old.next();
        new.next();
    }
    while let (Some(a), Some(b)) = (old.clone().next_back(), new.clone().next_back()) {
        if a != b {
            break;
        }
        old.next_back();
        new.next_back();
    }
    let added = new.clone().count();
    let removed = old.clone().count();
    let lines = old
        .take(MAX_PREVIEW_LINES)
        .map(|s| format!("− {}", short_chars(s, 180)))
        .chain(new.take(MAX_PREVIEW_LINES).map(|s| format!("+ {}", short_chars(s, 180))))
        .collect();
    (added, removed, lines)
}

fn counts_and_preview_from_hunks(hunks: &[Hunk]) -> (usize, usize, Vec<String>) {
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut del_lines = Vec::new();
    let mut add_lines = Vec::new();
    for hunk in hunks {
        for line in &hunk.lines {
            if let Some(rest) = line.strip_prefix('-') {
                removed += 1;
                if del_lines.len() < MAX_PREVIEW_LINES {
                    del_lines.push(format!("− {}", short_chars(rest, 180)));
                }
            } else if let Some(rest) = line.strip_prefix('+') {
                added += 1;
                if add_lines.len() < MAX_PREVIEW_LINES {
                    add_lines.push(format!("+ {}", short_chars(rest, 180)));
                }
            }
        }
    }
    del_lines.extend(add_lines);
    (added, removed, del_lines)
}

/// Parses a standard unified diff (such as OpenCode's `metadata.files[].patch`) into bounded
/// Switch `Hunk`s. Never panics on malformed input.
pub(super) fn parse_unified_patch(raw: &str) -> Vec<Hunk> {
    parse_unified_patch_with_limit(raw, MAX_PATCH_LINES)
}

/// Parses a standard unified diff with a caller-chosen line cap (reused by the diff viewer).
pub(crate) fn parse_unified_patch_with_limit(raw: &str, max_lines: usize) -> Vec<Hunk> {
    let mut out: Vec<Hunk> = Vec::new();
    let mut kept = 0usize;
    let mut current: Option<(usize, usize, Vec<String>)> = None;

    let flush = |current: &mut Option<(usize, usize, Vec<String>)>, out: &mut Vec<Hunk>, kept: &mut usize| {
        let Some((old_start, new_start, lines)) = current.take() else { return };
        if lines.is_empty() {
            return;
        }
        let room = max_lines.saturating_sub(*kept);
        if room == 0 {
            if let Some(last) = out.last_mut() {
                last.more = last.more.saturating_add(lines.len());
            }
            return;
        }
        let more = lines.len().saturating_sub(room);
        *kept += lines.len().min(room);
        out.push(Hunk {
            old_start,
            new_start,
            lines: lines.into_iter().take(room).map(|l| short_chars(&l, MAX_LINE_CHARS)).collect(),
            more,
        });
    };

    for raw_line in raw.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((old_start, new_start)) = parse_hunk_header(line) {
            flush(&mut current, &mut out, &mut kept);
            current = Some((old_start, new_start, Vec::new()));
            continue;
        }
        let Some((_, _, lines)) = current.as_mut() else { continue };
        if line.starts_with("Index:") || line.starts_with("diff --git") || line.starts_with("===") {
            flush(&mut current, &mut out, &mut kept);
            continue;
        }
        if line.starts_with('\\') {
            // "\ No newline at end of file"
            continue;
        }
        if line.starts_with([' ', '-', '+']) {
            lines.push(line.to_owned());
        } else if line.is_empty() {
            // Trailing newline after the last line of the patch ends the split iterator with "".
            continue;
        } else {
            flush(&mut current, &mut out, &mut kept);
        }
    }
    flush(&mut current, &mut out, &mut kept);
    out
}

/// Parses `@@ -<old>[,<n>] +<new>[,<m>] @@...` into `(old_start, new_start)`.
fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let old_start: usize = old_part.split(',').next()?.parse().ok()?;
    let new_start: usize = new_part.split(',').next()?.parse().ok()?;
    Some((old_start, new_start))
}

/// Priority keys retained first when bounding a tool input JSON object so huge `content` /
/// `oldString` payloads cannot starve short metadata like `path`, `command`, or `code`.
const PRIORITY_INPUT_KEYS: &[&str] = &[
    "path",
    "filePath",
    "file_path",
    "file",
    "command",
    "code",
    "description",
    "agent",
    "subagent_type",
    "url",
    "query",
    "pattern",
    "todos",
    "questions",
];

/// Approximate retained heap size of a `serde_json::Value` in bytes.
pub(super) fn json_approx_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => 16,
        Value::String(s) => s.len() + 24,
        Value::Array(arr) => 24 + arr.iter().map(json_approx_bytes).sum::<usize>(),
        Value::Object(map) => 32 + map.iter().map(|(k, val)| k.len() + 24 + json_approx_bytes(val)).sum::<usize>(),
    }
}

/// Returns a copy of `v` whose retained byte footprint stays bounded by `max_bytes`.
pub(super) fn bound_json_value(v: &Value, max_bytes: usize) -> Value {
    let mut rem = max_bytes;
    bound_json_inner(v, &mut rem, MAX_JSON_DEPTH)
}

fn bound_json_inner(v: &Value, rem: &mut usize, depth: usize) -> Value {
    if depth == 0 {
        *rem = rem.saturating_sub(16);
        return Value::Null;
    }
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            *rem = rem.saturating_sub(16);
            v.clone()
        }
        Value::String(s) => {
            let cap = rem.saturating_sub(24);
            if s.len() <= cap {
                *rem = rem.saturating_sub(s.len() + 24);
                Value::String(s.clone())
            } else {
                let bounded = truncate_bytes(s, cap);
                *rem = rem.saturating_sub(bounded.len() + 24);
                Value::String(bounded)
            }
        }
        Value::Array(arr) => {
            *rem = rem.saturating_sub(24);
            let mut out = Vec::new();
            for item in arr {
                if *rem <= 32 {
                    break;
                }
                out.push(bound_json_inner(item, rem, depth - 1));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            *rem = rem.saturating_sub(32);
            let mut out = serde_json::Map::new();
            // Retain priority metadata fields first so large body fields never starve them.
            for &key in PRIORITY_INPUT_KEYS {
                if *rem <= 32 {
                    break;
                }
                if let Some(val) = map.get(key) {
                    let k = truncate_bytes(key, (*rem).min(256));
                    *rem = rem.saturating_sub(k.len() + 24);
                    let bounded = bound_json_inner(val, rem, depth - 1);
                    out.insert(k, bounded);
                }
            }
            for (key, val) in map {
                if out.contains_key(key) {
                    continue;
                }
                if *rem <= 32 {
                    break;
                }
                let k = truncate_bytes(key, (*rem).min(256));
                *rem = rem.saturating_sub(k.len() + 24);
                let bounded = bound_json_inner(val, rem, depth - 1);
                out.insert(k, bounded);
            }
            Value::Object(out)
        }
    }
}

/// A script's list of inner calls comes whole with each frame and names no call by ID: a call
/// at the same place with the same tool and input is the same call and keeps the start it had.
/// A call new to the list, or that only now runs, started at `seen_at`; without one (a call
/// first seen mid-run, or read from a snapshot) its start stays unknown.
pub(super) fn carry_inner_starts(calls: &mut [InnerCall], old: &[InnerCall], seen_at: Option<i64>) {
    for (i, call) in calls.iter_mut().enumerate() {
        let prev = old.get(i).filter(|p| p.tool == call.tool && p.input == call.input);
        call.started = prev.and_then(|p| p.started);
        if call.started.is_none() && call.status == "running" && prev.is_none_or(|p| p.status != "running") {
            call.started = seen_at;
        }
    }
}

fn parse_inner_calls(calls: &[Value]) -> Vec<InnerCall> {
    let mut rem_total = MAX_INNER_CALLS_TOTAL_BYTES;
    calls
        .iter()
        .take(MAX_INNER_CALLS_RAW)
        .filter_map(|v| {
            let obj = v.as_object()?;
            let tool = truncate_bytes(obj.get("tool").or_else(|| obj.get("name")).and_then(Value::as_str)?, 256);
            let status = truncate_bytes(obj.get("status").and_then(Value::as_str).unwrap_or("running"), 64);
            let input_budget = MAX_INNER_INPUT_BYTES.min(rem_total);
            let input = if input_budget > 64 {
                obj.get("input").filter(|v| !v.is_null()).map(|v| bound_json_value(v, input_budget))
            } else {
                None
            };
            rem_total = rem_total.saturating_sub(input.as_ref().map_or(0, json_approx_bytes));
            let output_budget = MAX_INNER_OUTPUT_BYTES.min(rem_total);
            let output = if output_budget > 0 {
                extract_inner_metadata_output(obj.get("metadata"), output_budget)
            } else {
                String::new()
            };
            rem_total = rem_total.saturating_sub(output.len());
            let child = v["metadata"]["sessionID"].as_str().filter(|id| id.len() <= 512).map(str::to_owned);
            Some(InnerCall { child, tool, status, input, output, started: None })
        })
        .collect()
}

fn parse_file_patches(files: &[Value]) -> Vec<FilePatch> {
    let mut rem_total = MAX_FILES_TOTAL_BYTES;
    files
        .iter()
        .take(64)
        .filter_map(|v| {
            let obj = v.as_object()?;
            let raw_file = obj.get("file").or_else(|| obj.get("path")).and_then(Value::as_str)?;
            let file = truncate_bytes(raw_file, MAX_PATH_BYTES);
            let raw_patch = obj.get("patch").and_then(Value::as_str).unwrap_or("");
            let patch_budget = MAX_TOOL_OUTPUT_BYTES.min(rem_total);
            let patch = if patch_budget > 0 { truncate_bytes(raw_patch, patch_budget) } else { String::new() };
            rem_total = rem_total.saturating_sub(file.len() + patch.len());
            let additions = obj.get("additions").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
            let deletions = obj.get("deletions").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
            Some(FilePatch { file, patch, additions, deletions })
        })
        .collect()
}

fn matching_files_for_inner(mapped: &str, input: Option<&Value>, outer_files: &[FilePatch]) -> Vec<FilePatch> {
    if !matches!(mapped, "Edit" | "Write") || outer_files.is_empty() {
        return Vec::new();
    }
    if let Some(path) = extract_path(input) {
        outer_files.iter().filter(|f| f.file == path).cloned().collect()
    } else {
        Vec::new()
    }
}

fn extract_inner_metadata_output(metadata: Option<&Value>, max_bytes: usize) -> String {
    let Some(meta) = metadata.and_then(Value::as_object) else {
        return String::new();
    };
    let raw = if let Some(out) = meta.get("output").and_then(Value::as_str) {
        Some(std::borrow::Cow::Borrowed(out))
    } else {
        meta.get("error").and_then(extract_error_text).map(std::borrow::Cow::Owned)
    };
    let Some(text) = raw else {
        return String::new();
    };
    if max_bytes >= INNER_TRUNCATED_SUFFIX.len() {
        truncate_with_suffix(&text, max_bytes, INNER_TRUNCATED_SUFFIX)
    } else {
        truncate_bytes(&text, max_bytes)
    }
}

pub(super) fn extract_path(input: Option<&Value>) -> Option<String> {
    let obj = input?.as_object()?;
    for key in ["path", "filePath", "file_path", "file"] {
        if let Some(p) = obj.get(key).and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= MAX_PATH_BYTES) {
            return Some(p.to_owned());
        }
    }
    None
}

pub(super) fn first_string_field(input: Option<&Value>) -> Option<&str> {
    let obj = input?.as_object()?;
    for key in ["command", "path", "url", "query", "pattern", "description", "text"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(s);
        }
    }
    obj.values().find_map(|v| v.as_str().filter(|s| !s.is_empty()))
}

pub(super) fn extract_content_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    let Some(arr) = content.as_array() else { return String::new() };
    let mut out = String::new();
    for item in arr {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
            if out.len() > MAX_TOOL_OUTPUT_BYTES + 64 {
                break;
            }
        }
    }
    out
}

pub(super) fn extract_error_text(error: &Value) -> Option<String> {
    if let Some(s) = error.as_str().filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    let obj = error.as_object()?;
    if let Some(msg) = obj.get("message").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        return Some(msg.to_owned());
    }
    obj.get("type").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn combine_output(output: &str, error: Option<&str>) -> String {
    match (output.is_empty(), error.filter(|e| !e.is_empty())) {
        (true, None) => String::new(),
        (false, None) => output.to_owned(),
        (true, Some(e)) => e.to_owned(),
        (false, Some(e)) => {
            if output.contains(e) {
                output.to_owned()
            } else {
                truncate_output(&format!("{output}\n{e}"))
            }
        }
    }
}

fn output_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned()).collect()
}

/// Truncates `text` to `max_bytes` on a UTF-8 boundary, appending `suffix` when shortened.
pub(super) fn truncate_with_suffix(text: &str, max_bytes: usize, suffix: &str) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes.saturating_sub(suffix.len()).min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&text[..end]);
    out.push_str(suffix);
    out
}

/// Truncate tool output to `MAX_TOOL_OUTPUT_BYTES` (256 KiB) with a visible truncation notice.
pub(super) fn truncate_output(text: &str) -> String {
    truncate_with_suffix(text, MAX_TOOL_OUTPUT_BYTES, TRUNCATED_SUFFIX)
}

pub(super) fn truncate_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 3);
    out.push_str(&text[..end]);
    out.push('…');
    out
}

pub(super) fn short_chars(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

fn first_non_empty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|l| !l.is_empty())
}

#[cfg(test)]
#[test]
fn depth_truncation_still_charges_each_retained_array_entry() {
    let mut value = Value::Array(vec![Value::Bool(true); 64]);
    for _ in 1..MAX_JSON_DEPTH {
        value = Value::Array(vec![value]);
    }
    let budget = MAX_JSON_DEPTH * 24 + 100;
    assert!(json_approx_bytes(&bound_json_value(&value, budget)) <= budget);
}
