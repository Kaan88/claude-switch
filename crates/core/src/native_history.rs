//! Single typed reader for effective native agent transcripts (`Cause A`).
//!
//! Replays `native-agent` operations (`cut`, `replace` with byte-offset validation, `visibility`,
//! `initial-environment`), hidden native records, steering/task-notification metadata, token usage,
//! and coherent `(model, nativeEndpoint, nativeEndpointId)` pairs from parsed JSON records —
//! never by raw marker-byte substring matching.
//!
//! Shared by conversation search (`fulltext`), details statistics (`stats`), session scanning
//! (`sessions`), handover delivery verification (`handed_over`), and transcript handovers.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::transcript::LineKind;

/// Record `type` written by `claude_switch_agent::History` for native operations and hidden messages.
pub const OWN_TYPE: &str = "native-agent";
/// Record `version` written on native `user` and `assistant` conversation messages.
pub const VERSION: &str = "claude-switch-native";

/// Maximum single line accepted while streaming (48 MiB, matching `transcript::handover`).
const MAX_LINE: usize = 48 * 1024 * 1024;
/// Maximum JSON structure budget per normal record (compaction `replace` records may exceed this).
const STRUCTURE_BUDGET: usize = 65_536;

/// Model and endpoint identity captured together from a single record so switching endpoints or
/// models never combines a newer model with an older endpoint.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndpointRecord {
    pub model: Option<String>,
    pub endpoint: Option<String>,
    pub endpoint_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
}

