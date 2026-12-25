//! Keeping the endpoint's key out of what is written: a session's file, and the headless binary's
//! events and messages. An endpoint's error, or a file the model reads, may repeat it.
//!
//! In JSON every string and every name in an object is searched, before it is written as text, so
//! the result is always whole JSON. What gives a record its shape (`type`, `role`, the names of
//! its fields) is never touched, since a key that is part of one of those words is not one this
//! looks for: [`Redactor::can_hide`] says so, and the headless binary refuses such a key.

use std::borrow::Cow;

use serde_json::Value;

use crate::Secret;

/// Keys shorter than this are not looked for: taking them out would cut ordinary words.
pub const SHORTEST: usize = 8;
pub const RESERVED_KEY: &str = "This key is a word that the records use, so it could not be kept out of them.";
pub(crate) const GONE: &str = "[key removed]";

/// Keys and raw logs witnessed by this live session, including across model changes.
#[derive(Clone, Debug, Default)]
pub(crate) struct CommandOutput(std::sync::Arc<crate::panics::Mutex<CommandOutputState>>);

#[derive(Debug, Default)]
struct CommandOutputState {
    keys: Vec<Secret>,
    logs: std::collections::HashSet<std::path::PathBuf>,
}

impl CommandOutput {
    pub fn include(&self, other: &Redactor) {
        for key in &other.keys {
            self.remember_key(key);
        }
    }
    pub fn remember_key(&self, key: &Secret) {
        let mut state = self.0.lock().unwrap();
        if key.expose().len() >= SHORTEST && Redactor::can_hide(key) && !state.keys.contains(key) {
            state.keys.push(key.clone());
            state.keys.sort_by_key(|key| std::cmp::Reverse(key.expose().len()));
        }
    }

    pub fn remember_log(&self, path: &std::path::Path) {
        self.0.lock().unwrap().logs.insert(path.to_owned());
    }

    pub fn include_keys(&self, other: &Self) {
        let keys = other.0.lock().unwrap().keys.clone();
        for key in &keys {
            self.remember_key(key);
        }
    }

    fn keys(&self) -> Redactor {
        Redactor { keys: self.0.lock().unwrap().keys.clone() }
    }
    pub fn redact(&self, text: &mut String) {
        self.keys().output(text);
    }

    pub fn overlap(&self) -> u64 {
        self.0.lock().unwrap().keys.first().map_or(0, |key| key.expose().len().saturating_sub(1) as u64)
    }

    pub fn redact_bytes(&self, bytes: &mut [u8]) {
        let keys = self.keys();
        if !keys.is_empty() {
            bytes.copy_from_slice(&OutputMask::default().release(&keys, bytes, true));
        }
    }

    /// All model-facing raw log reads require a witnessed log and every in-memory session key.
    pub fn read<E>(
        &self,
        path: &std::path::Path,
        read: impl FnOnce() -> Result<String, E>,
    ) -> Option<Result<String, E>> {
        if !path.as_os_str().is_empty() && !self.0.lock().unwrap().logs.contains(path) {
            return None;
        }
        Some(read().map(|mut text| {
            self.redact(&mut text);
            text
        }))
    }
}

