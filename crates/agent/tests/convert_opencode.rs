//! M5 L4: the one-off conversion of OpenCode's history (`examples/convert_opencode`).

#[path = "../examples/convert_opencode/convert.rs"]
mod convert;

use claude_switch_agent::shown::{ShownKind, shown};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

#[test]
fn prompts_answers_tools_and_a_compaction_are_converted() {
    let rows = vec![
        json!({"id": "m1", "type": "user", "text": "Fix the parser", "time": {"created": 1_000_000}}),
        json!({"id": "m2", "type": "assistant", "time": {"created": 2_000_000}, "content": [
            {"type": "reasoning", "text": "HIDDEN_THOUGHT"},
            {"type": "text", "text": "Looking."},
            {"type": "tool", "id": "t1", "name": "bash",
             "state": {"status": "completed", "input": {"command": "cargo test"}, "content": [{"type": "text", "text": "1 failed"}]}},
            {"type": "tool", "id": "t2", "name": "edit",
             "state": {"status": "error", "input": "{\"filePath\":\"a.rs\"}", "error": {"message": "no match"}}}
        ]}),
        json!({"id": "m3", "type": "idle", "outcome": "succeeded"}),
        json!({"id": "m4", "type": "compaction", "summary": "SUMMARY_SO_FAR", "time": {"created": 3_000_000}}),
        json!({"id": "m5", "type": "user", "payload": {"text": "Go on"}, "time": {"created": 4_000_000}}),
        json!({"id": "m6", "type": "compaction", "time": {"created": 5_000_000}}),
    ];
    let messages = convert::messages(&rows);
    let shown: Vec<ShownKind> =
        shown(&Conversation::new_unvalidated(messages.clone())).into_iter().map(|s| s.kind).collect();
    assert_eq!(shown[0], ShownKind::Prompt("Fix the parser".into()));
    let ShownKind::Answer(answer) = &shown[1] else { panic!("{shown:?}") };
    assert!(answer.starts_with("Looking.\n\n[Tool bash] {\"command\":\"cargo test\"}\n1 failed"), "{answer}");
    assert!(answer.contains("[Tool edit] {\"filePath\":\"a.rs\"}\nFailed: no match"), "{answer}");
    assert!(!answer.contains("HIDDEN_THOUGHT"), "reasoning is left out");
    assert_eq!(shown[2], ShownKind::Compacted("SUMMARY_SO_FAR".into()));
    assert_eq!(shown[3], ShownKind::Prompt("Go on".into()));
    assert_eq!(shown.len(), 4, "a compaction with no summary changes nothing: {shown:?}");
    assert_eq!(messages[0].created, 1_000, "OpenCode's milliseconds become seconds");
    // The model reads the summary and what came after, not the conversation before it.
    let seen: Vec<String> = messages.iter().filter(|m| m.is_agent_visible()).map(|m| m.as_concat_text()).collect();
    assert_eq!(seen.first().map(String::as_str), Some("SUMMARY_SO_FAR"));
    assert_eq!(seen.last().map(String::as_str), Some("Go on"));
}

#[test]
fn a_long_tool_output_is_cut() {
    let item = json!({"name": "read", "state": {"input": {"path": "x"}, "content": "y".repeat(5000)}});
    let text = convert::tool(&item);
    assert!(text.ends_with(" [cut]") && text.chars().count() < convert::OUTPUT_CHARS + 100, "{}", text.len());
}
