//! The newest messages of a Claude Code transcript, word for word: what came in after a finished
//! summary was made (so that it need not be thrown away), and the last of what came before it.
use super::excerpt;
use crate::rollover;
use serde_json::Value;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// At most this much of a transcript is read back for its newest messages.
pub const NEWEST_READ: u64 = 16 * 1024 * 1024;
/// How much of one tool result is kept, and of one once what came in is a lot.
const RESULT: usize = 6_000;
const RESULT_SHORT: usize = 400;
const CALL: usize = 1_500;

/// The newest messages ([`newest`]).
#[derive(Debug, Default)]
pub struct Newest {
    /// Markdown, oldest first; empty when there are none.
    pub text: String,
    /// How long the part is that came in at or past `since`.
    pub added: usize,
    /// The conversation was replaced at or past `since` (a compaction): a summary made before
    /// that does not go with what follows.
    pub replaced: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Starts a message; what follows up to the next one belongs to it.
    Said,
    Note,
    Call,
    Result,
}

struct Piece {
    at: u64,
    kind: Kind,
    head: String,
    text: String,
}

/// The newest messages of `file` up to `end`: everything recorded at or past `since`, and before
/// it as many whole messages as fit in `tokens`. What the user, a background report or the agent
/// said is never cut; tool results are, and more so once what came in passes `limit` bytes.
/// `on_top` is the agent's note the handover already starts with: it is not repeated.
pub fn newest(
    file: &Path,
    end: u64,
    since: u64,
    tokens: usize,
    limit: usize,
    on_top: Option<&str>,
) -> io::Result<Newest> {
    let since = since.min(end);
    let start = end.saturating_sub(NEWEST_READ);
    if since < start {
        return Err(io::Error::other("too much came in since the summary to read back"));
    }
    // A record is whole from the summary's own end; from anywhere else the first may be cut.
    let cut = start != 0 && start != since;
    let mut handle = std::fs::File::open(file)?;
    handle.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    handle.take(end - start).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != end - start {
        return Err(io::Error::other("the transcript got shorter"));
    }
    let mut at = start;
    let mut pieces = Vec::new();
    let mut waiting = VecDeque::<(u64, String)>::new();
    let mut replaced = false;
    for (n, line) in bytes.split_inclusive(|&b| b == b'\n').enumerate() {
        let from = at;
        at += line.len() as u64;
        if n == 0 && cut {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<Value>(line) else { continue };
        if record["isSidechain"] == true {
            continue;
        }
        if record["isCompactSummary"] == true || record["type"] == "system" && record["subtype"] == "compact_boundary" {
            replaced |= from >= since;
            pieces.clear();
            continue;
        }
        read(&record, from, &mut pieces, &mut waiting);
    }
    for (from, text) in waiting {
        let head = "Report still queued when this was written (it may arrive again)".into();
        pieces.push(Piece { at: from, kind: Kind::Said, head, text });
    }
    one_note(&mut pieces, on_top);
    let added_at = pieces.iter().position(|p| p.at >= since).unwrap_or(pieces.len());
    let long: usize = pieces[added_at..].iter().map(|p| p.text.len().min(RESULT)).sum();
    let result = if long > limit { RESULT_SHORT } else { RESULT };
    let render = |piece: &Piece| {
        let cut = match piece.kind {
            Kind::Result => result,
            Kind::Call => CALL.min(result),
            Kind::Said | Kind::Note => usize::MAX,
        };
        let mut out = String::new();
        let _ = writeln!(out, "### {}\n", piece.head);
        super::verbatim(&mut out, &excerpt(piece.text.trim_end(), cut));
        out
    };
    let added: String = pieces[added_at..].iter().map(render).collect();
    // Whole messages, with the calls and results that followed them.
    let mut units = Vec::<String>::new();
    for piece in &pieces[..added_at] {
        match units.last_mut() {
            Some(unit) if matches!(piece.kind, Kind::Call | Kind::Result) => unit.push_str(&render(piece)),
            _ => units.push(render(piece)),
        }
    }
    let left = tokens.saturating_mul(4).saturating_sub(added.len()) / 4;
    let before = if left == 0 {
        Vec::new()
    } else {
        super::recent(units.into_iter().rev().map(|unit| (unit.len(), unit)).map(|(n, unit)| (unit, n)), left)
    };
    // `recent` always keeps one message; one larger than all the room is left to the transcript.
    let before: Vec<_> = before.into_iter().filter(|unit| unit.len() <= left * 4).collect();
    let mut text = before.concat();
    if !added.is_empty() && since > 0 {
        text.push_str("**After the summary above was written:**\n\n");
    }
    text.push_str(&added);
    Ok(Newest { text, added: added.len(), replaced })
}

fn texts(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str(),
                Some("image") => Some("[picture, in the transcript]"),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn read(record: &Value, at: u64, pieces: &mut Vec<Piece>, waiting: &mut VecDeque<(u64, String)>) {
    let mut push = |kind, head: String, text: String| {
        if !text.trim().is_empty() {
            pieces.push(Piece { at, kind, head, text });
        }
    };
    let content = &record["message"]["content"];
    match record["type"].as_str() {
        Some("user") => {
            for block in content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result") {
                let failed = if block["is_error"] == true { "Failed tool result" } else { "Tool result" };
                push(Kind::Result, failed.into(), texts(&block["content"]));
            }
            let origin = record["origin"]["kind"].as_str();
            let head = match origin {
                Some("task-notification") => "Background report",
                Some("peer") => "Message from another agent",
                Some("human") | None if record["isMeta"] != true => "User",
                _ => "Message from the program",
            };
            push(Kind::Said, head.into(), super::without_reminders(&texts(content)));
        }
        Some("assistant") => {
            for block in content.as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("text") => {
                        let text = super::without_reminders(block["text"].as_str().unwrap_or_default());
                        let kind = if rollover::marker(&text).is_some() { Kind::Note } else { Kind::Said };
                        push(kind, "Assistant".into(), text);
                    }
                    Some("tool_use") => {
                        let name = block["name"].as_str().unwrap_or("tool");
                        push(Kind::Call, format!("Tool call: {name}"), block["input"].to_string());
                    }
                    _ => {}
                }
            }
            if let Some(text) = content.as_str() {
                push(Kind::Said, "Assistant".into(), text.to_owned());
            }
        }
        Some("attachment") if record["attachment"]["type"] == "queued_command" => {
            let sent = &record["attachment"];
            let head = match sent["origin"]["kind"].as_str() {
                Some("human") | None if sent["commandMode"] != "task-notification" => "User, while the turn ran",
                Some("peer") => "Message from another agent",
                _ => "Background report",
            };
            push(Kind::Said, head.into(), texts(&sent["prompt"]));
        }
        Some("system") if record["subtype"] == "task_notification" => {
            let said = ["summary", "content", "result"].iter().find_map(|key| record[*key].as_str()).unwrap_or("");
            let task = record["task_id"].as_str().unwrap_or("unknown");
            let status = record["status"].as_str().unwrap_or("unknown");
            push(Kind::Said, "Background report".into(), format!("Task {task}: {status}\n{said}"));
        }
        Some("queue-operation") => match record["operation"].as_str() {
            Some("enqueue") => {
                if let Some(text) = record["content"].as_str().filter(|text| !text.trim().is_empty()) {
                    waiting.push_back((at, text.to_owned()));
                }
            }
            Some("remove") => {
                let gone = record["content"].as_str();
                let place = waiting.iter().position(|(_, text)| Some(text.as_str()) == gone).unwrap_or(0);
                waiting.remove(place);
            }
            Some("popAll") => waiting.clear(),
            _ => drop(waiting.pop_front()),
        },
        _ => {}
    }
}