/// The words of eight letters or more that give a record its shape, in the session file and in the
/// headless binary's events: what they write themselves, and every name of a message as oi-kit saves
/// it (`tests/headless.rs` there checks them against a job's own output).
const WORDS: &[&str] = &[
    "acceptEdits",
    "actionRequired",
    "actionType",
    "agent_visible",
    "agentVisible",
    "ai-title",
    "allow_once",
    "always_allow",
    "always_deny",
    "annotations",
    "api_retry",
    "arguments",
    "assistant",
    "authentication",
    "background_tasks_changed",
    "BashOutput",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "cacheReadTokens",
    "cacheWriteTokens",
    "cancelled",
    "claude-switch-native",
    "client_log",
    "compactionSummary",
    "connected",
    "context_full",
    "contextLengthExceeded",
    "conversation",
    "costSource",
    "creditsExhausted",
    "custom-title",
    "customTitle",
    "deny_once",
    "description",
    "document",
    "duration_ms",
    "elapsedMs",
    "elicitation",
    "elicitationResponse",
    "ended_ms",
    "error_during_execution",
    "error_kind",
    "error_max_turns",
    "error_timeout",
    "exit_on_error",
    "external",
    "file_path",
    "goose.external_dispatch",
    "goose.toolCall.providerIndex",
    "goose.toolChain.summary",
    "goose.toolSummary.title",
    "hideResponse",
    "inference",
    "initial-environment",
    "inlineMessage",
    "input_tokens",
    "inputTokens",
    "internal",
    "is_error",
    "isApiErrorMessage",
    "isCompaction",
    "isSidechain",
    "KillShell",
    "local_bash",
    "max_retries",
    "max_turns",
    "mcp_servers",
    "mcp_status",
    "media_type",
    "message_id",
    "metadata",
    "mimeType",
    "native-agent",
    "native-budget",
    "native-child",
    "native-cost",
    "native-plan",
    "native-subagent-limit",
    "nativeCostAt",
    "nativeCostRun",
    "native_cost_nanos",
    "native_cost_tracked",
    "native_cost_usage",
    "notificationType",
    "num_turns",
    "operation",
    "operationLogs",
    "operations",
    "output_tokens",
    "outputTokenLimitReached",
    "outputTokens",
    "parent_tool_use_id",
    "parentUuid",
    "permission_denials",
    "permissionMode",
    "progressMessage",
    "provider",
    "providerSessionId",
    "redacted_thinking",
    "redactedThinking",
    "replacesAt",
    "request_ms",
    "revision",
    "PlanRead",
    "PlanEdit",
    "old_text",
    "new_text",
    "requestedModel",
    "resolvedModel",
    "resourceExhausted",
    "run_in_background",
    "SendMessage",
    "session_id",
    "sessionId",
    "signature",
    "started_ms",
    "stdout_closed",
    "structuredContent",
    "subagent_type",
    "systemNotification",
    "task-notification",
    "task_type",
    "thinking",
    "thinkingMessage",
    "time_limit",
    "timestamp",
    "timeToFirstTokenMs",
    "TodoWrite",
    "tool_approval",
    "tool_call_id",
    "tool_input",
    "tool_name",
    "tool_result",
    "tool_use_id",
    "toolCall",
    "toolConfirmation",
    "toolConfirmationRequest",
    "toolConfirmationResponse",
    "toolName",
    "toolRequest",
    "toolResponse",
    "toolResult",
    "total_cost_usd",
    "totalTokens",
    "turn_limit",
    "turnContext",
    "unhandled_tool_calls",
    "usage_limit",
    "user_message_uuids",
    "user_visible",
    "userType",
    "userVisible",
    "visibility",
    "WebFetch",
    "WebResearch",
    "WebSearch",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Redactor {
    /// Every key kept out, each one that can be looked for ([`Redactor::add`]); empty: nothing to
    /// look for. A key used before stays here after it is replaced: what was written with it
    /// then may still be shown or written again.
    keys: Vec<Secret>,
}

/// What Read, Grep and WebFetch write where they cut a text, and the mark after a shortened title
/// or error.
const CUTS: [&str; 4] = [" [line cut]", "\n\n[Output cut: ", "\n\n[Cut: ", "…"];

/// Only a suffix that might still become a key remains private. A match
/// beginning before that suffix can already cover some of it.
#[derive(Default)]
pub(crate) struct OutputMask {
    pending: Vec<u8>,
    covered: usize,
}

impl OutputMask {
    pub(crate) fn release(&mut self, keys: &Redactor, bytes: &[u8], eof: bool) -> Vec<u8> {
        self.pending.extend_from_slice(bytes);
        let mut ready = Vec::with_capacity(self.pending.len());
        // Match on the original bytes, even inside another match. Replacing
        // the short key first would expose the rest of a longer one.
        'stream: for (i, &byte) in self.pending.iter().enumerate() {
            let rest = &self.pending[i..];
            for key in &keys.keys {
                let key = key.expose().as_bytes();
                if byte != key[0] {
                    continue;
                }
                if rest.starts_with(key) {
                    self.covered = self.covered.max(key.len());
                } else if !eof && key.starts_with(rest) {
                    break 'stream;
                }
            }
            ready.push(if self.covered == 0 { byte } else { b'*' });
            self.covered = self.covered.saturating_sub(1);
        }
        self.pending.drain(..ready.len());
        ready
    }
}