impl Usage {
    fn from_claude_json(v: &Value) -> Self {
        let Some(u) = v.as_object() else { return Self::default() };
        Self {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64),
            output_tokens: u.get("output_tokens").and_then(Value::as_u64),
            reasoning_tokens: u.get("reasoning_tokens").and_then(Value::as_u64),
            cache_read_input_tokens: u.get("cache_read_input_tokens").and_then(Value::as_u64),
            cache_creation_input_tokens: u.get("cache_creation_input_tokens").and_then(Value::as_u64),
        }
    }

    fn from_native_json(v: &Value) -> Self {
        let Some(u) = v.as_object() else { return Self::default() };
        Self {
            input_tokens: u.get("inputTokens").and_then(Value::as_u64),
            output_tokens: u.get("outputTokens").and_then(Value::as_u64),
            reasoning_tokens: u.get("reasoningTokens").and_then(Value::as_u64),
            cache_read_input_tokens: u.get("cacheReadTokens").and_then(Value::as_u64),
            cache_creation_input_tokens: u.get("cacheWriteTokens").and_then(Value::as_u64),
        }
    }

    fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.reasoning_tokens.is_none()
            && self.cache_read_input_tokens.is_none()
            && self.cache_creation_input_tokens.is_none()
    }

    fn to_claude_json(&self) -> Option<Value> {
        if self.is_empty() {
            return None;
        }
        let mut map = serde_json::Map::new();
        if let Some(v) = self.input_tokens {
            map.insert("input_tokens".into(), json!(v));
        }
        if let Some(v) = self.output_tokens {
            map.insert("output_tokens".into(), json!(v));
        }
        if let Some(v) = self.reasoning_tokens {
            map.insert("reasoning_tokens".into(), json!(v));
        }
        if let Some(v) = self.cache_read_input_tokens {
            map.insert("cache_read_input_tokens".into(), json!(v));
        }
        if let Some(v) = self.cache_creation_input_tokens {
            map.insert("cache_creation_input_tokens".into(), json!(v));
        }
        Some(Value::Object(map))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

/// One effective message in a native transcript after replaying `cut`, `replace`, and `visibility`.
#[derive(Clone, Debug)]
pub struct EffectiveMessage {
    pub id: Option<String>,
    pub role: Role,
    /// Normalized Claude-shape `message` JSON (`role`, `content`, optional `id`, `model`, `usage`).
    pub message: Value,
    pub user_visible: bool,
    pub agent_visible: bool,
    pub is_api_error: bool,
    pub is_compact_summary: bool,
    pub is_steering: bool,
    pub is_task_notification: bool,
    pub usage: Usage,
    pub endpoint: EndpointRecord,
}

impl EffectiveMessage {
    /// Concatenated plain text of all `text` blocks in `self.message["content"]`.
    pub fn plain_text(&self) -> String {
        content_plain_text(&self.message["content"])
    }

    /// True when the message contains only `tool_result` blocks (a tool return, not a user prompt).
    pub fn is_tool_result_only(&self) -> bool {
        self.message["content"]
            .as_array()
            .is_some_and(|blocks| !blocks.is_empty() && blocks.iter().all(|b| b["type"] == "tool_result"))
    }

    /// True when the assistant message contains at least one `tool_use` block.
    pub fn has_tool_use(&self) -> bool {
        self.message["content"].as_array().is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_use"))
    }
}

/// Complete effective state of a native transcript after one typed replay pass.
#[derive(Clone, Debug, Default)]
pub struct EffectiveHistory {
    pub is_native: bool,
    pub cwd: Option<PathBuf>,
    pub branch: Option<String>,
    /// Most recent coherent `(model, endpoint, endpoint_id)` from the latest non-error assistant
    /// record, or from `initial-environment` before the first assistant reply.
    pub latest_endpoint: EndpointRecord,
    pub messages: Vec<EffectiveMessage>,
    pub compacted: bool,
    pub custom_title: Option<String>,
    pub ai_title: Option<String>,
    pub saw_conversation_record: bool,
    pub valid_lines: usize,
}

/// Typed predicate: true when parsed JSON `v` belongs to a native agent transcript.
pub fn is_native_value(v: &Value) -> bool {
    v.get("type").and_then(Value::as_str) == Some(OWN_TYPE)
        || v.get("version").and_then(Value::as_str) == Some(VERSION)
        || v.get("native").is_some_and(Value::is_object)
}

/// Incremental typed replayer for native transcripts.
#[derive(Default)]
pub struct Accumulator {
    state: EffectiveHistory,
    /// Endpoint metadata from `initial-environment`, used as fallback when all turns are cut.
    initial_endpoint: EndpointRecord,
    /// Most recent explicit `endpoint-selected` op (or assistant record after one), which persists
    /// the user's selected service across both API errors and undo cuts (Section 5).
    selected_endpoint: Option<EndpointRecord>,
}

impl Accumulator {
    pub fn new() -> Self {
        Self::default()
    }

    fn recompute_latest_endpoint(&mut self) {
        if let Some(selected) = &self.selected_endpoint {
            self.state.latest_endpoint = selected.clone();
            return;
        }
        if let Some(surviving) = self.state.messages.iter().rev().find(|m| m.endpoint.model.is_some()) {
            self.state.latest_endpoint = surviving.endpoint.clone();
            return;
        }
        self.state.latest_endpoint = self.initial_endpoint.clone();
    }

    /// Parses and feeds a single complete JSONL line starting at `line_offset` bytes from BOF.
    /// Malformed/torn JSON lines are ignored (matching `claude_switch_agent::History`).
    pub fn feed_line(&mut self, bytes: &[u8], line_offset: u64) -> io::Result<()> {
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        // Only reject oversized non-replace records on structure budget; compaction `replace`
        // snapshots legitimately embed a full conversation array.
        let value: Value = match serde_json::from_slice::<Value>(bytes) {
            Ok(v) if v.is_object() => v,
            _ => return Ok(()),
        };
        self.state.valid_lines += 1;
        let is_replace = value.get("type").and_then(Value::as_str) == Some(OWN_TYPE)
            && value.get("op").and_then(Value::as_str) == Some("replace");
        if !is_replace && !bounded_structure(bytes, STRUCTURE_BUDGET) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Conversation record exceeds the JSON structure budget",
            ));
        }
        self.feed_value(value, line_offset);
        Ok(())
    }

    /// Feeds an already-parsed JSON object at `line_offset` bytes from BOF.
    pub fn feed_value(&mut self, v: Value, line_offset: u64) {
        if is_native_value(&v) {
            self.state.is_native = true;
        }
        let is_user = match v.get("type").and_then(Value::as_str) {
            Some("custom-title") => {
                if let Some(t) = v.get("customTitle").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                    self.state.custom_title = Some(t.to_owned());
                }
                return;
            }
            Some("ai-title") => {
                if let Some(t) = v.get("aiTitle").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                    self.state.ai_title = Some(t.to_owned());
                }
                return;
            }
            Some(OWN_TYPE) => {
                self.feed_native_op(v, line_offset);
                return;
            }
            Some("user") => true,
            Some("assistant") => false,
            _ => return,
        };
        self.feed_message_record(if is_user { "user" } else { "assistant" }, v);
    }

    fn feed_native_op(&mut self, v: Value, line_offset: u64) {
        self.state.is_native = true;
        if let Some(op) = v.get("op").and_then(Value::as_str) {
            match op {
                "initial-environment" => {
                    if let Some(b) = v.get("branch").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        self.state.branch = Some(b.to_owned());
                    }
                    let ep = v.get("nativeEndpoint").and_then(Value::as_str).filter(|s| !s.is_empty());
                    let eid = v.get("nativeEndpointId").and_then(Value::as_str).filter(|s| !s.is_empty());
                    if ep.is_some() || eid.is_some() {
                        self.initial_endpoint = EndpointRecord {
                            model: None,
                            endpoint: ep.map(str::to_owned),
                            endpoint_id: eid.map(str::to_owned),
                        };
                        if self.selected_endpoint.is_none() && self.state.latest_endpoint.model.is_none() {
                            self.state.latest_endpoint = self.initial_endpoint.clone();
                        }
                    }
                }
                "endpoint-selected" => {
                    let model = v.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
                    let ep =
                        v.get("nativeEndpoint").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
                    let eid =
                        v.get("nativeEndpointId").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
                    if model.is_some() || ep.is_some() || eid.is_some() {
                        let rec = EndpointRecord { model, endpoint: ep, endpoint_id: eid };
                        self.selected_endpoint = Some(rec.clone());
                        self.state.latest_endpoint = rec;
                    }
                }
                "start" => {
                    if let Some(c) = v.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        self.state.cwd = Some(PathBuf::from(c));
                    }
                }
                "cut" => {
                    if !crate::transcript::native_record_at(&v, line_offset) {
                        return;
                    }
                    if let Some(before) = v.get("before").and_then(Value::as_str)
                        && let Some(pos) = self.state.messages.iter().position(|m| m.id.as_deref() == Some(before))
                    {
                        self.state.messages.truncate(pos);
                        self.recompute_latest_endpoint();
                    }
                }
                "replace" => {
                    if !crate::transcript::native_record_at(&v, line_offset) {
                        return;
                    }
                    self.state.messages.clear();
                    let mut saw_compaction = false;
                    for raw_msg in v.get("conversation").and_then(Value::as_array).into_iter().flatten() {
                        if let Some(em) = parse_native_message_object(raw_msg) {
                            if em.is_compact_summary {
                                saw_compaction = true;
                            }
                            self.state.messages.push(em);
                        }
                    }
                    self.state.compacted = saw_compaction;
                    self.recompute_latest_endpoint();
                }
                "visibility" => {
                    if let Some(target_id) = v.get("message_id").and_then(Value::as_str)
                        && let Some(msg) = self.state.messages.iter_mut().find(|m| m.id.as_deref() == Some(target_id))
                    {
                        if let Some(uv) = v.get("user_visible").and_then(Value::as_bool) {
                            msg.user_visible = uv;
                        }
                        if let Some(av) = v.get("agent_visible").and_then(Value::as_bool) {
                            msg.agent_visible = av;
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        // Hidden native message record (`{"type":"native-agent","native":{...}}` without `op`).
        if let Some(native) = v.get("native").filter(|n| n.is_object())
            && let Some(em) = parse_native_message_object(native)
        {
            if em.is_compact_summary {
                self.state.compacted = true;
            }
            self.state.messages.push(em);
        }
    }

    fn feed_message_record(&mut self, kind: &str, v: Value) {
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || !v.get("parent_tool_use_id").is_none_or(Value::is_null)
            || !v.get("parentToolUseId").is_none_or(Value::is_null)
        {
            return;
        }
        if let Some(c) = v.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.state.cwd = Some(PathBuf::from(c));
        }
        let Some(mut msg_val) = v.get("message").filter(|m| m.is_object()).cloned() else { return };
        self.state.saw_conversation_record = true;

        // Reconcile inline `native.content` references so tool requests/responses carrying provider
        // metadata appear alongside standard Claude-shape blocks.
        if let Some(native_content) = v.pointer("/native/content").and_then(Value::as_array)
            && native_content
                .iter()
                .any(|b| matches!(b.get("type").and_then(Value::as_str), Some("toolRequest" | "toolResponse")))
        {
            let mut shared = msg_val.get_mut("content").map(Value::take).unwrap_or(Value::Null);
            let merged: Vec<Value> = native_content
                .iter()
                .filter_map(|b| {
                    if let Some(index) = b.get("cc").and_then(Value::as_u64) {
                        return shared.get_mut(index as usize).map(Value::take);
                    }
                    native_block_to_claude(b)
                })
                .collect();
            msg_val["content"] = Value::Array(merged);
        }

        let role = if kind == "assistant" { Role::Assistant } else { Role::User };
        let native_meta = v.pointer("/native/metadata");
        let is_meta = v.get("isMeta").and_then(Value::as_bool) == Some(true);
        let user_visible = native_meta.and_then(|m| m.get("userVisible").and_then(Value::as_bool)).unwrap_or(!is_meta);
        let agent_visible = native_meta.and_then(|m| m.get("agentVisible").and_then(Value::as_bool)).unwrap_or(true);
        let is_api_error = v.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true);
        let is_compact_summary = v.get("isCompactSummary").and_then(Value::as_bool) == Some(true)
            || native_meta.and_then(|m| m.get("compactionSummary").and_then(Value::as_bool)) == Some(true);
        let is_steering = native_meta.and_then(|m| m.get("steer").and_then(Value::as_bool)) == Some(true);
        let is_task_notification = v.pointer("/origin/kind").and_then(Value::as_str) == Some("task-notification")
            || native_meta.and_then(|m| m.pointer("/operations/background/ids")).is_some_and(Value::is_array);

        let id = v
            .pointer("/native/id")
            .and_then(Value::as_str)
            .or_else(|| msg_val.get("id").and_then(Value::as_str))
            .map(str::to_owned);

        let usage = {
            let from_msg = Usage::from_claude_json(&msg_val["usage"]);
            if from_msg.is_empty() {
                native_meta.map(|m| Usage::from_native_json(&m["usage"])).unwrap_or_default()
            } else {
                from_msg
            }
        };
        if msg_val.get("usage").is_none()
            && let Some(u) = usage.to_claude_json()
        {
            msg_val["usage"] = u;
        }
        if msg_val.get("id").is_none()
            && let Some(id_str) = &id
        {
            msg_val["id"] = json!(id_str);
        }

        // Record coherent `(model, nativeEndpoint, nativeEndpointId)` on ALL assistant records,
        // including API errors (`is_api_error`), so switching services and receiving an error
        // still preserves the selected service on reopen (Section 5).
        let endpoint = if role == Role::Assistant {
            let model = msg_val.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
            let ep = v.get("nativeEndpoint").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
            let eid = v.get("nativeEndpointId").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
            let rec = EndpointRecord { model, endpoint: ep, endpoint_id: eid };
            if rec.model.is_some() {
                // Coherent atomic update: never marry a newer model to an earlier endpoint.
                self.state.latest_endpoint = rec.clone();
                if self.selected_endpoint.is_some() {
                    self.selected_endpoint = Some(rec.clone());
                }
            }
            rec
        } else {
            EndpointRecord::default()
        };

        if role == Role::Assistant && !is_api_error && !is_compact_summary {
            self.state.compacted = false;
        } else if is_compact_summary {
            self.state.compacted = true;
        }

        self.state.messages.push(EffectiveMessage {
            id,
            role,
            message: msg_val,
            user_visible,
            agent_visible,
            is_api_error,
            is_compact_summary,
            is_steering,
            is_task_notification,
            usage,
            endpoint,
        });
    }

    pub fn finish(self) -> EffectiveHistory {
        self.state
    }
}

