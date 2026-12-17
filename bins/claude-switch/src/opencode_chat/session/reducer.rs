//! Conversation state: OpenCode messages to Switch `Item`s, stable `ItemId` allocation with
//! room in front for older pages, server-order reconciliation, gap tracking, and memory bounds.

mod tags;

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind};
use serde_json::Value;

use super::asks::parse_model_ref;
use super::tools::{
    ToolPart, WireToolStatus, extract_content_text, extract_error_text, truncate_bytes, truncate_output,
};
use crate::opencode_chat::panels::{TokenBreakdown, parse_cost_nanos, parse_token_breakdown};
use crate::opencode_chat::types::{ModelRef, PromptText, Update};

/// Initial offset leaves ~1 billion messages of stride-1024 room in front for `Earlier` pages.
const INITIAL_OFFSET_BASE: u64 = 1u64 << 40;
const OFFSET_STRIDE: u64 = 1024;
/// Reserved block indices per top-level part of an assistant message (accommodates Code Mode
/// parent + compacted inner rows without shifting subsequent parts' `ItemId`s).
const PART_BLOCK_STRIDE: usize = 64;

/// Maximum resident conversation bytes per chat (~32 MiB).
pub(super) const CHAT_MEMORY_BUDGET: usize = 32 * 1024 * 1024;
/// Maximum parts retained inside any single assistant message.
pub(super) const MAX_PARTS_PER_MESSAGE: usize = 256;
const MAX_PART_TEXT_BYTES: usize = 2 * 1024 * 1024;
const PART_TRUNCATED_SUFFIX: &str = "\n… (message truncated)";
const PARTS_TRUNCATED_NOTICE: &str = "Earlier parts of this response were trimmed to stay within the memory limit.";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PartKey {
    Reasoning(usize),
    Text(usize),
    Tool(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextStreamPart {
    pub text: String,
    // Projection visits the whole transcript. Cache only a changed display string,
    // leaving the original available for deltas and snapshot reconciliation.
    display: OnceCell<Option<String>>,
    /// Where the retained model text ends if the byte limit cut this part.
    truncated_at: Option<usize>,
    /// Generation in which `.started` was observed; deltas append ONLY when this equals the
    /// current generation and `!gapped && !ended`.
    pub started_in_gen: Option<u64>,
    pub ended: bool,
    pub gapped: bool,
}

impl TextStreamPart {
    fn new(started_in_gen: Option<u64>) -> Self {
        Self {
            text: String::new(),
            display: OnceCell::new(),
            truncated_at: None,
            started_in_gen,
            ended: false,
            gapped: false,
        }
    }

    fn filtered(&self) -> Option<&String> {
        self.display
            .get_or_init(|| {
                // The truncation notice isn't part of the model's output. A tag cut
                // at the byte limit is still incomplete even after the part ends.
                let end = self.truncated_at.unwrap_or(self.text.len());
                let mut shown = tags::hide(&self.text[..end], !self.ended || self.truncated_at.is_some())?;
                shown.push_str(&self.text[end..]);
                Some(shown)
            })
            .as_ref()
    }

    fn display_text(&self) -> &str {
        self.filtered().unwrap_or(&self.text)
    }

    fn finish(&mut self) {
        if !self.ended {
            // A pending tag prefix may be ordinary text after all.
            self.display.take();
        }
        self.ended = true;
        self.gapped = false;
    }

    fn append_delta(&mut self, generation: u64, delta: &str) -> bool {
        if self.ended {
            return false;
        }
        if self.started_in_gen == Some(generation) && !self.gapped {
            if self.truncated_at.is_none() {
                self.display.take();
                let room = MAX_PART_TEXT_BYTES.saturating_sub(self.text.len());
                if delta.len() <= room {
                    self.text.push_str(delta);
                } else {
                    let mut end = room.min(delta.len());
                    while end > 0 && !delta.is_char_boundary(end) {
                        end -= 1;
                    }
                    self.text.push_str(&delta[..end]);
                    self.truncated_at = Some(self.text.len());
                    if room > 0 {
                        self.text.push_str(PART_TRUNCATED_SUFFIX);
                    }
                }
                return true;
            }
            return false;
        }
        // Offset-free delta arrived without seeing `.started` in this generation: never append.
        self.gapped = true;
        false
    }

    fn set_text(&mut self, text: &str, completed: bool) -> bool {
        let bounded = bound_part_text(text);
        let mut changed = false;
        let truncated_at = (text.len() > MAX_PART_TEXT_BYTES).then(|| bounded.len() - PART_TRUNCATED_SUFFIX.len());
        if self.text != bounded || self.truncated_at != truncated_at {
            self.truncated_at = truncated_at;
            self.text = bounded;
            self.display.take();
            changed = true;
        }
        if completed && (!self.ended || self.gapped) {
            self.finish();
            changed = true;
        }
        changed
    }

    fn apply_snapshot(&mut self, text: &str, completed: bool, current_gen: u64) -> bool {
        if !completed && self.started_in_gen != Some(current_gen) {
            // Open part came from a snapshot rather than a live `.started` in this generation:
            // mark gapped so subsequent offset-free deltas are never appended blindly.
            self.gapped = true;
        }
        self.set_text(text, completed)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AssistantPartKind {
    Reasoning(TextStreamPart),
    Text(TextStreamPart),
    Tool(Box<ToolPart>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AssistantPart {
    pub key: PartKey,
    pub slot: usize,
    pub kind: AssistantPartKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StepError {
    pub aborted: bool,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AssistantMessage {
    pub parts: Vec<AssistantPart>,
    pub next_slot: usize,
    pub finished: bool,
    pub error: Option<StepError>,
    /// True when parts were trimmed from this message to stay within per-message part or memory limits.
    pub parts_truncated: bool,
    pub model: Option<ModelRef>,
    pub tokens: Option<TokenBreakdown>,
    pub cost_nanos: Option<u64>,
}

impl AssistantMessage {
    fn ensure_text_part(
        &mut self,
        key: PartKey,
        is_reasoning: bool,
        started_in_gen: Option<u64>,
    ) -> &mut TextStreamPart {
        let pos = match self.parts.iter().position(|p| {
            p.key == key && matches!(p.kind, AssistantPartKind::Reasoning(_) | AssistantPartKind::Text(_))
        }) {
            Some(pos) => pos,
            None => {
                let slot = self.next_slot;
                self.next_slot += 1;
                let part = TextStreamPart::new(started_in_gen);
                let kind =
                    if is_reasoning { AssistantPartKind::Reasoning(part) } else { AssistantPartKind::Text(part) };
                self.parts.push(AssistantPart { key, slot, kind });
                self.parts.len() - 1
            }
        };
        match &mut self.parts[pos].kind {
            AssistantPartKind::Reasoning(t) | AssistantPartKind::Text(t) => t,
            AssistantPartKind::Tool(_) => unreachable!(),
        }
    }

    fn ensure_tool_part(&mut self, call_id: &str, name: Option<&str>, created_ms: Option<i64>) -> &mut ToolPart {
        let key = PartKey::Tool(call_id.to_owned());
        let pos = match self.parts.iter().position(|p| p.key == key && matches!(p.kind, AssistantPartKind::Tool(_))) {
            Some(pos) => pos,
            None => {
                let slot = self.next_slot;
                self.next_slot += 1;
                let tool = ToolPart::new(call_id.to_owned(), name.unwrap_or("tool").to_owned(), created_ms);
                self.parts.push(AssistantPart { key, slot, kind: AssistantPartKind::Tool(Box::new(tool)) });
                self.parts.len() - 1
            }
        };
        let AssistantPartKind::Tool(t) = &mut self.parts[pos].kind else { unreachable!() };
        if let Some(n) = name
            && !n.is_empty()
            && (t.raw_name.is_empty() || t.raw_name == "tool")
        {
            t.raw_name = n.to_owned();
        }
        if t.created_ms.is_none() {
            t.created_ms = created_ms;
        }
        t
    }

    fn has_gapped_open_part(&self) -> bool {
        if self.finished {
            return false;
        }
        self.parts.iter().any(|p| match &p.kind {
            AssistantPartKind::Reasoning(t) | AssistantPartKind::Text(t) => t.gapped && !t.ended,
            AssistantPartKind::Tool(_) => false,
        })
    }

    fn approx_bytes(&self) -> usize {
        self.parts.iter().map(AssistantPart::approx_bytes).sum::<usize>()
            + self.error.as_ref().map_or(0, |e| e.message.len())
            + 64
    }
}

impl AssistantPart {
    fn approx_bytes(&self) -> usize {
        match &self.kind {
            AssistantPartKind::Reasoning(t) | AssistantPartKind::Text(t) => {
                t.text.len() + t.filtered().map_or(0, String::capacity) + 64
            }
            AssistantPartKind::Tool(tool) => tool.approx_bytes(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MessageBody {
    User {
        text: PromptText,
    },
    Synthetic {
        kind: NoticeKind,
        text: String,
    },
    Assistant(AssistantMessage),
    Idle {
        outcome: String,
        error: Option<StepError>,
    },
    Compaction {
        text: String,
        completed: bool,
    },
    /// Non-displayed control record (`agent-switched`, `model-switched`, `system` instructions),
    /// retained by ID so pagination and snapshot overlaps keep exact server order.
    Control,
}

#[derive(Clone, Debug)]
pub(crate) struct StoredMessage {
    pub id: String,
    pub offset: u64,
    pub created_ms: Option<i64>,
    pub body: MessageBody,
    /// Monotonic local mutation sequence when this message was last added or advanced by a live
    /// event or single-message fetch (0 for initial/sync snapshot rows).
    pub mutated_at: u64,
}

impl StoredMessage {
    fn approx_bytes(&self) -> usize {
        self.id.len()
            + 48
            + match &self.body {
                MessageBody::User { text } => {
                    text.len()
                        + text.picture_bytes()
                        + text.pastes.len() * std::mem::size_of::<std::ops::Range<usize>>()
                }
                MessageBody::Synthetic { text, .. } | MessageBody::Compaction { text, .. } => text.len(),
                MessageBody::Assistant(a) => a.approx_bytes(),
                MessageBody::Idle { outcome, error } => outcome.len() + error.as_ref().map_or(0, |e| e.message.len()),
                MessageBody::Control => 0,
            }
    }
}

/// Conversation reducer holding server-ordered messages and emitting minimal incremental
/// `Update::Items` diffs.
#[derive(Default)]
pub(crate) struct Conversation {
    /// Strictly chronological (server order).
    messages: Vec<StoredMessage>,
    /// Wire message ID -> index in `messages`.
    index: HashMap<String, usize>,
    /// Currently emitted items on the pane side.
    emitted: BTreeMap<ItemId, Item>,
    emitted_ids: std::sync::Arc<BTreeMap<u64, String>>,
    /// Set when structural offset reassignment could not be avoided.
    force_reset: bool,
    /// Set whenever `messages` changed since the last `take_update`.
    dirty: bool,
    /// Tool metadata or the set of retained messages may have changed.
    pub(super) links_changed: bool,
    /// Opaque pagination cursor for older messages (`Command::Earlier`).
    pub earlier_cursor: Option<String>,
    /// Whether `Earlier` has already loaded at least one older page.
    paged_earlier: bool,
    /// Whether an `Earlier` request is currently in flight.
    pub loading_earlier: bool,
    /// Approximate memory footprint in bytes.
    total_bytes: usize,
    /// Set when oldest messages had to be evicted to stay within `CHAT_MEMORY_BUDGET`.
    pub evicted_for_budget: bool,
    /// Monotonic sequence incremented on every live message addition or mutation so delayed
    /// history snapshots never erase or roll back newer rows.
    mutation_seq: u64,
    /// When a revert is staged, messages from this ID onwards (inclusive) are hidden from projection.
    revert_boundary: Option<String>,
}

impl Conversation {
    /// Include calls hidden by grouping and the root while a child is open.
    pub(super) fn linked_children(&self) -> impl Iterator<Item = &str> {
        self.messages
            .iter()
            .filter_map(|msg| match &msg.body {
                MessageBody::Assistant(a) => Some(&a.parts),
                _ => None,
            })
            .flatten()
            .filter_map(|part| match &part.kind {
                AssistantPartKind::Tool(tool) => Some(tool),
                _ => None,
            })
            .flat_map(|tool| {
                tool.child.as_deref().into_iter().chain(tool.inner_calls.iter().filter_map(|c| c.child.as_deref()))
            })
    }

    /// The most recent shell and script calls, including the calls inside
    /// Code Mode. A final outer result supersedes stale running progress.
    pub(super) fn shells(&self) -> Vec<crate::opencode_chat::panels::Shell> {
        use super::tools::{WireToolStatus, map_tool_name, short_chars};
        use crate::opencode_chat::panels::{ChildState as State, Shell};
        let mut result = Vec::new();
        let end =
            self.revert_boundary.as_ref().and_then(|id| self.index.get(id)).copied().unwrap_or(self.messages.len());
        for msg in self.messages()[..end].iter().rev() {
            let MessageBody::Assistant(a) = &msg.body else { continue };
            for part in a.parts.iter().rev() {
                let AssistantPartKind::Tool(tool) = &part.kind else { continue };
                let state = match tool.status {
                    WireToolStatus::Streaming => continue,
                    WireToolStatus::Running => State::Running,
                    WireToolStatus::Completed
                        if !tool.metadata_error && !tool.inner_calls.iter().any(|c| c.status == "error") =>
                    {
                        State::Finished
                    }
                    _ => State::Failed,
                };
                let started = tool.ran_ms.or(tool.created_ms).or(msg.created_ms);
                let mut push = |raw: &str, input: Option<&Value>, state: State| {
                    if result.len() >= 512 {
                        return;
                    }
                    let mapped = map_tool_name(raw, input);
                    let script = match mapped.as_str() {
                        "Bash" => false,
                        "Script" | "Bun" => true,
                        _ if raw.eq_ignore_ascii_case("bun") && mapped.starts_with("Bun.") => true,
                        _ => return,
                    };

                    let title = input
                        .and_then(|v| v[if script { "code" } else { "command" }].as_str())
                        .and_then(|s| s.lines().map(str::trim).find(|s| !s.is_empty()))
                        .unwrap_or(if script { "Code Mode script" } else { "Shell" });
                    result.push(Shell {
                        script,
                        title: short_chars(title, 140),
                        started,
                        state,
                        ended: tool.completed_ms,
                    });
                };
                push(&tool.raw_name, tool.input.as_ref(), state);
                for inner in &tool.inner_calls {
                    let inner_state = match inner.status.as_str() {
                        "completed" => State::Finished,
                        "error" => State::Failed,
                        "interrupted" => State::Stopped,
                        _ => state,
                    };
                    push(&inner.tool, inner.input.as_ref(), inner_state);
                }
            }
        }
        result.sort_by_key(|s| !s.state.active());
        result
    }
    pub(crate) fn messages(&self) -> &[StoredMessage] {
        &self.messages
    }

    pub(super) fn mutation_seq(&self) -> u64 {
        self.mutation_seq
    }

    #[cfg(test)]
    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub(super) fn request_full_resync(&mut self) {
        self.force_reset = true;
        self.dirty = true;
    }

    fn bump_seq(&mut self) -> u64 {
        self.mutation_seq = self.mutation_seq.saturating_add(1);
        self.mutation_seq
    }

    pub(super) fn has_message(&self, id: &str) -> bool {
        self.index.contains_key(id)
    }

    pub(super) fn message_ids(&self) -> HashSet<String> {
        self.index.keys().cloned().collect()
    }

    pub(super) fn has_earlier(&self) -> bool {
        self.earlier_cursor.is_some()
    }

    pub(super) fn set_revert_boundary(&mut self, boundary: Option<&str>) {
        if self.revert_boundary.as_deref() != boundary {
            self.revert_boundary = boundary.map(str::to_owned);
            self.dirty = true;
        }
    }

    pub(super) fn user_message_text(&self, id: &str) -> Option<&PromptText> {
        let &idx = self.index.get(id)?;
        match &self.messages[idx].body {
            MessageBody::User { text } => Some(text),
            _ => None,
        }
    }

    /// Counts loaded user messages at or after `boundary` (inclusive).
    pub(super) fn count_reverted_user_messages(&self, boundary: &str) -> usize {
        let Some(&idx) = self.index.get(boundary) else { return 0 };
        self.messages[idx..].iter().filter(|m| matches!(m.body, MessageBody::User { .. })).count()
    }

    /// True if the newest non-control message is an unfinished assistant step or a delivered
    /// user prompt with no `idle` closing the turn.
    pub(super) fn has_open_turn(&self) -> bool {
        let end =
            self.revert_boundary.as_deref().and_then(|id| self.index.get(id).copied()).unwrap_or(self.messages.len());
        for msg in self.messages[..end].iter().rev() {
            match &msg.body {
                MessageBody::Control => continue,
                MessageBody::Idle { .. } | MessageBody::Compaction { .. } => return false,
                MessageBody::Assistant(a) => return !a.finished,
                MessageBody::User { .. } | MessageBody::Synthetic { .. } => return true,
            }
        }
        false
    }

    /// Returns assistant message IDs that are still open (`!finished`) and have a gapped
    /// text/reasoning part needing periodic `GET /message/{id}` polling.
    pub(super) fn open_gapped_assistant_ids(&self) -> Vec<String> {
        self.messages
            .iter()
            .filter_map(|m| match &m.body {
                MessageBody::Assistant(a) if a.has_gapped_open_part() => Some(m.id.clone()),
                _ => None,
            })
            .collect()
    }

    /// True if the newest non-control message already ends the turn with an error or idle record
    /// (so `session.execution.failed` / `.interrupted` does not duplicate a notice).
    pub(super) fn latest_turn_already_errored_or_idle(&self) -> bool {
        for msg in self.messages.iter().rev() {
            match &msg.body {
                MessageBody::Control => continue,
                MessageBody::Assistant(a) => return a.error.is_some(),
                MessageBody::Idle { .. } => return true,
                _ => return false,
            }
        }
        false
    }

    /// Inserts or updates a delivered user prompt message from `session.inbox.delivered`.
    pub(super) fn upsert_user_message(&mut self, id: String, text: PromptText, created_ms: Option<i64>) {
        let seq = self.bump_seq();
        if let Some(&idx) = self.index.get(&id) {
            let msg = &mut self.messages[idx];
            msg.mutated_at = seq;
            if let MessageBody::User { text: existing } = &mut msg.body
                && !text.is_empty()
                && *existing != text
            {
                *existing = text;
                self.dirty = true;
            }
            if msg.created_ms.is_none() {
                msg.created_ms = created_ms;
            }
            self.recompute_bytes_and_trim();
            return;
        }
        let offset = self.next_append_offset();
        self.push_message(StoredMessage { id, offset, created_ms, body: MessageBody::User { text }, mutated_at: seq });
    }

    /// Inserts a delivered synthetic inbox message (e.g. subagent completion).
    pub(super) fn upsert_synthetic_message(&mut self, id: String, item: &Value, created_ms: Option<i64>) {
        let (kind, text) = format_synthetic_payload(item);
        if self.index.contains_key(&id) {
            return;
        }
        let seq = self.bump_seq();
        let offset = self.next_append_offset();
        self.push_message(StoredMessage {
            id,
            offset,
            created_ms,
            body: MessageBody::Synthetic { kind, text },
            mutated_at: seq,
        });
    }

    /// Inserts a compaction notice from an SSE event if not already recorded.
    pub(super) fn append_compaction_notice(&mut self, id: String, text: String, created_ms: Option<i64>) {
        if self.index.contains_key(&id) {
            return;
        }
        let seq = self.bump_seq();
        let offset = self.next_append_offset();
        self.push_message(StoredMessage {
            id,
            offset,
            created_ms,
            body: MessageBody::Compaction { text, completed: true },
            mutated_at: seq,
        });
    }

    /// Records a standalone execution error/interruption notice only when no preceding assistant
    /// step already holds that error.
    pub(super) fn record_execution_end_notice(
        &mut self,
        id: String,
        outcome: &str,
        error: Option<StepError>,
        created_ms: Option<i64>,
    ) {
        if outcome == "succeeded" || self.latest_turn_already_errored_or_idle() || self.index.contains_key(&id) {
            return;
        }
        let seq = self.bump_seq();
        let offset = self.next_append_offset();
        self.push_message(StoredMessage {
            id,
            offset,
            created_ms,
            body: MessageBody::Idle { outcome: outcome.to_owned(), error },
            mutated_at: seq,
        });
    }

    // ---- Live SSE step / part events -----------------------------------------------------------

    pub(super) fn on_step_started(&mut self, assistant_id: &str, model: Option<ModelRef>, created_ms: Option<i64>) {
        let seq = self.bump_seq();
        if let Some(&idx) = self.index.get(assistant_id) {
            let msg = &mut self.messages[idx];
            msg.mutated_at = seq;
            if msg.created_ms.is_none() {
                msg.created_ms = created_ms;
            }
            if let MessageBody::Assistant(a) = &mut msg.body {
                // A retried step may reuse its assistantMessageID.
                a.finished = false;
                a.error = None;
                if model.is_some() {
                    a.model = model;
                }
                self.dirty = true;
            }
            return;
        }
        let offset = self.next_append_offset();
        self.push_message(StoredMessage {
            id: assistant_id.to_owned(),
            offset,
            created_ms,
            body: MessageBody::Assistant(AssistantMessage { model, ..AssistantMessage::default() }),
            mutated_at: seq,
        });
    }

    pub(super) fn on_step_ended(
        &mut self,
        assistant_id: &str,
        tokens: Option<TokenBreakdown>,
        cost_nanos: Option<u64>,
    ) {
        if self.index.contains_key(assistant_id) {
            let seq = self.bump_seq();
            let idx = self.index[assistant_id];
            self.messages[idx].mutated_at = seq;
        }
        if let Some(a) = self.assistant_mut(assistant_id) {
            a.finished = true;
            if tokens.is_some() {
                a.tokens = tokens;
            }
            if cost_nanos.is_some() {
                a.cost_nanos = cost_nanos;
            }
            for part in &mut a.parts {
                match &mut part.kind {
                    AssistantPartKind::Reasoning(t) | AssistantPartKind::Text(t) => {
                        t.finish();
                    }
                    AssistantPartKind::Tool(_) => {}
                }
            }
            self.dirty = true;
            self.recompute_bytes_and_trim();
        }
    }

    pub(super) fn on_step_failed(&mut self, assistant_id: &str, error: &Value) {
        let step_err = parse_step_error(error);
        let a = self.ensure_assistant(assistant_id, None);
        a.finished = true;
        a.error = step_err;
        for part in &mut a.parts {
            match &mut part.kind {
                AssistantPartKind::Reasoning(t) | AssistantPartKind::Text(t) => {
                    t.finish();
                }
                AssistantPartKind::Tool(_) => {}
            }
        }
        self.dirty = true;
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_text_started(
        &mut self,
        assistant_id: &str,
        ordinal: usize,
        is_reasoning: bool,
        generation: u64,
        created_ms: Option<i64>,
    ) {
        let a = self.ensure_assistant(assistant_id, created_ms);
        let key = if is_reasoning { PartKey::Reasoning(ordinal) } else { PartKey::Text(ordinal) };
        let part = a.ensure_text_part(key, is_reasoning, Some(generation));
        // Only start fresh if we haven't already started this exact part in this generation.
        if part.started_in_gen != Some(generation) {
            *part = TextStreamPart::new(Some(generation));
            self.dirty = true;
        }
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_text_delta(
        &mut self,
        assistant_id: &str,
        ordinal: usize,
        is_reasoning: bool,
        delta: &str,
        generation: u64,
        created_ms: Option<i64>,
    ) -> bool {
        let a = self.assistant_entry(assistant_id, created_ms, None);
        let key = if is_reasoning { PartKey::Reasoning(ordinal) } else { PartKey::Text(ordinal) };
        // Pass `None` for `started_in_gen` if the part didn't exist yet so the delta marks it gapped!
        let part = a.ensure_text_part(key, is_reasoning, None);
        let changed = part.append_delta(generation, delta);
        let gapped = part.gapped;
        if changed {
            let seq = self.bump_seq();
            self.messages[self.index[assistant_id]].mutated_at = seq;
            self.dirty = true;
        }
        self.recompute_bytes_and_trim();
        gapped
    }

    pub(super) fn on_text_ended(
        &mut self,
        assistant_id: &str,
        ordinal: usize,
        is_reasoning: bool,
        full_text: &str,
        created_ms: Option<i64>,
    ) {
        let a = self.ensure_assistant(assistant_id, created_ms);
        let key = if is_reasoning { PartKey::Reasoning(ordinal) } else { PartKey::Text(ordinal) };
        let part = a.ensure_text_part(key, is_reasoning, None);
        if part.set_text(full_text, true) {
            self.dirty = true;
        }
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_tool_input_started(
        &mut self,
        assistant_id: &str,
        call_id: &str,
        name: &str,
        created_ms: Option<i64>,
    ) {
        let a = self.ensure_assistant(assistant_id, created_ms);
        let tool = a.ensure_tool_part(call_id, Some(name), created_ms);
        if !name.is_empty() {
            tool.raw_name = name.to_owned();
        }
        if matches!(tool.status, WireToolStatus::Streaming) {
            tool.status = WireToolStatus::Streaming;
        }
        self.dirty = true;
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_tool_input_delta(&mut self, assistant_id: &str, call_id: &str, delta: &str) {
        let a = self.ensure_assistant(assistant_id, None);
        let tool = a.ensure_tool_part(call_id, None, None);
        if tool.input.is_none() && tool.input_text.len() < 8192 {
            tool.input_text.push_str(&truncate_bytes(delta, 8192 - tool.input_text.len()));
            self.dirty = true;
        }
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_tool_input_ended(&mut self, assistant_id: &str, call_id: &str, text: &str) {
        let a = self.ensure_assistant(assistant_id, None);
        let tool = a.ensure_tool_part(call_id, None, None);
        tool.input_text = truncate_bytes(text, 8192);
        if tool.input.is_none()
            && let Ok(parsed) = serde_json::from_str::<Value>(text)
            && parsed.is_object()
        {
            tool.set_input(&parsed);
        }
        self.dirty = true;
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_tool_called(
        &mut self,
        assistant_id: &str,
        call_id: &str,
        input: Option<&Value>,
        ran_ms: Option<i64>,
    ) {
        let a = self.ensure_assistant(assistant_id, ran_ms);
        let tool = a.ensure_tool_part(call_id, None, ran_ms);
        if let Some(inp) = input
            && !inp.is_null()
        {
            tool.set_input(inp);
        }
        if tool.ran_ms.is_none() {
            tool.ran_ms = ran_ms;
        }
        if matches!(tool.status, WireToolStatus::Streaming) {
            tool.status = WireToolStatus::Running;
        }
        self.dirty = true;
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_tool_progress(&mut self, assistant_id: &str, call_id: &str, metadata: Option<&Value>) {
        self.links_changed = true;
        let a = self.ensure_assistant(assistant_id, None);
        let tool = a.ensure_tool_part(call_id, None, None);
        tool.apply_metadata(metadata);
        if matches!(tool.status, WireToolStatus::Streaming) {
            tool.status = WireToolStatus::Running;
        }
        self.dirty = true;
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_tool_success(
        &mut self,
        assistant_id: &str,
        call_id: &str,
        content: Option<&Value>,
        metadata: Option<&Value>,
        completed_ms: Option<i64>,
    ) {
        self.links_changed = true;
        let a = self.ensure_assistant(assistant_id, completed_ms);
        let tool = a.ensure_tool_part(call_id, None, None);
        tool.status = WireToolStatus::Completed;
        tool.completed_ms = completed_ms.or(tool.completed_ms);
        if let Some(c) = content {
            let text = extract_content_text(c);
            if !text.is_empty() {
                tool.output = truncate_output(&text);
            }
        }
        tool.apply_metadata(metadata);
        self.dirty = true;
        self.recompute_bytes_and_trim();
    }

    pub(super) fn on_tool_failed(
        &mut self,
        assistant_id: &str,
        call_id: &str,
        error: Option<&Value>,
        content: Option<&Value>,
        metadata: Option<&Value>,
        completed_ms: Option<i64>,
    ) {
        self.links_changed = true;
        let a = self.ensure_assistant(assistant_id, completed_ms);
        let tool = a.ensure_tool_part(call_id, None, None);
        tool.status = WireToolStatus::Error;
        tool.completed_ms = completed_ms.or(tool.completed_ms);
        if let Some(c) = content {
            let text = extract_content_text(c);
            if !text.is_empty() {
                tool.output = truncate_output(&text);
            }
        }
        if let Some(err) = error.and_then(extract_error_text) {
            tool.error = Some(truncate_output(&err));
        }
        tool.apply_metadata(metadata);
        self.dirty = true;
        self.recompute_bytes_and_trim();
    }

    // ---- Snapshots (`GET /message` and `GET /message/{id}`) ------------------------------------

    /// Merges one single-message snapshot (`GET /api/session/{id}/message/{msg_id}`).
    /// Returns the parsed message ID if valid.
    pub(super) fn apply_single_message(&mut self, body: &Value, current_gen: u64) -> Option<String> {
        self.links_changed = true;
        let raw = body.get("data").filter(|v| v.is_object()).unwrap_or(body);
        let parsed = parse_wire_message(raw)?;
        let id = parsed.id.clone();
        let seq = self.bump_seq();
        if let Some(&idx) = self.index.get(&id) {
            // Parts numbered again break the promise that an id names one part (`Update::Items`).
            self.force_reset |= merge_wire_into_stored(&mut self.messages[idx], parsed, current_gen);
            self.messages[idx].mutated_at = seq;
            self.dirty = true;
        } else {
            let offset = self.next_append_offset();
            let mut stored = wire_to_stored(parsed, offset, current_gen);
            stored.mutated_at = seq;
            self.push_message(stored);
        }
        self.recompute_bytes_and_trim();
        Some(id)
    }

    /// Merges the newest page (`cursor == None`) from `GET /api/session/{id}/message?order=desc`.
    /// Preserves existing `ItemId`s whenever server order is compatible; only emits `reset: true`
    /// if no integer offset space remains or previously assigned offsets inverted.
    ///
    /// When `min_preserve_seq` is `Some(seq)` (a live refresh requested at `seq`), any row added
    /// or advanced after `seq` is preserved rather than erased or rolled back by a delayed reply.
    pub(super) fn apply_newest_snapshot(&mut self, body: &Value, current_gen: u64, min_preserve_seq: Option<u64>) {
        self.links_changed = true;
        let Some(arr) = body.get("data").and_then(Value::as_array) else { return };
        let next_cursor = body
            .get("cursor")
            .and_then(|c| c.get("next"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        // Server returns newest first (`order=desc`); reverse into chronological server order.
        let parsed: Vec<ParsedWireMessage> = arr.iter().rev().filter_map(parse_wire_message).collect();

        if !self.paged_earlier {
            self.earlier_cursor = if parsed.is_empty() { None } else { next_cursor };
        }

        if parsed.is_empty() {
            if !self.messages.is_empty() {
                if let Some(seq) = min_preserve_seq {
                    let before = self.messages.len();
                    self.messages.retain(|m| m.mutated_at > seq);
                    if self.messages.len() != before {
                        self.rebuild_index();
                        self.dirty = true;
                        self.recompute_bytes_and_trim();
                    }
                } else {
                    // Authoritative empty server history after having messages: clear cleanly.
                    self.messages.clear();
                    self.index.clear();
                    self.force_reset = true;
                    self.dirty = true;
                    self.total_bytes = 0;
                }
            }
            return;
        }

        // First load: assign clean offsets starting at INITIAL_OFFSET_BASE.
        if self.messages.is_empty() {
            for (i, wire) in parsed.into_iter().enumerate() {
                let offset = INITIAL_OFFSET_BASE + (i as u64) * OFFSET_STRIDE;
                let stored = wire_to_stored(wire, offset, current_gen);
                self.index.insert(stored.id.clone(), self.messages.len());
                self.messages.push(stored);
            }
            self.dirty = true;
            self.recompute_bytes_and_trim();
            return;
        }

        // Reconcile newest snapshot against existing conversation:
        // Find the earliest existing message that appears in `parsed`, and preserve any older
        // paged-in messages strictly before that overlap point.
        let parsed_ids: HashSet<&str> = parsed.iter().map(|p| p.id.as_str()).collect();
        let mut old_by_id: HashMap<String, StoredMessage> = HashMap::with_capacity(self.messages.len());
        let mut preserved_live: Vec<StoredMessage> = Vec::new();
        let first_overlap_in_existing = self.messages.iter().position(|m| parsed_ids.contains(m.id.as_str()));

        let prefix: Vec<StoredMessage> = if let Some(cut) = first_overlap_in_existing {
            let tail = self.messages.split_off(cut);
            for m in tail {
                if !parsed_ids.contains(m.id.as_str()) && min_preserve_seq.is_some_and(|seq| m.mutated_at > seq) {
                    preserved_live.push(m);
                } else {
                    old_by_id.insert(m.id.clone(), m);
                }
            }
            std::mem::take(&mut self.messages)
        } else {
            // No overlap at all with existing messages (e.g. >100 new messages arrived while
            // offline, or live-only rows added after the refresh started).
            for m in self.messages.drain(..) {
                if min_preserve_seq.is_some_and(|seq| m.mutated_at > seq) {
                    preserved_live.push(m);
                } else {
                    old_by_id.insert(m.id.clone(), m);
                }
            }
            Vec::new()
        };

        // Check whether existing offsets of matched messages in `parsed` are strictly ascending
        // (matching server order) and greater than `prefix.last().offset`.
        let mut min_bound = prefix.last().map(|m| m.offset);
        let mut anchors: Vec<Option<u64>> = Vec::with_capacity(parsed.len());
        let mut order_ok = true;
        let mut prev_anchor = min_bound;
        for wire in &parsed {
            if let Some(existing) = old_by_id.get(&wire.id) {
                if prev_anchor.is_some_and(|p| existing.offset <= p) {
                    order_ok = false;
                }
                prev_anchor = Some(existing.offset);
                anchors.push(Some(existing.offset));
            } else {
                anchors.push(None);
            }
        }

        // Try to assign offsets to newly discovered messages in `parsed` without moving anchors.
        let assigned = if order_ok { assign_between_anchors(&anchors, min_bound) } else { None };

        if let Some(offsets) = assigned {
            let mut merged = prefix;
            for (wire, offset) in parsed.into_iter().zip(offsets) {
                if let Some(mut existing) = old_by_id.remove(&wire.id) {
                    existing.offset = offset;
                    // Do not roll back a row that was advanced by live events after the read began.
                    self.force_reset |= merge_snapshot_row(&mut existing, wire, current_gen, min_preserve_seq);
                    merged.push(existing);
                } else {
                    merged.push(wire_to_stored(wire, offset, current_gen));
                }
            }
            for mut live in preserved_live {
                if let Some(last) = merged.last()
                    && live.offset <= last.offset
                {
                    live.offset = last.offset.saturating_add(OFFSET_STRIDE);
                    self.force_reset = true;
                }
                merged.push(live);
            }
            // A disjoint snapshot can reuse the previous offsets, even for
            // visually identical messages. Invalidate both rows and identities.
            self.force_reset |= merged.iter().any(|m| self.emitted_ids.get(&m.offset).is_some_and(|id| id != &m.id));
            self.messages = merged;
            self.rebuild_index();
            self.dirty = true;
            self.recompute_bytes_and_trim();
        } else {
            // Order inverted or zero integer room left between two adjacent offsets: reassign
            // cleanly and signal a reset.
            let mut merged = prefix;
            let mut next_offset = merged.last().map_or(INITIAL_OFFSET_BASE, |m| m.offset + OFFSET_STRIDE);
            for wire in parsed {
                let offset = next_offset;
                next_offset = next_offset.saturating_add(OFFSET_STRIDE);
                if let Some(mut existing) = old_by_id.remove(&wire.id) {
                    existing.offset = offset;
                    self.force_reset |= merge_snapshot_row(&mut existing, wire, current_gen, min_preserve_seq);
                    merged.push(existing);
                } else {
                    merged.push(wire_to_stored(wire, offset, current_gen));
                }
            }
            for mut live in preserved_live {
                let offset = next_offset;
                next_offset = next_offset.saturating_add(OFFSET_STRIDE);
                live.offset = offset;
                merged.push(live);
            }
            // If `prefix` itself wasn't strictly before `merged`, renumber everything cleanly.
            min_bound = None;
            let monotonic = merged.iter().all(|m| {
                let ok = min_bound.is_none_or(|prev| m.offset > prev);
                min_bound = Some(m.offset);
                ok
            });
            if !monotonic {
                for (i, m) in merged.iter_mut().enumerate() {
                    m.offset = INITIAL_OFFSET_BASE + (i as u64) * OFFSET_STRIDE;
                }
            }
            self.messages = merged;
            self.rebuild_index();
            self.force_reset = true;
            self.dirty = true;
            self.recompute_bytes_and_trim();
        }
    }

    /// Prepends an older page (`Command::Earlier`) using room in front of the current first
    /// message's offset, keeping all existing `ItemId`s unchanged.
    pub(super) fn apply_earlier_page(&mut self, body: &Value, current_gen: u64) {
        self.links_changed = true;
        self.loading_earlier = false;
        let Some(arr) = body.get("data").and_then(Value::as_array) else {
            self.earlier_cursor = None;
            return;
        };
        let next_cursor = body
            .get("cursor")
            .and_then(|c| c.get("next"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let parsed: Vec<ParsedWireMessage> =
            arr.iter().rev().filter_map(parse_wire_message).filter(|m| !self.index.contains_key(&m.id)).collect();

        if parsed.is_empty() {
            self.earlier_cursor = None;
            return;
        }
        self.paged_earlier = true;
        self.earlier_cursor = next_cursor;

        let count = parsed.len() as u64;
        let first_offset = self.messages.first().map_or(INITIAL_OFFSET_BASE, |m| m.offset);
        let needed = count.saturating_mul(OFFSET_STRIDE);

        if first_offset > needed {
            let start = first_offset - needed;
            let mut prepended = Vec::with_capacity(parsed.len() + self.messages.len());
            for (i, wire) in parsed.into_iter().enumerate() {
                let offset = start + (i as u64) * OFFSET_STRIDE;
                prepended.push(wire_to_stored(wire, offset, current_gen));
            }
            prepended.append(&mut self.messages);
            self.messages = prepended;
            self.rebuild_index();
            self.dirty = true;
        } else {
            // Ran out of offset room before 0 (only after ~1B prepended messages): renumber.
            let mut combined = Vec::with_capacity(parsed.len() + self.messages.len());
            for wire in parsed {
                combined.push(wire_to_stored(wire, 0, current_gen));
            }
            combined.append(&mut self.messages);
            for (i, m) in combined.iter_mut().enumerate() {
                m.offset = INITIAL_OFFSET_BASE + (i as u64) * OFFSET_STRIDE;
            }
            self.messages = combined;
            self.rebuild_index();
            self.force_reset = true;
            self.dirty = true;
        }
        self.recompute_bytes_and_trim();
    }

    // ---- Incremental `Update::Items` diffing ---------------------------------------------------

    // Keep the index in the same queue entry as the rows it describes.
    // Streaming edits to a known message reuse the existing snapshot.
    fn refresh_emitted_ids(&mut self) {
        self.emitted_ids = std::sync::Arc::new(self.messages.iter().map(|m| (m.offset, m.id.clone())).collect());
    }

    /// Computes and returns `Update::Items` with ONLY changed items and removals since the last
    /// call. Returns `None` when nothing visible changed.
    pub(super) fn take_update(&mut self) -> Option<Update> {
        if !self.dirty && !self.force_reset {
            return None;
        }
        self.dirty = false;
        let desired = self.project_all();
        if self.force_reset {
            self.force_reset = false;
            self.emitted = desired;
            let upsert = self.emitted.iter().map(|(&id, item)| (id, item.clone())).collect();
            self.refresh_emitted_ids();
            return Some(Update::Items {
                message_ids: self.emitted_ids.clone(),
                reset: true,
                upsert,
                remove: Vec::new(),
            });
        }

        let mut remove = Vec::new();
        for &id in self.emitted.keys() {
            if !desired.contains_key(&id) {
                remove.push(id);
            }
        }
        let mut upsert = Vec::new();
        for (&id, item) in &desired {
            if self.emitted.get(&id) != Some(item) {
                upsert.push((id, item.clone()));
            }
        }
        if upsert.is_empty() && remove.is_empty() {
            return None;
        }
        for id in &remove {
            self.emitted.remove(id);
        }
        for (id, item) in &upsert {
            self.emitted.insert(*id, item.clone());
        }
        if !remove.is_empty() || upsert.iter().any(|(id, _)| !self.emitted_ids.contains_key(&id.offset)) {
            self.refresh_emitted_ids();
        }
        Some(Update::Items { message_ids: self.emitted_ids.clone(), reset: false, upsert, remove })
    }

    fn project_all(&self) -> BTreeMap<ItemId, Item> {
        let mut out = BTreeMap::new();
        let mut prev_assistant_had_error = false;
        for msg in &self.messages {
            if self.revert_boundary.as_deref() == Some(msg.id.as_str()) {
                break;
            }
            let ts = msg.created_ms.and_then(format_epoch_ms);
            match &msg.body {
                MessageBody::User { text } => {
                    prev_assistant_had_error = false;
                    out.insert(
                        ItemId { offset: msg.offset, block: 0 },
                        Item {
                            timestamp: ts,
                            kind: ItemKind::Prompt {
                                text: text.display_text(),
                                uuid: Some(msg.id.clone()),
                                pastes: text.pastes.clone(),
                                pictures: text.pictures.to_vec(),
                                synthetic: false,
                                queued: false,
                            },
                        },
                    );
                }
                MessageBody::Synthetic { kind, text } => {
                    prev_assistant_had_error = false;
                    out.insert(
                        ItemId { offset: msg.offset, block: 0 },
                        Item { timestamp: ts, kind: ItemKind::Notice { kind: *kind, text: text.clone() } },
                    );
                }
                MessageBody::Compaction { text, .. } => {
                    prev_assistant_had_error = false;
                    out.insert(
                        ItemId { offset: msg.offset, block: 0 },
                        Item {
                            timestamp: ts,
                            kind: ItemKind::Notice { kind: NoticeKind::Compaction, text: text.clone() },
                        },
                    );
                }
                MessageBody::Assistant(a) => {
                    prev_assistant_had_error = a.error.is_some();
                    if a.parts_truncated {
                        out.insert(
                            ItemId { offset: msg.offset, block: 0 },
                            Item {
                                timestamp: ts.clone(),
                                kind: ItemKind::Notice {
                                    kind: NoticeKind::Info,
                                    text: PARTS_TRUNCATED_NOTICE.to_owned(),
                                },
                            },
                        );
                    }
                    for part in &a.parts {
                        let base = part.slot * PART_BLOCK_STRIDE;
                        match &part.kind {
                            AssistantPartKind::Reasoning(t) => {
                                let text = t.display_text();
                                if !text.trim().is_empty() {
                                    // `NoticeKind::Thought` is how `rows.rs` and the trial render
                                    // collapsible, subdued reasoning blocks.
                                    out.insert(
                                        ItemId { offset: msg.offset, block: base },
                                        Item {
                                            timestamp: ts.clone(),
                                            kind: ItemKind::Notice { kind: NoticeKind::Thought, text: text.to_owned() },
                                        },
                                    );
                                }
                            }
                            AssistantPartKind::Text(t) => {
                                let markdown = t.display_text();
                                if !markdown.is_empty() {
                                    out.insert(
                                        ItemId { offset: msg.offset, block: base },
                                        Item {
                                            timestamp: ts.clone(),
                                            kind: ItemKind::Assistant { markdown: markdown.to_owned(), thought: false },
                                        },
                                    );
                                }
                            }
                            AssistantPartKind::Tool(tool) => {
                                for (sub, item) in tool.project(ts.clone()).into_iter().enumerate() {
                                    if sub < PART_BLOCK_STRIDE {
                                        out.insert(ItemId { offset: msg.offset, block: base + sub }, item);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(err) = &a.error {
                        let kind = if err.aborted { NoticeKind::Interrupted } else { NoticeKind::ApiError };
                        let block = a.next_slot * PART_BLOCK_STRIDE;
                        out.insert(
                            ItemId { offset: msg.offset, block },
                            Item { timestamp: ts, kind: ItemKind::Notice { kind, text: err.message.clone() } },
                        );
                    }
                }
                MessageBody::Idle { outcome, error } => {
                    if outcome != "succeeded" && !prev_assistant_had_error {
                        let (kind, text) = if outcome == "interrupted" {
                            (
                                NoticeKind::Interrupted,
                                error
                                    .as_ref()
                                    .map(|e| e.message.clone())
                                    .unwrap_or_else(|| "Turn interrupted".to_owned()),
                            )
                        } else {
                            (
                                NoticeKind::ApiError,
                                error.as_ref().map(|e| e.message.clone()).unwrap_or_else(|| "Turn failed".to_owned()),
                            )
                        };
                        out.insert(
                            ItemId { offset: msg.offset, block: 0 },
                            Item { timestamp: ts, kind: ItemKind::Notice { kind, text } },
                        );
                    }
                    prev_assistant_had_error = false;
                }
                MessageBody::Control => {}
            }
        }
        out
    }

    // ---- Internal helpers ----------------------------------------------------------------------

    fn next_append_offset(&self) -> u64 {
        self.messages.last().map_or(INITIAL_OFFSET_BASE, |m| m.offset.saturating_add(OFFSET_STRIDE))
    }

    fn push_message(&mut self, msg: StoredMessage) {
        self.index.insert(msg.id.clone(), self.messages.len());
        self.messages.push(msg);
        self.dirty = true;
        self.recompute_bytes_and_trim();
    }

    fn assistant_mut(&mut self, id: &str) -> Option<&mut AssistantMessage> {
        let &idx = self.index.get(id)?;
        match &mut self.messages[idx].body {
            MessageBody::Assistant(a) => Some(a),
            _ => None,
        }
    }

    fn ensure_assistant(&mut self, id: &str, created_ms: Option<i64>) -> &mut AssistantMessage {
        let seq = self.bump_seq();
        self.assistant_entry(id, created_ms, Some(seq))
    }

    // Offset-free deltas can be discarded. Only advance the message revision
    // after append_delta confirms that the text actually changed.
    fn assistant_entry(&mut self, id: &str, created_ms: Option<i64>, revision: Option<u64>) -> &mut AssistantMessage {
        if !self.index.contains_key(id) {
            let offset = self.next_append_offset();
            self.push_message(StoredMessage {
                id: id.to_owned(),
                offset,
                created_ms,
                body: MessageBody::Assistant(AssistantMessage::default()),
                mutated_at: 0,
            });
        }
        let idx = self.index[id];
        if let Some(seq) = revision {
            self.messages[idx].mutated_at = seq;
        }
        if self.messages[idx].created_ms.is_none() {
            self.messages[idx].created_ms = created_ms;
        }
        if !matches!(self.messages[idx].body, MessageBody::Assistant(_)) {
            self.messages[idx].body = MessageBody::Assistant(AssistantMessage::default());
        }
        match &mut self.messages[idx].body {
            MessageBody::Assistant(a) => a,
            _ => unreachable!(),
        }
    }

    fn rebuild_index(&mut self) {
        self.index.clear();
        for (i, m) in self.messages.iter().enumerate() {
            self.index.insert(m.id.clone(), i);
        }
    }

    fn recompute_bytes_and_trim(&mut self) {
        // 1. Bound part count inside every assistant message so one turn cannot accumulate
        // unbounded parts or projection work.
        for msg in &mut self.messages {
            if let MessageBody::Assistant(a) = &mut msg.body
                && a.parts.len() > MAX_PARTS_PER_MESSAGE
            {
                let drop_count = a.parts.len() - MAX_PARTS_PER_MESSAGE;
                a.parts.drain(0..drop_count);
                a.parts_truncated = true;
                self.links_changed = true;
                self.dirty = true;
            }
        }

        // Release the oldest picture buffers before evicting any rows. A
        // server page can be the entire history and have no earlier cursor.
        let mut total: usize = self.messages.iter().map(StoredMessage::approx_bytes).sum();
        for msg in &mut self.messages {
            if total <= CHAT_MEMORY_BUDGET {
                break;
            }
            let MessageBody::User { text } = &mut msg.body else { continue };
            if text.picture_bytes() == 0 {
                continue;
            }
            for picture in std::sync::Arc::make_mut(&mut text.pictures) {
                if total <= CHAT_MEMORY_BUDGET {
                    break;
                }
                let Some(size) = picture.bytes().map(<[u8]>::len) else { continue };
                if tempfile::tempfile().and_then(|file| picture.spill(file)).is_err() {
                    // No space for recovery. Keep the caption and make the loss
                    // visible instead of turning a warning into user input.
                    total -= text.picture_bytes();
                    text.omit_pictures();
                    break;
                }
                total -= size;
                self.dirty = true;
            }
        }
        let mut evicted = 0usize;
        while total > CHAT_MEMORY_BUDGET && self.messages.len().saturating_sub(evicted) > 1 {
            total = total.saturating_sub(self.messages[evicted].approx_bytes());
            evicted += 1;
        }
        if evicted > 0 {
            self.links_changed = true;
            self.messages.drain(0..evicted);
            self.rebuild_index();
            self.evicted_for_budget = true;
            self.dirty = true;
        }

        // 3. Enforce aggregate byte budget even on the newest/sole remaining message.
        if total > CHAT_MEMORY_BUDGET
            && let Some(last) = self.messages.last_mut()
            && let MessageBody::Assistant(a) = &mut last.body
        {
            while total > CHAT_MEMORY_BUDGET && a.parts.len() > 1 {
                let removed = a.parts.remove(0);
                total = total.saturating_sub(removed.approx_bytes());
                a.parts_truncated = true;
                self.links_changed = true;
                self.evicted_for_budget = true;
                self.dirty = true;
            }
            if a.parts_truncated && a.parts.first().is_some_and(|p| p.slot == 0) {
                for p in &mut a.parts {
                    p.slot = p.slot.saturating_add(1);
                }
                a.next_slot = a.next_slot.saturating_add(1);
                self.dirty = true;
            }
            total = self.messages.iter().map(StoredMessage::approx_bytes).sum();
        }
        self.total_bytes = total;
    }
}

/// Assigns strictly increasing offsets to `None` slots in `anchors` without changing any `Some`
/// anchor offset. Returns `None` if there isn't enough integer space between two anchors.
fn assign_between_anchors(anchors: &[Option<u64>], min_bound: Option<u64>) -> Option<Vec<u64>> {
    let mut out = vec![0u64; anchors.len()];
    let mut i = 0;
    while i < anchors.len() {
        if let Some(off) = anchors[i] {
            out[i] = off;
            i += 1;
            continue;
        }
        // Run of `None` entries from `i..j`.
        let start = i;
        while i < anchors.len() && anchors[i].is_none() {
            i += 1;
        }
        let end = i;
        let count = (end - start) as u64;
        let left = if start > 0 { Some(out[start - 1]) } else { min_bound };
        let right = if end < anchors.len() { anchors[end] } else { None };
        match (left, right) {
            (Some(l), Some(r)) => {
                let gap = r.checked_sub(l)?;
                if gap <= count {
                    return None;
                }
                let step = gap / (count + 1);
                for k in 0..count {
                    out[start + k as usize] = l + step * (k + 1);
                }
            }
            (None, Some(r)) => {
                let needed = count.checked_mul(OFFSET_STRIDE)?;
                if r <= needed {
                    // Tight room before first anchor: try step = 1.
                    if r <= count {
                        return None;
                    }
                    let base = r - count;
                    for k in 0..count {
                        out[start + k as usize] = base + k;
                    }
                } else {
                    let base = r - needed;
                    for k in 0..count {
                        out[start + k as usize] = base + k * OFFSET_STRIDE;
                    }
                }
            }
            (Some(l), None) => {
                for k in 0..count {
                    out[start + k as usize] = l.checked_add((k + 1).checked_mul(OFFSET_STRIDE)?)?;
                }
            }
            (None, None) => {
                for k in 0..count {
                    out[start + k as usize] = INITIAL_OFFSET_BASE + k * OFFSET_STRIDE;
                }
            }
        }
    }
    Some(out)
}

// ---- Wire message parsing & merging ------------------------------------------------------------

enum ParsedWireBody {
    User {
        text: PromptText,
    },
    Synthetic {
        kind: NoticeKind,
        text: String,
    },
    Assistant {
        parts: Vec<(PartKey, ParsedWirePart)>,
        finished: bool,
        error: Option<StepError>,
        model: Option<ModelRef>,
        tokens: Option<TokenBreakdown>,
        cost_nanos: Option<u64>,
    },
    Idle {
        outcome: String,
        error: Option<StepError>,
    },
    Compaction {
        text: String,
        completed: bool,
    },
    Control,
}

enum ParsedWirePart {
    Reasoning { text: String, completed: bool },
    Text { text: String },
    Tool(Box<ToolPart>),
}

struct ParsedWireMessage {
    id: String,
    created_ms: Option<i64>,
    body: ParsedWireBody,
}

pub(super) fn valid_history(body: &Value) -> bool {
    body.get("data")
        .and_then(Value::as_array)
        .is_some_and(|rows| rows.is_empty() || rows.iter().any(|row| parse_wire_message(row).is_some()))
}

fn parse_wire_message(value: &Value) -> Option<ParsedWireMessage> {
    let obj = value.as_object()?;
    let id = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let created_ms = obj.get("time").and_then(|t| t.get("created")).and_then(Value::as_i64);
    let ty = obj.get("type").and_then(Value::as_str)?;
    let body = match ty {
        "user" => {
            let mut text = PromptText::read(if value["text"].is_string() { value } else { &value["payload"] });
            if text.len() > MAX_PART_TEXT_BYTES {
                text.full = bound_part_text(&text);
                text.pastes.clear();
            }
            ParsedWireBody::User { text }
        }
        "synthetic" => {
            let (kind, text) = format_synthetic_message(value);
            ParsedWireBody::Synthetic { kind, text }
        }
        "assistant" => {
            let finished = obj.get("finish").is_some_and(|v| !v.is_null())
                || obj.get("time").and_then(|t| t.get("completed")).is_some_and(|v| !v.is_null());
            let error = obj.get("error").filter(|v| !v.is_null()).and_then(parse_step_error);
            let model = obj.get("model").and_then(parse_model_ref);
            let tokens = obj.get("tokens").and_then(parse_token_breakdown);
            let cost_nanos = obj.get("cost").and_then(parse_cost_nanos);
            let mut parts = Vec::new();
            let mut reasoning_ord = 0usize;
            let mut text_ord = 0usize;
            if let Some(content) = obj.get("content").and_then(Value::as_array) {
                for item in content {
                    let Some(pt) = item.get("type").and_then(Value::as_str) else { continue };
                    match pt {
                        "reasoning" => {
                            let text = item.get("text").and_then(Value::as_str).unwrap_or("").to_owned();
                            let completed = finished
                                || item.get("time").and_then(|t| t.get("completed")).is_some_and(|v| !v.is_null());
                            parts.push((
                                PartKey::Reasoning(reasoning_ord),
                                ParsedWirePart::Reasoning { text, completed },
                            ));
                            reasoning_ord += 1;
                        }
                        "text" => {
                            let text = item.get("text").and_then(Value::as_str).unwrap_or("").to_owned();
                            parts.push((PartKey::Text(text_ord), ParsedWirePart::Text { text }));
                            text_ord += 1;
                        }
                        "tool" => {
                            if let Some(tool) = ToolPart::from_snapshot(item) {
                                let key = PartKey::Tool(tool.id.clone());
                                parts.push((key, ParsedWirePart::Tool(Box::new(tool))));
                            }
                        }
                        _ => {}
                    }
                }
            }
            ParsedWireBody::Assistant { parts, finished, error, model, tokens, cost_nanos }
        }
        "idle" => {
            let outcome = obj.get("outcome").and_then(Value::as_str).unwrap_or("succeeded").to_owned();
            let error = obj.get("error").filter(|v| !v.is_null()).and_then(parse_step_error);
            ParsedWireBody::Idle { outcome, error }
        }
        "compaction" | "compact" | "summary" => {
            let summary_or_text = obj
                .get("summary")
                .or_else(|| obj.get("description"))
                .or_else(|| obj.get("text"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            let completed = ty != "compaction"
                || summary_or_text.is_some()
                || obj.get("time").and_then(|t| t.get("completed")).is_some_and(|v| !v.is_null());
            let text = summary_or_text.unwrap_or("Conversation compacted.");
            ParsedWireBody::Compaction { text: bound_part_text(text), completed }
        }
        "system" => {
            let notice = obj.get("metadata").and_then(|m| m.get("notice")).and_then(Value::as_str);
            if notice == Some("compaction") {
                let text = obj
                    .get("description")
                    .or_else(|| obj.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("Conversation compacted.");
                ParsedWireBody::Compaction { text: bound_part_text(text), completed: true }
            } else {
                // Instructions updates and similar system notices stay out of the conversation
                // so live SSE and snapshots project identically.
                ParsedWireBody::Control
            }
        }
        "agent-switched" | "model-switched" => ParsedWireBody::Control,
        // Unknown message types are ignored without breaking.
        _ => ParsedWireBody::Control,
    };
    Some(ParsedWireMessage { id, created_ms, body })
}

fn wire_to_stored(wire: ParsedWireMessage, offset: u64, current_gen: u64) -> StoredMessage {
    let mut msg = StoredMessage {
        id: wire.id.clone(),
        offset,
        created_ms: wire.created_ms,
        body: MessageBody::Control,
        mutated_at: 0,
    };
    merge_wire_into_stored(&mut msg, wire, current_gen);
    msg
}

/// True when the message's parts were numbered again ([`merge_wire_into_stored`]).
fn merge_snapshot_row(
    stored: &mut StoredMessage,
    wire: ParsedWireMessage,
    generation: u64,
    preserve: Option<u64>,
) -> bool {
    if !preserve.is_some_and(|seq| stored.mutated_at > seq) {
        return merge_wire_into_stored(stored, wire, generation);
    }
    // A different part (for instance a tool) advanced during this read.
    // Fill only open gaps without rolling back those newer parts or an end event.
    let (MessageBody::Assistant(local), ParsedWireBody::Assistant { parts, finished, .. }) =
        (&mut stored.body, wire.body)
    else {
        return false;
    };
    if !local.has_gapped_open_part() {
        return false;
    }
    for (key, part) in parts {
        let Some(existing) = local.parts.iter_mut().find(|p| p.key == key) else { continue };
        let stream = match &mut existing.kind {
            AssistantPartKind::Reasoning(t) | AssistantPartKind::Text(t) if t.gapped && !t.ended => t,
            _ => continue,
        };
        match part {
            ParsedWirePart::Reasoning { text, completed } => {
                stream.apply_snapshot(&text, completed || finished, generation)
            }
            ParsedWirePart::Text { text } => stream.apply_snapshot(&text, finished, generation),
            ParsedWirePart::Tool(_) => continue,
        };
    }
    false
}

/// Merges `wire` into `stored`. True when an assistant message's existing parts had to be
/// numbered again (a part the snapshot holds before them was missing): their ids now name other
/// parts, which the window must not take for the same ones.
fn merge_wire_into_stored(stored: &mut StoredMessage, wire: ParsedWireMessage, current_gen: u64) -> bool {
    if wire.created_ms.is_some() {
        stored.created_ms = wire.created_ms;
    }
    match wire.body {
        ParsedWireBody::User { text } => {
            stored.body = MessageBody::User { text };
        }
        ParsedWireBody::Synthetic { kind, text } => {
            stored.body = MessageBody::Synthetic { kind, text };
        }
        ParsedWireBody::Compaction { text, completed } => {
            stored.body = MessageBody::Compaction { text, completed };
        }
        ParsedWireBody::Idle { outcome, error } => {
            stored.body = MessageBody::Idle { outcome, error };
        }
        ParsedWireBody::Control => {
            stored.body = MessageBody::Control;
        }
        ParsedWireBody::Assistant { mut parts, finished, error, model, tokens, cost_nanos } => {
            if !matches!(stored.body, MessageBody::Assistant(_)) {
                stored.body = MessageBody::Assistant(AssistantMessage::default());
            }
            let MessageBody::Assistant(a) = &mut stored.body else { unreachable!() };
            a.finished = finished;
            a.error = error;
            if model.is_some() {
                a.model = model;
            }
            if tokens.is_some() {
                a.tokens = tokens;
            }
            if cost_nanos.is_some() {
                a.cost_nanos = cost_nanos;
            }
            if parts.len() > MAX_PARTS_PER_MESSAGE {
                let drop_count = parts.len() - MAX_PARTS_PER_MESSAGE;
                parts.drain(0..drop_count);
                a.parts_truncated = true;
            }
            let min_slot = usize::from(a.parts_truncated);

            // Preserve existing part slots whenever snapshot parts appear in the same relative
            // order; otherwise rebuild slots for this assistant message only (no full reset).
            let mut old_parts: HashMap<PartKey, AssistantPart> =
                a.parts.drain(..).map(|p| (p.key.clone(), p)).collect();
            let mut prev_slot: Option<usize> = None;
            let mut slots_ok = true;
            let mut candidate_slots = Vec::with_capacity(parts.len());
            for (key, _) in &parts {
                if let Some(old) = old_parts.get(key) {
                    if old.slot < min_slot || prev_slot.is_some_and(|p| old.slot <= p) {
                        slots_ok = false;
                    }
                    prev_slot = Some(old.slot);
                    candidate_slots.push(Some(old.slot));
                } else {
                    candidate_slots.push(None);
                }
            }
            if slots_ok {
                let mut next_slot = a.next_slot.max(min_slot);
                // Ensure any new part placed *between* existing slots doesn't violate order;
                // if a new part sits before an already-assigned higher slot, just renumber this
                // message's slots cleanly.
                let mut last_assigned: Option<usize> = None;
                let mut resolved = Vec::with_capacity(parts.len());
                let mut needs_renumber = false;
                for (idx, maybe_slot) in candidate_slots.iter().enumerate() {
                    if let Some(s) = *maybe_slot {
                        resolved.push(s);
                        last_assigned = Some(s);
                    } else if candidate_slots[idx + 1..].iter().any(Option::is_some) {
                        needs_renumber = true;
                        break;
                    } else {
                        let s = next_slot.max(last_assigned.map_or(min_slot, |l| l + 1));
                        next_slot = s + 1;
                        resolved.push(s);
                        last_assigned = Some(s);
                    }
                }
                if !needs_renumber {
                    a.next_slot = next_slot;
                    for ((key, wpart), slot) in parts.into_iter().zip(resolved) {
                        let part = merge_wire_part(old_parts.remove(&key), key, slot, wpart, finished, current_gen);
                        a.parts.push(part);
                    }
                    return false;
                }
            }
            // Fallback: renumber slots for this single assistant message cleanly.
            a.next_slot = min_slot + parts.len();
            let mut moved = false;
            for (i, (key, wpart)) in parts.into_iter().enumerate() {
                let slot = min_slot + i;
                let old = old_parts.remove(&key);
                moved |= old.as_ref().is_some_and(|old| old.slot != slot);
                let part = merge_wire_part(old, key, slot, wpart, finished, current_gen);
                a.parts.push(part);
            }
            return moved;
        }
    }
    false
}

fn merge_wire_part(
    existing: Option<AssistantPart>,
    key: PartKey,
    slot: usize,
    wire: ParsedWirePart,
    msg_finished: bool,
    current_gen: u64,
) -> AssistantPart {
    match wire {
        ParsedWirePart::Reasoning { text, completed } => {
            let mut stream = match existing.map(|p| p.kind) {
                Some(AssistantPartKind::Reasoning(t)) => t,
                _ => TextStreamPart::new(None),
            };
            stream.apply_snapshot(&text, completed || msg_finished, current_gen);
            AssistantPart { key, slot, kind: AssistantPartKind::Reasoning(stream) }
        }
        ParsedWirePart::Text { text } => {
            let mut stream = match existing.map(|p| p.kind) {
                Some(AssistantPartKind::Text(t)) => t,
                _ => TextStreamPart::new(None),
            };
            stream.apply_snapshot(&text, msg_finished, current_gen);
            AssistantPart { key, slot, kind: AssistantPartKind::Text(stream) }
        }
        ParsedWirePart::Tool(mut tool) => {
            // Preserve live inner_calls if a mid-stream snapshot somehow lacked them.
            if tool.inner_calls.is_empty()
                && let Some(AssistantPart { kind: AssistantPartKind::Tool(prev), .. }) = existing
                && !prev.inner_calls.is_empty()
                && matches!(tool.status, WireToolStatus::Streaming | WireToolStatus::Running)
            {
                tool.inner_calls = prev.inner_calls;
            }
            AssistantPart { key, slot, kind: AssistantPartKind::Tool(tool) }
        }
    }
}

fn parse_step_error(error: &Value) -> Option<StepError> {
    let err_type = error.get("type").and_then(Value::as_str).unwrap_or("");
    let aborted = err_type == "aborted";
    let message = extract_error_text(error)
        .unwrap_or_else(|| if aborted { "Step interrupted".to_owned() } else { "Step failed".to_owned() });
    Some(StepError { aborted, message: truncate_output(&message) })
}

fn format_synthetic_payload(item: &Value) -> (NoticeKind, String) {
    let payload = item.get("payload").unwrap_or(item);
    format_synthetic_message(payload)
}

fn format_synthetic_message(obj: &Value) -> (NoticeKind, String) {
    let meta = obj.get("metadata").and_then(Value::as_object);
    if meta.and_then(|m| m.get("source")).and_then(Value::as_str) == Some("subagent") {
        let agent = meta.and_then(|m| m.get("agent")).and_then(Value::as_str).unwrap_or("Subagent");
        let state = meta.and_then(|m| m.get("state")).and_then(Value::as_str).unwrap_or("completed");
        let desc = obj.get("description").and_then(Value::as_str).filter(|s| !s.is_empty());
        let text = match desc {
            Some(d) => format!("{agent} ({state}): {d}"),
            None => format!("{agent} ({state})"),
        };
        return (NoticeKind::TaskNotification, truncate_bytes(&text, 4096));
    }
    let text = obj
        .get("description")
        .or_else(|| obj.get("text"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("System message");
    (NoticeKind::Info, truncate_bytes(text, 4096))
}

fn bound_part_text(text: &str) -> String {
    super::tools::truncate_with_suffix(text, MAX_PART_TEXT_BYTES, PART_TRUNCATED_SUFFIX)
}

/// Formats Unix epoch milliseconds into an ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SSZ`) without
/// using any system clock, so `claude_switch_core::transcript::timestamp_ms` parses it back.
pub(super) fn format_epoch_ms(ms: i64) -> Option<String> {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days)?;
    if !(1970..=9999).contains(&year) {
        return None;
    }
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    Some(format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"))
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> `(year, month, day)`).
fn civil_from_days(z: i64) -> Option<(i64, u32, u32)> {
    let z = z.checked_add(719_468)?;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    Some((year, m as u32, d as u32))
}

#[cfg(test)]
mod tag_tests {
    use super::*;

    #[test]
    fn counts_the_filtered_copy_before_projection() {
        let mut chat = Conversation::default();
        let raw = format!("§1§ {}", "x".repeat(1024));
        chat.on_text_ended("a", 0, false, &raw, None);
        let bytes = chat.total_bytes();
        assert!(bytes >= raw.len() + 1024);
        chat.take_update().unwrap();
        assert_eq!(chat.total_bytes(), bytes);
    }

    #[test]
    fn truncation_hides_cut_tags_in_deltas_and_snapshots() {
        for (stream, partial) in [(true, "§12"), (false, "[dropped §12")] {
            let limit = if stream { MAX_PART_TEXT_BYTES } else { MAX_PART_TEXT_BYTES - PART_TRUNCATED_SUFFIX.len() };
            let prefix = "x".repeat(limit - partial.len());
            let raw = format!("{prefix}{partial}345§]{}", "y".repeat(100));
            let mut part = TextStreamPart::new(Some(1));
            if stream {
                part.append_delta(1, &raw);
                part.finish();
            } else {
                part.apply_snapshot(&raw, true, 1);
            }
            assert_eq!(part.text.strip_suffix(PART_TRUNCATED_SUFFIX).unwrap().len(), limit);
            assert!(part.display_text().strip_suffix(PART_TRUNCATED_SUFFIX).unwrap() == prefix);
        }
    }
}
