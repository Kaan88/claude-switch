//! The newest messages of a Claude Code transcript, word for word: what came in after a finished
//! summary was made (so that it need not be thrown away), and the last of what came before it.
use super::{excerpt, withheld};
use crate::rollover;
use crate::transcript::incoming;
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;
use std::io::{self, BufRead as _, Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// How far back a transcript is read for its newest messages; what came in since the summary is
/// read however much it is.
pub const NEWEST_READ: u64 = 16 * 1024 * 1024;
/// How much of one tool result is kept, and of one once what came in is a lot.
const RESULT: usize = 6_000;
const RESULT_SHORT: usize = 400;
const CALL: usize = 1_500;
/// The least an older message is shortened to.
const SHORT: usize = 1_000;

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
    /// The call a [`Kind::Call`] or [`Kind::Result`] belongs to.
    tool: String,
}

impl Piece {
    fn work(&self) -> bool {
        matches!(self.kind, Kind::Call | Kind::Result)
    }

    /// `result`: how much of a tool result is kept.
    fn render(&self, result: usize) -> String {
        self.cut(match self.kind {
            Kind::Result => result,
            Kind::Call => CALL.min(result),
            Kind::Said | Kind::Note => usize::MAX,
        })
    }

    fn cut(&self, bytes: usize) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "### {}\n", self.head);
        super::verbatim(&mut out, &excerpt(self.text.trim_end(), bytes));
        out
    }
}