/// Keeps the session's current rollover note ([`rollover::current`]) and drops the earlier ones it
/// replaced; the ones the handover already has on top are only pointed at.
fn one_note(pieces: &mut Vec<Piece>, on_top: Option<&str>) {
    let notes: Vec<_> = pieces.iter().filter(|p| p.kind == Kind::Note).map(|p| p.text.as_str()).collect();
    let keep = rollover::current(&notes).start;
    let mut seen = 0;
    pieces.retain_mut(|piece| {
        if piece.kind != Kind::Note {
            return true;
        }
        seen += 1;
        let note = rollover::marker(&piece.text).and_then(|m| m.note);
        if on_top.zip(note).is_some_and(|(top, note)| top.contains(note.trim())) {
            piece.text = "(This is the note at the top of the handover.)".into();
        }
        seen > keep
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) fn write(name: &str, records: &[Value]) -> std::path::PathBuf {
        let file = std::env::temp_dir().join(format!("cs-newest-{name}-{}.jsonl", std::process::id()));
        std::fs::write(&file, records.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
        file
    }

    fn said(text: &str) -> Value {
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":text}],"stop_reason":"end_turn"}})
    }

    fn report(text: &str) -> Value {
        json!({"type":"user","origin":{"kind":"task-notification"},"message":{"role":"user","content":text}})
    }

    fn end(file: &Path) -> u64 {
        std::fs::metadata(file).unwrap().len()
    }

    #[test]
    fn what_came_in_since_is_whole_and_older_messages_fill_the_room() {
        let old = [report("old report"), said(&"x".repeat(900)), said("just before")];
        let file = write("since", &old);
        let since = end(&file);
        let big = "line of output\n".repeat(2_000);
        let new = [
            report(&format!("<task-notification>{}</task-notification>", "finding ".repeat(1_000))),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"cargo test"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":big}]}}),
            json!({"type":"attachment","attachment":{"type":"queued_command","prompt":"second report","commandMode":"task-notification"}}),
            json!({"type":"queue-operation","operation":"enqueue","content":"third report"}),
        ];
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.extend(new.iter().map(|r| format!("{r}\n")));
        std::fs::write(&file, text).unwrap();
        let made = newest(&file, end(&file), since, 4_500, 60_000, None).unwrap();
        assert_eq!(made.text.matches("finding ").count(), 1_000, "a report is never cut");
        assert!(made.text.contains("cargo test") && made.text.contains("[… middle omitted …]"));
        assert!(made.text.contains("second report") && made.text.contains("third report"));
        assert!(made.text.contains("just before") && !made.replaced);
        // No room: only what came in, all of it.
        let tight = newest(&file, end(&file), since, 0, 100, None).unwrap();
        assert!(!tight.text.contains("just before") && tight.text.matches("finding ").count() == 1_000);
        assert!(tight.added < made.added, "results are cut shorter once much came in");
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn a_delivered_report_is_there_once_and_a_compaction_replaces_what_came_before() {
        let file = write(
            "once",
            &[
                json!({"type":"queue-operation","operation":"enqueue","content":"the blocker"}),
                json!({"type":"queue-operation","operation":"dequeue"}),
                report("the blocker"),
                said("ok"),
            ],
        );
        let made = newest(&file, end(&file), 0, 1_000, 60_000, None).unwrap();
        assert_eq!(made.text.matches("the blocker").count(), 1);
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"type\":\"system\",\"subtype\":\"compact_boundary\"}\n");
        let since = text.len() as u64;
        std::fs::write(&file, &text).unwrap();
        assert!(newest(&file, since, 0, 1_000, 60_000, None).unwrap().replaced);
        assert!(!newest(&file, since, since, 1_000, 60_000, None).unwrap().replaced);
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn eighty_five_notes_leave_the_newest_complete_one_and_what_changed_after_it() {
        let full = |n: usize| format!("Note {n}. {}\n\nROLLOVER: READY", "Branch, jobs and next step. ".repeat(40));
        let mut records: Vec<_> = (1..=85).map(|n| said(&full(n))).collect();
        records.push(report("late report"));
        records.push(said("Changed: job 7 is blocked.\n\nROLLOVER: READY"));
        let file = write("notes", &records);
        let made = newest(&file, end(&file), 0, 1_000_000, 10_000_000, None).unwrap();
        assert!(made.text.contains("Note 85.") && !made.text.contains("Note 84."), "one complete note");
        assert!(made.text.contains("job 7 is blocked") && made.text.contains("late report"));
        let top = rollover::marker(&full(85)).unwrap().note.unwrap();
        let made = newest(&file, end(&file), 0, 1_000_000, 10_000_000, Some(&top)).unwrap();
        assert!(!made.text.contains("Note 85.") && made.text.contains("job 7 is blocked"));
        let _ = std::fs::remove_file(file);
    }
}