/// Streams `input` through [`Accumulator`], ignoring an unterminated trailing line.
pub fn read(input: impl Read, cancelled: impl Fn() -> bool) -> io::Result<EffectiveHistory> {
    let mut reader = BufReader::with_capacity(64 * 1024, input);
    let mut acc = Accumulator::new();
    let mut line = Vec::new();
    let mut offset: u64 = 0;
    while !cancelled() {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        let line_start = offset;
        offset = offset.saturating_add(n as u64);
        if line.last() != Some(&b'\n') {
            // Unterminated final line: writer may still be appending.
            break;
        }
        if line.len() > MAX_LINE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "A transcript record exceeds 48 MiB"));
        }
        acc.feed_line(&line, line_start)?;
    }
    Ok(acc.finish())
}

/// Reads an entire native transcript file from disk through [`read`].
pub fn read_file(path: &Path) -> io::Result<EffectiveHistory> {
    let file = File::open(path)?;
    read(file, || false)
}

impl EffectiveHistory {
    /// Visible effective conversation records for full-text search (`fulltext`) and details
    /// statistics (`stats`), excluding undone, replaced, hidden (`userVisible == false`),
    /// API-error, compaction-summary, and background task-notification messages.
    pub(crate) fn visible_records(&self) -> Vec<(LineKind, Value)> {
        let mut out = Vec::with_capacity(self.messages.len() + usize::from(self.compacted));
        for msg in &self.messages {
            if msg.is_compact_summary {
                out.push((LineKind::System, json!({})));
                continue;
            }
            if !msg.user_visible || msg.is_api_error || msg.is_task_notification {
                continue;
            }
            let kind = match msg.role {
                Role::User => LineKind::User,
                Role::Assistant => LineKind::Assistant,
            };
            out.push((kind, msg.message.clone()));
        }
        out
    }