impl Redactor {
    pub fn new(key: &Secret) -> Redactor {
        Redactor::default().and(key)
    }

    /// A redactor that keeps `key` out too.
    pub fn and(mut self, key: &Secret) -> Redactor {
        self.add(key);
        self
    }

    /// Keeps `key` out from now on. One shorter than [`SHORTEST`], or a word the records use, is
    /// not looked for ([`Redactor::can_hide`]).
    pub fn add(&mut self, key: &Secret) {
        if key.expose().len() >= SHORTEST && Self::can_hide(key) && !self.hides(key) {
            self.keys.push(key.clone());
        }
    }

    /// Everything `other` keeps out.
    pub fn also(&mut self, other: &Redactor) {
        for key in &other.keys {
            self.add(key);
        }
    }

    pub(crate) fn revision(&self) -> usize {
        self.keys.len()
    }

    pub(crate) fn messages(
        &self,
        messages: &mut [oi_kit_provider_types::conversation::message::Message],
    ) -> Result<(), String> {
        use oi_kit_provider_types::conversation::message::MessageContent;
        if self.is_empty() {
            return Ok(());
        }
        for message in messages {
            for content in &mut message.content {
                match content {
                    MessageContent::Text(t) => {
                        if let Cow::Owned(text) = self.text(&t.text) {
                            t.text = text;
                        }
                    }
                    MessageContent::Thinking(t) => {
                        if let Cow::Owned(text) = self.text(&t.thinking) {
                            t.thinking = text;
                        }
                    }
                    MessageContent::Image(_) => {}
                    _ => {
                        let mut value = serde_json::to_value(&*content).map_err(|_| "Could not mask message")?;
                        self.json(&mut value);
                        *content = serde_json::from_value(value).map_err(|_| "Could not mask message")?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn hides(&self, key: &Secret) -> bool {
        self.keys.iter().any(|kept| kept == key)
    }

    /// Whether anything is looked for.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Whether the key is no part of the words that give a record its shape.
    pub fn can_hide(key: &Secret) -> bool {
        key.expose().len() < SHORTEST || !WORDS.iter().any(|w| w.contains(key.expose()))
    }

    pub fn text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.keys.is_empty() || !self.keys.iter().any(|key| text.contains(key.expose())) {
            return Cow::Borrowed(text);
        }
        let mut out = text.to_owned();
        for key in &self.keys {
            out = out.replace(key.expose(), GONE);
        }
        Cow::Owned(out)
    }

    /// A worker field as displayed or copied. A command's output tail starts with
    /// an ellipsis when the bridge reader dropped its beginning. That cut may have
    /// left the end of a key, in addition to the trailing cuts handled by ended_text.
    pub fn worker_text(&self, text: &str) -> String {
        let safe = claude_switch_core::bridge::redact_worker_text(text);
        let text = safe.as_ref();
        if let Some(tail) = text.strip_prefix('…') {
            let suffix = |key: &Secret| {
                let key = key.expose().as_bytes();
                let limit = tail.len().min(key.len());
                (SHORTEST..=limit).rev().find(|&n| tail.as_bytes().starts_with(&key[key.len() - n..]))
            };
            if let Some(n) = self.keys.iter().filter_map(suffix).max() {
                // A second key may straddle the end of this fragment. Do not
                // turn such a match into an unrecognizable second fragment.
                if self.cut(tail.as_bytes(), n, None) != n {
                    return GONE.into();
                }
                return format!("…{GONE}{}", self.ended_text(&self.text(&tail[n..])));
            }
        }
        self.ended_text(&self.text(text))
    }

    pub(crate) fn stream_prefix(&self, text: &str) -> String {
        let ready = OutputMask::default().release(self, text.as_bytes(), false);
        String::from_utf8(ready).expect("redaction keeps UTF-8 text")
    }

    /// For text that will not grow. A few last letters that could begin a key are kept; a part of
    /// a key long enough to be one, left by a turn that was stopped inside it or by a tool that cut
    /// its text there, is not.
    pub fn ended_text(&self, text: &str) -> String {
        let mut out = text.to_owned();
        if self.is_empty() {
            return out;
        }
        if self.keys.iter().any(|key| text.contains(key.expose())) {
            // Keeps every byte's place.
            self.output(&mut out);
        }
        for (at, _) in CUTS.iter().flat_map(|cut| text.match_indices(cut)) {
            let held = self.begun(&text[..at]);
            out.replace_range(at - held..at, &"*".repeat(held));
        }
        out.truncate(text.len() - self.begun(text));
        out
    }

    /// How much of a key's beginning `text` ends with, when that is long enough to be a key.
    fn begun(&self, text: &str) -> usize {
        let part = |key: &[u8]| (SHORTEST..key.len()).rev().find(|&n| text.as_bytes().ends_with(&key[..n]));
        self.keys.iter().filter_map(|key| part(key.expose().as_bytes())).max().unwrap_or(0)
    }

    /// A persisted preview uses the same byte offsets as its archive.
    pub(crate) fn output(&self, text: &mut String) {
        if !self.is_empty() {
            let bytes = OutputMask::default().release(self, text.as_bytes(), true);
            *text = String::from_utf8(bytes).unwrap();
        }
    }

    pub(crate) fn overlap(&self) -> usize {
        self.keys.iter().map(|k| k.expose().len()).max().unwrap_or(0)
    }

    /// Move a cut back to the beginning of a crossing match. If this
    /// would empty the page, include the entire match instead.
    pub(crate) fn cut(&self, bytes: &[u8], at: usize, floor: Option<usize>) -> usize {
        let mut cut = at;
        let mut end = at;
        for start in (at.saturating_sub(self.overlap())..at).rev() {
            for key in &self.keys {
                let key = key.expose().as_bytes();
                if start + key.len() > cut && bytes[start..].starts_with(key) {
                    cut = start;
                    end = end.max(start + key.len());
                }
            }
        }
        if floor.is_some_and(|from| cut <= from) { end } else { cut }
    }

    /// A Debug-formatted error may contain the escaped spelling of the key.
    pub(crate) fn debug_text(&self, text: &str) -> String {
        let mut text = self.text(text).into_owned();
        for key in &self.keys {
            let key = key.expose();
            let escaped = format!("{key:?}");
            let escaped = &escaped[1..escaped.len() - 1];
            if escaped != key {
                text = text.replace(escaped, GONE);
            }
        }
        text
    }

    pub fn json(&self, value: &mut Value) {
        if self.keys.is_empty() {
            return;
        }
        match value {
            Value::String(s) => {
                if let Cow::Owned(clean) = self.text(s) {
                    *s = clean;
                }
            }
            Value::Array(all) => all.iter_mut().for_each(|v| self.json(v)),
            Value::Object(fields) => {
                if fields.keys().any(|k| self.keys.iter().any(|key| k.contains(key.expose()))) {
                    *fields =
                        std::mem::take(fields).into_iter().map(|(k, v)| (self.text(&k).into_owned(), v)).collect();
                }
                fields.values_mut().for_each(|v| self.json(v));
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worker_output_preserves_safe_lines_and_masks_both_known_and_unknown_keys() {
        let r = Redactor::new(&Secret::new("fixture-private-secret"));
        let text = "https://www.npmjs.com/package/@scope/x\nAuthorization: Bearer hunter\nlog fixture-private-secret";
        assert_eq!(r.worker_text(text), "https://www.npmjs.com/package/@scope/x\n[key removed]\nlog [key removed]");
    }

    #[test]
    fn workers_hide_both_ends_of_cut_keys_and_credentials_unknown_to_switch() {
        let r = Redactor::new(&Secret::new("fixture-private-élève"));
        assert_eq!(r.worker_text("…private-élève visible"), "…[key removed] visible");
        assert_eq!(r.worker_text("…fixture-private-élève visible"), "…[key removed] visible");
        assert_eq!(r.worker_text("…a normal tail"), "…a normal tail");
        assert_eq!(r.worker_text("uncut private-élève"), "uncut private-élève");
        assert_eq!(r.worker_text("before fixture-private…"), "before ***************…");
        assert_eq!(r.worker_text("full fixture-private-élève"), "full [key removed]");
        assert_eq!(Redactor::default().worker_text("Authorization: Bearer sample"), GONE);
        let both = r.and(&Secret::new("élève-other-private"));
        assert_eq!(both.worker_text("…private-élève-other-private"), GONE);
    }

    #[test]
    fn a_part_of_a_key_left_where_a_tool_cut_its_text_goes() {
        let r = Redactor::new(&Secret::new("fixture-secret-12345"));
        for cut in CUTS {
            let text = format!("é fixture-secret{cut}9 fixture-secret-12345 fixture{cut}");
            let clean = format!("é {}{cut}9 {} fixture{cut}", "*".repeat(14), "*".repeat(20));
            assert_eq!(r.ended_text(&text), clean);
        }
        assert_eq!(r.ended_text("ends in fixture-se"), "ends in ");
    }

    #[test]
    fn the_key_goes_and_the_shape_stays() {
        // Characters that JSON writes another way, and a number's look.
        for key in ["sk-\"quoted\\key", "1234567890", "true-false"] {
            let r = Redactor::new(&Secret::new(key));
            let mut v = json!({"type": "assistant", "n": 1234567890, "input": {key: [format!("a {key} b")]}});
            r.json(&mut v);
            assert_eq!(
                v,
                json!({"type": "assistant", "n": 1234567890, "input": {GONE: [format!("a {GONE} b")]}}),
                "{key}"
            );
            assert_eq!(r.text(&format!("x{key}")), format!("x{GONE}"));
        }
    }

    #[test]
    fn a_key_that_is_a_word_of_the_records_is_not_one() {
        for word in ["assistant", "tool_use", "session_", "replacesAt", "native-child", "started_ms", "ended_ms"] {
            assert!(!Redactor::can_hide(&Secret::new(word)), "{word}");
            let mut v = json!({"type": "assistant", "tool_use_id": "x", "session_id": "y"});
            let before = v.clone();
            Redactor::new(&Secret::new(word)).json(&mut v);
            assert_eq!(v, before);
        }
        assert!(Redactor::can_hide(&Secret::new("k")), "too short to look for, not refused");
        assert!(Redactor::can_hide(&Secret::new("sk-assistant-1")));
    }

    /// A key that was replaced stays out with the one that replaced it: an error read before may
    /// be written again, and a file read before may hold either.
    #[test]
    fn a_key_used_before_stays_out_after_it_is_replaced() {
        let (before, after, short) =
            (Secret::new("sk-before-0123456789"), Secret::new("sk-after-987654321"), Secret::new("tiny"));
        let mut r = Redactor::new(&before);
        r.add(&after);
        r.add(&after);
        r.add(&short);
        assert_eq!(r.keys.len(), 2, "each key once, and a short one never");
        assert!(r.hides(&before) && r.hides(&after) && !r.hides(&short));
        let mut v = json!({"error": format!("{} then {}", before.expose(), after.expose()),
                           "tool_input": {after.expose().to_owned(): "x"}});
        r.json(&mut v);
        let gone = json!({"error": format!("{GONE} then {GONE}"), "tool_input": {GONE: "x"}});
        assert_eq!(v, gone);
        assert_eq!(r.text(&format!("{} {}", after.expose(), before.expose())), format!("{GONE} {GONE}"));
        let other = Redactor::new(&Secret::new("sk-other-abcdef123456"));
        let mut both = r.and(&Secret::default());
        both.also(&other);
        both.also(&other);
        assert_eq!(both.keys.len(), 3);
        assert!(matches!(Redactor::default().text("anything"), Cow::Borrowed(_)), "nothing to look for borrows");
    }
}
