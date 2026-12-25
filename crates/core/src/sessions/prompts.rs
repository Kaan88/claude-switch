use super::{Lines, contains, flag, parse, prompt_of, squeeze, str_field, texts};
use serde_json::Value;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

pub fn row_activity(file: &Path) -> Option<(String, bool)> {
    Some(activity(&Lines::read(file, 0)?))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnActivity {
    pub prompt: Option<u64>,
    pub waiting: bool,
    pub waiting_since: Option<i64>,
    /// The turn ended in an error of the API or at a usage limit.
    pub failed: bool,
}

/// Uses the list's meaningful-record classification; separate records with identical text are
/// separate turns. A missing prompt in a bounded tail cannot establish a new turn.
pub fn turn_activity(file: &Path) -> Option<TurnActivity> {
    let lines = Lines::read(file, 0)?;
    let mut turn = TurnActivity::default();
    let mut got_state = false;
    for line in lines.recent() {
        if !contains(line, b"\"user\"") && !contains(line, b"\"assistant\"") {
            continue;
        }
        let Some(v) = parse(line) else { continue };
        if aside(&v) {
            continue;
        }
        let kind = str_field(&v, "type");
        let prompt = kind == Some("user") && (prompt_of(&v, 500).is_some() || picture_prompt(&v));
        if !got_state && let Some(waiting) = waiting_of(&v, kind, prompt) {
            got_state = true;
            turn.waiting = waiting;
            if waiting {
                turn.waiting_since = str_field(&v, "timestamp").and_then(crate::usage::timestamp);
                turn.failed = flag(&v, "isApiErrorMessage");
            }
        }
        if prompt {
            let mut hash = DefaultHasher::new();
            line.hash(&mut hash);
            turn.prompt = Some(hash.finish());
            break;
        }
    }
    Some(turn)
}

/// Records that say nothing about the main conversation's turn. A Code Mode script's own calls
/// (`isVirtual`) are among them: they can come after the turn's end, and the script's call before
/// them already says that the turn runs.
fn aside(v: &Value) -> bool {
    ["isSidechain", "isMeta", "isCompactSummary", "isVirtual"].iter().any(|name| flag(v, name))
}

pub(super) fn activity(lines: &Lines) -> (String, bool) {
    let (mut latest, mut ended) = (None, None);
    for line in lines.recent() {
        if ![b"\"user\"".as_slice(), b"\"assistant\"", b"\"last-prompt\"", b"\"queued_command\""]
            .iter()
            .any(|needle| contains(line, needle))
        {
            continue;
        }
        let Some(v) = parse(line) else { continue };
        if aside(&v) {
            continue;
        }
        let kind = str_field(&v, "type");
        let prompt = prompt_of(&v, 500);
        if latest.is_none() {
            latest = if kind == Some("last-prompt") {
                crate::prompt_clean::prompt_blocks(str_field(&v, "lastPrompt"), crate::transcript::PasteEnvelope::User)
                    .next()
                    .map(|s| squeeze(&s, 500))
                    .filter(|s| !s.is_empty())
            } else if let Some(content) = crate::prompt_clean::queued_human(&v) {
                let parts = crate::prompt_clean::prompt_blocks(
                    super::content_texts(content),
                    crate::transcript::PasteEnvelope::Queued,
                )
                .collect::<Vec<_>>();
                (!parts.is_empty()).then(|| squeeze(&parts.join(" "), 500))
            } else {
                prompt.clone()
            };
        }
        if ended.is_none() {
            ended = waiting_of(&v, kind, prompt.is_some() || picture_prompt(&v));
        }
        if latest.is_some() && ended.is_some() {
            break;
        }
    }
    (latest.unwrap_or_default(), ended.unwrap_or_default())
}

fn waiting_of(v: &Value, kind: Option<&str>, prompt: bool) -> Option<bool> {
    match kind {
        Some("assistant") => Some(assistant_ended(v)),
        Some("user") if prompt || has_block(v, "tool_result") => Some(false),
        _ => None,
    }
}

fn has_block(v: &Value, kind: &str) -> bool {
    v["message"]["content"].as_array().is_some_and(|bs| bs.iter().any(|b| str_field(b, "type") == Some(kind)))
}

fn picture_prompt(v: &Value) -> bool {
    crate::prompt_clean::main_user(v) && has_block(v, "image") && !has_block(v, "tool_result")
}

fn assistant_ended(v: &Value) -> bool {
    !has_block(v, "tool_use")
        && match str_field(&v["message"], "stop_reason") {
            Some("end_turn" | "stop_sequence") => true,
            Some(_) => false,
            None => texts(v).iter().any(|t| !t.trim().is_empty()),
        }
}

/// First real prompt from the head and up to three recent real prompts, oldest first.
pub fn naming_prompts(file: &Path) -> (Option<String>, Vec<String>) {
    let Some(lines) = Lines::read(file, super::CHUNK) else { return (None, Vec::new()) };
    let prompt = |line: &[u8]| contains(line, b"\"user\"").then(|| prompt_of(&parse(line)?, 500)).flatten();
    let first = super::split_lines(&lines.head).into_iter().find_map(prompt);
    let mut last: Vec<_> = lines.recent().filter_map(prompt).take(3).collect();
    last.reverse();
    (first, last)
}

#[cfg(test)]
#[test]
fn serialized_naming_request_keeps_main_prompt_but_not_post_reminder_output_or_nested_text() {
    let t = crate::util::testing::TempDir::new("naming-main-only");
    let file = t.0.join("naming.jsonl");
    let record = |text| serde_json::json!({"type":"user","message":{"role":"user","content":text}});
    let mut nested = record("NESTED_PRIVATE");
    nested["parent_tool_use_id"] = serde_json::json!("tool-parent");
    let rows = [
        record(
            "<system-reminder>runtime</system-reminder>\n<local-command-stdout>COMMAND_PRIVATE</local-command-stdout>",
        ),
        serde_json::json!({"type":"user","message":{"content":[
            {"type":"text","text":"<command-name>/status</command-name>"},
            {"type":"text","text":"SIBLING_OUTPUT_PRIVATE"}
        ]}}),
        nested,
        record("<system-reminder>runtime</system-reminder>\nWhat is the legitimate question?"),
    ];
    std::fs::write(&file, rows.iter().map(|v| format!("{v}\n")).collect::<String>()).unwrap();
    let (first, last) = naming_prompts(&file);
    let request = crate::naming::build_prompt(&[crate::naming::Excerpts { first, last }]);
    assert!(request.contains("What is the legitimate question?"));
    for hidden in ["NESTED_PRIVATE", "COMMAND_PRIVATE", "SIBLING_OUTPUT_PRIVATE"] {
        assert!(!request.contains(hidden));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, put};

    #[test]
    fn uses_last_prompt_and_skips_internal_user_records() {
        let dir = TempDir::new("prompt");
        let file = dir.0.join("test.jsonl");
        let content = r#"{"type":"user","message":{"content":"first"}}
{"type":"user","message":{"content":[{"type":"text","text":"second"},{"type":"text","text":"part"}]}}
{"type":"user","isMeta":true,"message":{"content":"not a prompt"}}
{"type":"user","message":{"content":" <command/>"}}
{"type":"user","message":{"content":[{"type":"tool_result"}]}}
"#;
        put(&file, content);
        assert_eq!(row_activity(&file), Some(("second part".into(), false)));
        put(&file, &format!("{content}{{\"type\":\"last-prompt\",\"lastPrompt\":\"latest  recorded\"}}\n"));
        assert_eq!(row_activity(&file).unwrap().0, "latest recorded");
        assert_eq!(naming_prompts(&file), (Some("first".into()), vec!["first".into(), "second part".into()]));
    }

    #[test]
    fn waiting_ignores_bookkeeping_but_not_tool_calls_or_results() {
        let check = |s: &str| {
            activity(&Lines {
                head: s.as_bytes().to_vec(),
                tail: vec![],
                tail_cut: vec![],
                tail_check: Default::default(),
                whole: true,
            })
            .1
        };
        let ended = r#"{"type":"assistant","message":{"content":"Done","stop_reason":"end_turn"}}"#;
        assert!(check(&format!("{ended}\n{{\"type\":\"last-prompt\",\"lastPrompt\":\"go\"}}")));
        for next in [
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Checking"},{"type":"tool_use"}]}}"#,
            r#"{"type":"assistant","message":{"content":"Checking","stop_reason":"tool_use"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result"}]}}"#,
            r#"{"type":"user","message":{"content":"Try again"}}"#,
        ] {
            assert!(!check(&format!("{ended}\n{next}")), "{next}");
        }
        // A Code Mode script's own call and result after the turn's end start no turn.
        let call = r#"{"type":"assistant","isVirtual":true,"message":{"stop_reason":"tool_use","content":[{"type":"tool_use"}]}}"#;
        let result = r#"{"type":"user","isVirtual":true,"message":{"content":[{"type":"tool_result"}]}}"#;
        assert!(check(&format!("{ended}\n{call}\n{result}")));
        let dir = TempDir::new("virtual-calls");
        let file = dir.0.join("test.jsonl");
        put(&file, &format!("{{\"type\":\"user\",\"message\":{{\"content\":\"go\"}}}}\n{ended}\n{call}\n{result}\n"));
        assert!(turn_activity(&file).unwrap().waiting);
    }

    #[test]
    fn turn_activity_agrees_with_waiting_and_identifies_repeated_prompt_text_by_record() {
        let dir = TempDir::new("turn-notices");
        let file = dir.0.join("test.jsonl");
        let one = r#"{"type":"user","uuid":"first","message":{"content":"go"}}"#;
        let two = r#"{"type":"user","uuid":"second","message":{"content":"go"}}"#;
        let ended = r#"{"type":"assistant","timestamp":"2026-11-26T16:00:00Z","message":{"content":"Done"}}"#;
        put(&file, &format!("{one}\n{ended}\n"));
        let first = turn_activity(&file).unwrap();
        assert!(first.waiting && row_activity(&file).unwrap().1);
        assert!(first.waiting_since.is_some());
        put(&file, &format!("{one}\n{ended}\n{two}\n"));
        let second = turn_activity(&file).unwrap();
        assert!(!second.waiting && !row_activity(&file).unwrap().1);
        assert_ne!(first.prompt, second.prompt);
    }

    /// Claude Code writes the error that ends a turn as an answer, with a stop reason or without.
    #[test]
    fn a_turn_that_ended_in_an_api_error_or_at_a_limit_has_failed() {
        let dir = TempDir::new("failed-turn");
        let file = dir.0.join("test.jsonl");
        let prompt = |text: &str| serde_json::json!({"type":"user","message":{"role":"user","content":text}});
        let done = serde_json::json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn",
            "content":[{"type":"text","text":"Done."}]}});
        let limit = serde_json::json!({"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant",
            "content":[{"type":"text","text":"Claude usage limit reached"}]}});
        let full = serde_json::json!({"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant",
            "model":"<synthetic>","stop_reason":"stop_sequence",
            "content":[{"type":"text","text":"Prompt is too long"}]}});
        let ended = serde_json::json!({"type":"system","subtype":"turn_duration","durationMs":5});
        for error in [&limit, &full] {
            let mut records = vec![prompt("go")];
            let mut read = |record: &Value| {
                records.push(record.clone());
                put(&file, &records.iter().map(|r| format!("{r}\n")).collect::<String>());
                let turn = turn_activity(&file).unwrap();
                (turn.waiting, turn.failed)
            };
            assert_eq!(read(error), (true, true), "{error}");
            assert_eq!(read(&ended), (true, true));
            assert_eq!(read(&prompt("again")), (false, false), "a new turn");
            assert_eq!(read(error), (true, true));
            assert_eq!(read(&done), (true, false), "it went on after the error");
        }
    }

    #[test]
    fn picture_only_main_prompt_clears_waiting_without_becoming_naming_text() {
        let dir = TempDir::new("picture-turn");
        let file = dir.0.join("test.jsonl");
        let picture =
            r#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{"data":"PRIVATE"}}]}}"#;
        let ended = r#"{"type":"assistant","message":{"content":"Done","stop_reason":"end_turn"}}"#;
        let nested = picture.replacen('{', r#"{"parent_tool_use_id":"parent","#, 1);
        put(&file, &format!("{ended}\n{nested}\n"));
        assert!(turn_activity(&file).unwrap().waiting);
        put(&file, &format!("{ended}\n{picture}\n"));
        let turn = turn_activity(&file).unwrap();
        assert!(turn.prompt.is_some() && !turn.waiting);
        assert_eq!(row_activity(&file), Some((String::new(), false)));
        assert_eq!(naming_prompts(&file), (None, vec![]));
        put(&file, &format!("{ended}\n{picture}\n{ended}\n"));
        assert_eq!(turn_activity(&file).unwrap().prompt, turn.prompt);
        assert!(turn_activity(&file).unwrap().waiting);
    }
}