    /// First user prompt text (after replay and paste unwrapping), suitable for fallback titles.
    pub fn first_prompt(&self) -> Option<String> {
        for msg in &self.messages {
            if msg.role != Role::User
                || !msg.user_visible
                || msg.is_task_notification
                || msg.is_compact_summary
                || msg.is_tool_result_only()
            {
                continue;
            }
            let text = clean_prompt_text(&msg.plain_text());
            if !text.is_empty() {
                return Some(text);
            }
        }
        None
    }

    /// Last effective user prompt excerpt and whether the last effective turn has ended (awaiting
    /// user input rather than mid-turn or waiting on a tool result).
    pub fn last_prompt_and_turn_ended(&self) -> (String, bool) {
        let mut last_prompt = String::new();
        let mut turn_ended = false;
        let mut saw_activity = false;
        for msg in &self.messages {
            if !msg.user_visible || msg.is_task_notification || msg.is_compact_summary {
                continue;
            }
            match msg.role {
                Role::User => {
                    if msg.is_tool_result_only() {
                        turn_ended = false;
                        saw_activity = true;
                        continue;
                    }
                    let text = clean_prompt_text(&msg.plain_text());
                    if !text.is_empty() {
                        last_prompt = squeeze(&text, 120);
                        turn_ended = false;
                        saw_activity = true;
                    }
                }
                Role::Assistant => {
                    if msg.is_api_error {
                        turn_ended = true;
                        saw_activity = true;
                        continue;
                    }
                    turn_ended = !msg.has_tool_use();
                    saw_activity = true;
                }
            }
        }
        (last_prompt, saw_activity && turn_ended)
    }

