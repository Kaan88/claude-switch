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
const SHORTEST: usize = 8;
const GONE: &str = "[key removed]";

/// The words of eight letters or more that give a record its shape, in the session file and in the
/// headless binary's events (`tests/headless.rs` there checks that none is missing).
const WORDS: &[&str] = &[
    "agentVisible",
    "agent_visible",
    "api_retry",
    "acceptEdits",
    "aiTitle",
    "ai-title",
    "arguments",
    "assistant",
    "attempt",
    "background_tasks_changed",
    "BashOutput",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "cancelled",
    "claude-switch-native",
    "connected",
    "context_full",
    "conversation",
    "description",
    "duration_ms",
    "error_during_execution",
    "error_kind",
    "error_max_turns",
    "error_timeout",
    "external",
    "file_path",
    "inference",
    "input_tokens",
    "internal",
    "isApiErrorMessage",
    "isSidechain",
    "is_error",
    "KillShell",
    "local_bash",
    "max_retries",
    "mcp_servers",
    "mcp_status",
    "media_type",
    "message_id",
    "metadata",
    "native-agent",
    "num_turns",
    "operation",
    "operationLogs",
    "operations",
    "outputTokenLimitReached",
    "output_tokens",
    "parentUuid",
    "parent_tool_use_id",
    "permissionMode",
    "permission_denials",
    "provider",
    "redacted_thinking",
    "requestedModel",
    "run_in_background",
    "sessionId",
    "session_id",
    "signature",
    "stdout_closed",
    "subagent_type",
    "task_type",
    "thinking",
    "time_limit",
    "timestamp",
    "TodoWrite",
    "tool_call_id",
    "tool_input",
    "tool_name",
    "tool_result",
    "tool_use_id",
    "total_cost_usd",
    "turn_limit",
    "usage_limit",
    "userType",
    "userVisible",
    "user_message_uuids",
    "user_visible",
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
        for word in ["assistant", "tool_use", "session_"] {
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