/// The newest messages of `file` up to `end`: everything recorded at or past `since`, and before
/// it as many whole messages as fit in `tokens`; one that alone is too long for that is shortened
/// ([`shortened`]). What the user, a background report or the agent said since is never cut; tool
/// results are, and more so once what came in passes `limit` bytes.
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
    let start = since.min(end.saturating_sub(NEWEST_READ));
    // A record is whole from the summary's own end; from anywhere else the first may be cut.
    let cut = start != 0 && start != since;
    let mut handle = std::fs::File::open(file)?;
    handle.seek(SeekFrom::Start(start))?;
    let mut lines = io::BufReader::new(handle.take(end - start));
    let mut line = Vec::new();
    let mut at = start;
    let mut pieces = Vec::new();
    let mut waiting = VecDeque::<(u64, String)>::new();
    let mut replaced = false;
    loop {
        line.clear();
        let from = at;
        at += lines.read_until(b'\n', &mut line)? as u64;
        if at == from {
            break;
        }
        if from == start && cut {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<Value>(&line) else { continue };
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
    if at != end {
        return Err(io::Error::other("the transcript got shorter"));
    }
    for (from, text) in waiting.into_iter().filter(|(_, text)| !incoming::points_to_report(text)) {
        let head = "Report still queued when this was written (it may arrive again)".into();
        pieces.push(Piece { at: from, kind: Kind::Said, head, text, tool: String::new() });
    }
    one_note(&mut pieces, on_top);
    let added_at = pieces.iter().position(|p| p.at >= since).unwrap_or(pieces.len());
    let long: usize = pieces[added_at..].iter().map(|p| p.text.len().min(RESULT)).sum();
    let result = if long > limit { RESULT_SHORT } else { RESULT };
    let added: String = pieces[added_at..].iter().map(|piece| piece.render(result)).collect();
    let left = tokens.saturating_mul(4).saturating_sub(added.len());
    let mut text = before(&pieces[..added_at], result, left);
    if !added.is_empty() && since > 0 {
        text.push_str("**After the summary above was written:**\n\n");
    }
    text.push_str(&added);
    Ok(Newest { text, added: added.len(), replaced })
}

/// The newest messages of `pieces` that fit in `left` bytes, each with the calls and results that
/// followed it. The first one that does not fit is shortened to half the room, so that one long
/// turn does not push out everything before it.
fn before(pieces: &[Piece], result: usize, mut left: usize) -> String {
    let mut kept = Vec::new();
    let mut shortened_one = false;
    let mut end = pieces.len();
    while end > 0 {
        let start = pieces[..end].iter().rposition(|p| !p.work()).unwrap_or(0);
        let unit = &pieces[start..end];
        let mut text: String = unit.iter().map(|piece| piece.render(result)).collect();
        if text.len() > left {
            if shortened_one || left / 2 < SHORT {
                break;
            }
            shortened_one = true;
            text = shortened(unit, left / 2);
        }
        left = left.saturating_sub(text.len());
        kept.push(text);
        end = start;
    }
    kept.reverse();
    kept.concat()
}

/// A message too long for its `room`: what was said first, then as many of its newest calls as
/// fit, each with its result, and a line for the ones left out.
fn shortened(unit: &[Piece], room: usize) -> String {
    const LEFT_OUT: &str = "[Earlier tool calls of this message are left out; they are in the transcript.]\n\n";
    let (said, work) = unit.split_at(unit.iter().take_while(|p| !p.work()).count());
    let mut out = String::new();
    for piece in said {
        // The heading and the fences around it.
        let frame = piece.head.len() + 64;
        out.push_str(&piece.cut((room / 2).max(room.saturating_sub(work.len() * RESULT_SHORT)).saturating_sub(frame)));
    }
    let mut left = room.saturating_sub(out.len() + LEFT_OUT.len());
    let (mut seen, mut kept) = (HashSet::new(), HashSet::new());
    for piece in work.iter().rev().filter(|piece| seen.insert(piece.tool.as_str())) {
        let pair = work.iter().filter(|p| p.tool == piece.tool);
        let size: usize = pair.map(|p| p.render(RESULT_SHORT).len()).sum();
        if size > left {
            break;
        }
        left -= size;
        kept.insert(piece.tool.as_str());
    }
    if work.iter().any(|p| !kept.contains(p.tool.as_str())) {
        out.push_str(LEFT_OUT);
    }
    out.extend(work.iter().filter(|p| kept.contains(p.tool.as_str())).map(|p| p.render(RESULT_SHORT)));
    out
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
    // The report itself is another record.
    if incoming::mirror(record) {
        return;
    }
    let mut push = |kind, head: String, text: String, tool: &str| {
        if !text.trim().is_empty() {
            pieces.push(Piece { at, kind, head, text, tool: tool.to_owned() });
        }
    };
    if let Some(report) = incoming::report(record) {
        return push(Kind::Said, "Background report".into(), report, "");
    }
    let content = &record["message"]["content"];
    match record["type"].as_str() {
        Some("user") => {
            for block in content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result") {
                let failed = if block["is_error"] == true { "Failed tool result" } else { "Tool result" };
                let text = excerpt(&withheld::text(&texts(&block["content"])), RESULT).into_owned();
                push(Kind::Result, failed.into(), text, block["tool_use_id"].as_str().unwrap_or_default());
            }
            let origin = record["origin"]["kind"].as_str();
            let head = match origin {
                Some("task-notification") => "Background report",
                Some("peer") => "Message from another agent",
                Some("human") | None if record["isMeta"] != true => "User",
                _ => "Message from the program",
            };
            let whole = texts(content);
            let mut said = super::without_reminders(&whole);
            if said.trim().is_empty() && matches!(origin, Some("task-notification" | "peer")) {
                // A delivery that is all reminder is still a delivery.
                said = record["origin"]["body"].as_str().map_or(whole, str::to_owned);
            }
            push(Kind::Said, head.into(), said, "");
        }
        Some("assistant") => {
            for block in content.as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("text") => {
                        let text = super::without_reminders(block["text"].as_str().unwrap_or_default());
                        let kind = if rollover::marker(&text).is_some() { Kind::Note } else { Kind::Said };
                        push(kind, "Assistant".into(), text, "");
                    }
                    Some("tool_use") => {
                        let head = format!("Tool call: {}", block["name"].as_str().unwrap_or("tool"));
                        let mut input = block["input"].clone();
                        withheld::json(&mut input);
                        let text = excerpt(&input.to_string(), RESULT).into_owned();
                        push(Kind::Call, head, text, block["id"].as_str().unwrap_or_default());
                    }
                    _ => {}
                }
            }
            if let Some(text) = content.as_str() {
                push(Kind::Said, "Assistant".into(), text.to_owned(), "");
            }
        }
        Some("attachment") if record["attachment"]["type"] == "queued_command" => {
            let sent = &record["attachment"];
            let head = match sent["origin"]["kind"].as_str() {
                Some("human") | None if sent["commandMode"] != "task-notification" => "User, while the turn ran",
                Some("peer") => "Message from another agent",
                _ => "Background report",
            };
            push(Kind::Said, head.into(), texts(&sent["prompt"]), "");
        }
        Some("system") if record["subtype"] == "task_notification" => {
            let said: Vec<_> =
                ["summary", "content", "result"].iter().filter_map(|key| record[*key].as_str()).collect();
            let task = record["task_id"].as_str().unwrap_or("unknown");
            let status = record["status"].as_str().unwrap_or("unknown");
            push(Kind::Said, "Background report".into(), format!("Task {task}: {status}\n{}", said.join("\n")), "");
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
        if on_top.zip(note).is_some_and(|(top, note)| rollover::holds_note(top, &note)) {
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

    fn call(id: &str, command: &str) -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":command}}]}})
    }

    fn result(id: &str, text: &str) -> Value {
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":text}]}})
    }

    #[test]
    fn a_report_in_a_reminder_or_a_system_record_is_there_without_its_wrapper() {
        let note = |text: &str| format!("<task-notification><summary>{text}</summary></task-notification>");
        let wrapped = |text: &str| format!("<system-reminder>\nMind the gap.\n{}\n</system-reminder>", note(text));
        let file = write(
            "wrapped",
            &[
                report(&wrapped("blocker one")),
                json!({"type":"system","message":{"content":note("blocker two")}}),
                json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":[
                    {"type":"text","text":wrapped("blocker three")},{"type":"text","text":note("blocker four")}]}}),
                json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification",
                    "prompt":wrapped("blocker five")}}),
                report("<system-reminder>All of it a reminder: blocker six</system-reminder>"),
            ],
        );
        let made = newest(&file, end(&file), 0, 10_000, 60_000, None).unwrap();
        for n in ["one", "two", "three", "four", "five", "six"] {
            assert_eq!(made.text.matches(&format!("blocker {n}")).count(), 1, "{n}: {}", made.text);
        }
        assert!(!made.text.contains("Mind the gap."));
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn a_handback_is_there_once_and_its_pointer_does_not_take_another_report_off_the_queue() {
        let pointer = "<task-notification><task-id>a1</task-id><status>completed</status><result>This agent's report was \
            delivered to you as a message from \"a1\" (its SubagentHandback call). Read it there.</result></task-notification>";
        let body = "[Subagent hand-back] The following is the report.\n\nSeedlings are ready.";
        let file = write(
            "handback",
            &[
                json!({"type":"queue-operation","operation":"enqueue","content":pointer}),
                json!({"type":"queue-operation","operation":"enqueue","content":"the other report"}),
                json!({"type":"queue-operation","operation":"dequeue"}),
                json!({"type":"user","isMeta":true,"origin":{"kind":"peer","senderTaskId":"a1","handback":true,"body":body},
                    "message":{"content":format!("<agent-message from=\"a1\">{body}</agent-message>")}}),
                json!({"type":"user","origin":{"kind":"task-notification"},"queueTranscriptOnly":true,
                    "message":{"content":"<task-notification><summary>Seedlings are ready.</summary></task-notification>"}}),
                report(pointer),
                json!({"type":"queue-operation","operation":"enqueue","content":pointer}),
            ],
        );
        let made = newest(&file, end(&file), 0, 10_000, 60_000, None).unwrap();
        assert_eq!(made.text.matches("Seedlings are ready.").count(), 1, "{}", made.text);
        assert!(!made.text.contains("SubagentHandback") && made.text.contains("the other report"));
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn secrets_in_calls_and_results_are_withheld_and_the_rest_is_kept() {
        let file = write(
            "secret",
            &[call("a", "API_KEY=abc123xyz cargo test"), result("a", "{\"accessToken\": \"value-9f8e7d\"}\n41 passed")],
        );
        let made = newest(&file, end(&file), 0, 10_000, 60_000, None).unwrap();
        assert!(!made.text.contains("abc123xyz") && !made.text.contains("9f8e7d"), "{}", made.text);
        assert!(made.text.contains("cargo test") && made.text.contains("41 passed") && made.text.contains("withheld"));
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn more_than_is_read_back_after_the_summary_is_still_taken_along() {
        let file = write("large", &[said("before")]);
        let since = end(&file);
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str(&format!("{}\n", report("the first report")));
        let big = "x".repeat(6 * 1024 * 1024);
        for n in 0..3 {
            text.push_str(&format!("{}\n", result(&n.to_string(), &big)));
        }
        std::fs::write(&file, text).unwrap();
        assert!(end(&file) - since > NEWEST_READ);
        let made = newest(&file, end(&file), since, 1_000, 60_000, None).unwrap();
        assert!(made.text.contains("the first report") && made.added < 60_000);
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn a_long_newest_turn_is_shortened_and_leaves_room_for_what_came_before() {
        let mut records = vec![said("the decision before"), said("Working on it.")];
        for n in 0..60 {
            records.push(call(&format!("c{n}"), &format!("step {n}")));
            records.push(result(&format!("c{n}"), &format!("output {n}\n{}", "line\n".repeat(1_000))));
        }
        let file = write("long-turn", &records);
        let made = newest(&file, end(&file), end(&file), 4_000, 60_000, None).unwrap();
        assert!(made.text.len() <= 16_000, "{}", made.text.len());
        assert!(made.text.contains("the decision before") && made.text.contains("Working on it."));
        assert!(
            made.text.contains("Earlier tool calls")
                && made.text.contains("step 59")
                && !made.text.contains("step 0\"")
        );
        for n in 0..60 {
            assert_eq!(
                made.text.contains(&format!("step {n}\"")),
                made.text.contains(&format!("output {n}\n")),
                "pair {n}"
            );
        }
        // One long message alone, likewise.
        let file = write("long-message", &[said("the decision before"), said(&"word ".repeat(10_000))]);
        let made = newest(&file, end(&file), end(&file), 4_000, 60_000, None).unwrap();
        assert!(made.text.contains("the decision before") && made.text.contains("[… middle omitted …]"));
        assert!(made.text.len() <= 16_000);
        let _ = std::fs::remove_file(file);
    }
}