    /// Digest of the first effective user prompt once answered by a non-error assistant reply.
    ///
    /// Replays all native `cut`, `replace`, and `visibility` operations first so an undone
    /// handover never counts as delivered. Accepts steering messages sent before the first answer
    /// finishes and follow-up turns after an initial API error (Blocker 1, Blocker 4).
    pub fn first_delivered_prompt(&self) -> Option<String> {
        let mut prompt: Option<String> = None;
        let mut answered = false;
        let mut saw_error_since_prompt = false;
        let mut skipped_clear = false;

        for msg in &self.messages {
            if !msg.user_visible || msg.is_task_notification || msg.is_compact_summary {
                continue;
            }
            match msg.role {
                Role::User if !answered => {
                    if msg.is_tool_result_only() {
                        continue;
                    }
                    let raw = msg.plain_text();
                    let leading = raw.trim_start();
                    if leading.starts_with("<command-name>") {
                        if prompt.is_none() && !skipped_clear && crate::transcript::local_clear(&raw) {
                            skipped_clear = true;
                            continue;
                        }
                        return None;
                    }
                    if leading.is_empty() || crate::prompt_clean::internal_prefix(leading) {
                        continue;
                    }
                    if prompt.is_none() {
                        if leading.starts_with("[Request interrupted by user") {
                            return None;
                        }
                        let unwrapped = crate::transcript::unwrap_pastes(&raw, crate::transcript::PasteEnvelope::User);
                        prompt = Some(crate::handed_over::prompt_digest(&unwrapped));
                    } else if msg.is_steering || saw_error_since_prompt {
                        // A steering message before the first answer completes, or a follow-up
                        // after an initial API error, does NOT invalidate the handover prompt!
                        continue;
                    } else {
                        // A brand-new unrelated prompt before any answer or error means the first
                        // prompt was abandoned without a reply.
                        return None;
                    }
                }
                Role::Assistant if prompt.is_some() => {
                    if msg.is_api_error {
                        saw_error_since_prompt = true;
                        continue;
                    }
                    if !msg.has_tool_use() && !msg.plain_text().trim().is_empty() {
                        answered = true;
                    }
                }
                _ => {}
            }
        }
        prompt.filter(|_| answered)
    }
}

