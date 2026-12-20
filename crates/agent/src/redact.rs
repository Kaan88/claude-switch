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
const GONE: &str = "[key removed]";

/// Keys and raw logs witnessed by this live session, including across model changes.
#[derive(Clone, Debug, Default)]
pub(crate) struct CommandOutput(std::sync::Arc<std::sync::Mutex<CommandOutputState>>);

#[derive(Debug, Default)]
struct CommandOutputState {
    keys: Vec<Secret>,
    logs: std::collections::HashSet<std::path::PathBuf>,
}

impl CommandOutput {
    pub fn remember_key(&self, key: &Secret) {
        let mut state = self.0.lock().unwrap();
        if !key.is_empty() && !state.keys.contains(key) {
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

    pub fn redact(&self, text: &mut String) {
        for key in &self.0.lock().unwrap().keys {
            let key = key.expose();
            *text = text.replace(key, &"*".repeat(key.len()));
        }
    }

    pub fn overlap(&self) -> u64 {
        self.0.lock().unwrap().keys.first().map_or(0, |key| key.expose().len().saturating_sub(1) as u64)
    }

    pub fn redact_bytes(&self, bytes: &mut [u8]) {
        for key in &self.0.lock().unwrap().keys {
            let key = key.expose().as_bytes();
            let mut from = 0;
            while let Some(n) = bytes[from..].windows(key.len()).position(|part| part == key) {
                let at = from + n;
                from = at + key.len();
                bytes[at..from].fill(b'*');
            }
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
    "requestedModel",
    "resolvedModel",
    "resourceExhausted",
    "run_in_background",
    "session_id",
    "sessionId",
    "signature",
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
    "WebSearch",
];

#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// The key; empty: nothing to look for.
    key: Secret,
}

impl Redactor {
    pub fn new(key: &Secret) -> Redactor {
        let looked_for = key.expose().len() >= SHORTEST && Self::can_hide(key);
        Redactor { key: if looked_for { key.clone() } else { Secret::default() } }
    }

    /// Whether the key is no part of the words that give a record its shape.
    pub fn can_hide(key: &Secret) -> bool {
        key.expose().len() < SHORTEST || !WORDS.iter().any(|w| w.contains(key.expose()))
    }

    pub fn text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.key.is_empty() || !text.contains(self.key.expose()) {
            return Cow::Borrowed(text);
        }
        Cow::Owned(text.replace(self.key.expose(), GONE))
    }

    /// A persisted preview uses the same byte offsets as its archive.
    pub(crate) fn output(&self, text: &mut String) {
        let key = self.key.expose();
        if !key.is_empty() && text.contains(key) {
            *text = text.replace(key, &"*".repeat(key.len()));
        }
    }

    /// Mask in place with enough lookahead to catch a match across chunks.
    /// Keep the original byte offsets without allocating a second archive.
    pub(crate) fn archive(&self, file: &mut std::fs::File) -> std::io::Result<()> {
        use std::io::{Read, Seek, SeekFrom, Write};
        let key = self.key.expose().as_bytes();
        if key.is_empty() {
            return Ok(());
        }
        let mut buf = vec![0; 64 * 1024 + key.len()];
        let len = file.metadata()?.len() as usize;
        let mut start = 0;
        while start < len {
            file.seek(SeekFrom::Start(start as u64))?;
            let n = (len - start).min(buf.len());
            file.read_exact(&mut buf[..n])?;
            let mut pos = 0;
            let mut dirty = false;
            while pos < n.min(64 * 1024) {
                if buf[pos..n].starts_with(key) {
                    buf[pos..pos + key.len()].fill(b'*');
                    dirty = true;
                    pos += key.len();
                } else {
                    pos += 1;
                }
            }
            if dirty {
                file.seek(SeekFrom::Start(start as u64))?;
                file.write_all(&buf[..pos])?;
            }
            start += pos;
        }
        Ok(())
    }

    /// A Debug-formatted error may contain the escaped spelling of the key.
    pub(crate) fn debug_text(&self, text: &str) -> String {
        let text = self.text(text);
        let key = self.key.expose();
        let escaped = format!("{key:?}");
        let escaped = &escaped[1..escaped.len() - 1];
        if escaped == key { text.into_owned() } else { text.replace(escaped, GONE) }
    }

    pub fn json(&self, value: &mut Value) {
        if self.key.is_empty() {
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
                if fields.keys().any(|k| k.contains(self.key.expose())) {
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
    fn redaction_across_archive_chunks_preserves_ranges() {
        let r = Redactor::new(&Secret::new("redact-me"));
        let source = format!("{}redact-meend", "x".repeat(65533));
        use std::io::{Read, Seek, Write};
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(source.as_bytes()).unwrap();
        r.archive(&mut file).unwrap();
        file.rewind().unwrap();
        let mut out = Vec::new();
        file.read_to_end(&mut out).unwrap();
        assert_eq!(out.len(), source.len());
        assert!(out.ends_with(b"*********end"));
        let mut preview = source;
        r.output(&mut preview);
        assert_eq!(preview.as_bytes(), out);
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
        for word in ["assistant", "tool_use", "session_", "replacesAt"] {
            assert!(!Redactor::can_hide(&Secret::new(word)), "{word}");
            let mut v = json!({"type": "assistant", "tool_use_id": "x", "session_id": "y"});
            let before = v.clone();
            Redactor::new(&Secret::new(word)).json(&mut v);
            assert_eq!(v, before);
        }
        assert!(Redactor::can_hide(&Secret::new("k")), "too short to look for, not refused");
        assert!(Redactor::can_hide(&Secret::new("sk-assistant-1")));
    }
}