fn parse_native_message_object(m: &Value) -> Option<EffectiveMessage> {
    let role = match m.get("role").and_then(Value::as_str)? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return None,
    };
    let meta = m.get("metadata");
    let user_visible = meta.and_then(|x| x.get("userVisible").and_then(Value::as_bool)).unwrap_or(true);
    let agent_visible = meta.and_then(|x| x.get("agentVisible").and_then(Value::as_bool)).unwrap_or(true);
    let is_compact_summary = meta.and_then(|x| x.get("compactionSummary").and_then(Value::as_bool)).unwrap_or(false);
    let is_steering = meta.and_then(|x| x.get("steer").and_then(Value::as_bool)).unwrap_or(false);
    let is_task_notification = meta.and_then(|x| x.pointer("/operations/background/ids")).is_some_and(Value::is_array);

    let mut blocks = Vec::new();
    let mut is_api_error = false;
    for item in m.get("content").and_then(Value::as_array).into_iter().flatten() {
        if item.get("type").and_then(Value::as_str) == Some("error") || item.get("error").is_some() {
            is_api_error = true;
            continue;
        }
        if let Some(b) = native_block_to_claude(item) {
            blocks.push(b);
        }
    }

    let id = m.get("id").and_then(Value::as_str).map(str::to_owned);
    let usage = meta.map(|x| Usage::from_native_json(&x["usage"])).unwrap_or_default();
    let mut message = json!({
        "role": if role == Role::Assistant { "assistant" } else { "user" },
        "content": blocks,
    });
    if let Some(id_str) = &id {
        message["id"] = json!(id_str);
    }
    if let Some(u) = usage.to_claude_json() {
        message["usage"] = u;
    }

    Some(EffectiveMessage {
        id,
        role,
        message,
        user_visible,
        agent_visible,
        is_api_error,
        is_compact_summary,
        is_steering,
        is_task_notification,
        usage,
        endpoint: EndpointRecord::default(),
    })
}

fn native_block_to_claude(b: &Value) -> Option<Value> {
    match b.get("type").and_then(Value::as_str) {
        Some("text") => {
            let text = b.get("text").and_then(Value::as_str)?;
            Some(json!({"type": "text", "text": text}))
        }
        Some("image") => Some(json!({"type": "image"})),
        Some("toolRequest") => {
            let id = b.get("id").and_then(Value::as_str).unwrap_or_default();
            let call = &b["toolCall"]["value"];
            Some(json!({
                "type": "tool_use",
                "id": id,
                "name": call["name"],
                "input": call["arguments"],
            }))
        }
        Some("toolResponse") => {
            let id = b.get("id").and_then(Value::as_str).unwrap_or_default();
            let result = &b["toolResult"]["value"];
            let parts: Vec<Value> = result
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    (p.get("type").and_then(Value::as_str) == Some("text"))
                        .then(|| p.get("text").and_then(Value::as_str))
                        .flatten()
                        .map(|t| json!({"type": "text", "text": t}))
                })
                .collect();
            Some(json!({
                "type": "tool_result",
                "tool_use_id": id,
                "is_error": result["isError"],
                "content": parts,
            }))
        }
        _ => {
            // Legacy/minimal shape without explicit `type` tag on `text`.
            b.get("text").and_then(Value::as_str).map(|t| json!({"type": "text", "text": t}))
        }
    }
}

fn content_plain_text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    let Some(arr) = content.as_array() else { return String::new() };
    let mut parts = Vec::new();
    for block in arr {
        if block.get("type").and_then(Value::as_str) == Some("text")
            && let Some(t) = block.get("text").and_then(Value::as_str)
        {
            parts.push(t);
        }
    }
    parts.join("\n")
}

fn clean_prompt_text(raw: &str) -> String {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() || crate::prompt_clean::internal_prefix(trimmed) {
        return String::new();
    }
    let unwrapped = crate::transcript::unwrap_pastes(raw, crate::transcript::PasteEnvelope::User);
    let cleaned: Vec<String> =
        crate::prompt_clean::prompt_blocks([unwrapped.as_ref()], crate::transcript::PasteEnvelope::User).collect();
    cleaned.join(" ").trim().to_owned()
}

fn squeeze(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                space = true;
            }
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        if out.chars().count() >= max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn bounded_structure(bytes: &[u8], limit: usize) -> bool {
    let (mut count, mut in_string, mut escaped) = (0usize, false, false);
    for &b in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'{' | b'[' | b',' => {
                    count += 1;
                    if count > limit {
                        return false;
                    }
                }
                _ => {}
            }
        }
    }
    true
}
