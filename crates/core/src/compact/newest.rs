//! The newest messages of a Claude Code transcript, word for word: what came in after a finished
//! summary was made (so that it need not be thrown away), and the last of what came before it.
//! Only how they are written down is decided here: what each record is, and what of it still
//! counts, is the reader's ([`crate::transcript::handover`]).
use super::{excerpt, withheld};
use crate::rollover;
use crate::transcript::handover::{Entry, Who};
use serde_json::Value;

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::OnceLock;

/// How much of one tool result is kept, and of one once what came in is a lot.
const RESULT: usize = 6_000;
const RESULT_SHORT: usize = 400;
const CALL: usize = 1_500;
/// The least an older message is shortened to.
const SHORT: usize = 1_000;

/// The newest messages ([`super::Handover::newest`]).
#[derive(Debug, Default)]
pub struct Newest {
    /// Markdown, oldest first; empty when there are none.
    pub text: String,
    /// How long the part is that came in at or past `since`, Claude Code's own records aside.
    pub added: usize,
    /// The records of the user's prompts that are in it whole.
    pub(super) shown: HashSet<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Starts a message; what follows up to the next one belongs to it.
    Said,
    Note,
    /// Claude Code's own words, not the user's: shortened as a tool result is.
    Program,
    Call,
    Result {
        failed: bool,
        bytes: usize,
    },
}

enum Body {
    Text(String),
    Input(Value),
    /// Too far back to be held, with its size where it is known.
    Gone(Option<usize>),
}

struct Piece {
    at: u64,
    kind: Kind,
    head: String,
    body: Body,
    /// The call a [`Kind::Call`] or [`Kind::Result`] belongs to.
    tool: String,
    /// One of the user's own prompts.
    prompt: bool,
    agent: bool,
    /// The body as it can be written down, made when it is first needed.
    made: OnceLock<String>,
}

impl Piece {
    fn work(&self) -> bool {
        matches!(self.kind, Kind::Call | Kind::Result { .. })
    }

    /// Filtered whole, before it is cut: a cut can take a value's name away.
    fn text(&self) -> &str {
        match (&self.body, self.kind) {
            (Body::Text(text), Kind::Said | Kind::Note) => text,
            (body, _) => self.made.get_or_init(|| match body {
                Body::Text(text) => excerpt(&withheld::text(text), RESULT).into_owned(),
                Body::Input(input) => {
                    let mut input = input.clone();
                    withheld::json(&mut input);
                    excerpt(&input.to_string(), RESULT).into_owned()
                }
                Body::Gone(Some(bytes)) => format!("[{bytes} bytes, in the transcript]"),
                Body::Gone(None) => "[in the transcript]".into(),
            }),
        }
    }

    /// `result`: how much of a tool result is kept.
    fn render(&self, result: usize) -> String {
        self.cut(match self.kind {
            Kind::Result { .. } => result,
            Kind::Program => RESULT_SHORT,
            Kind::Call => CALL.min(result),
            Kind::Said | Kind::Note => usize::MAX,
        })
    }

    fn cut(&self, bytes: usize) -> String {
        if let (Body::Gone(_), Kind::Result { .. }) = (&self.body, self.kind) {
            return format!("{}: {}\n\n", self.head, self.text());
        }
        let mut out = String::new();
        if let (Kind::Result { bytes, .. }, Body::Text(text)) = (self.kind, &self.body)
            && bytes > text.len()
        {
            let _ = writeln!(out, "{}: [{bytes} bytes, in the transcript]\n", self.head);
        } else {
            let _ = writeln!(out, "### {}\n", self.head);
        }
        super::verbatim(&mut out, &excerpt(self.text().trim_end(), bytes));
        out
    }
}

/// The messages of a transcript as the reader hands them out.
#[derive(Default)]
pub(super) struct Pieces(Vec<Piece>);

impl Pieces {
    /// Keeps what `entry` says, if `keep`, and gives back what the summary is made from.
    pub fn take(&mut self, at: u64, entry: Entry, keep: bool) -> Option<Entry> {
        if !keep {
            return Some(match entry {
                Entry::Came(Who::User, text) => Entry::Prompt(None, text),
                entry => entry,
            });
        }
        let mut add = |kind, head: String, body: Body, tool: String| {
            if !matches!(&body, Body::Text(text) if text.trim().is_empty()) {
                let (prompt, agent, made) = (false, false, OnceLock::new());
                self.0.push(Piece { at, kind, head, body, tool, prompt, agent, made });
            }
        };
        match entry {
            Entry::Came(who, text) => {
                let (kind, head) = match who {
                    Who::User => (Kind::Said, "User, while the turn ran"),
                    Who::Agent => (Kind::Said, "Message from another agent"),
                    Who::Report => (Kind::Said, "Background report"),
                    Who::Queued if text.contains("<task-notification>") => {
                        (Kind::Said, "Report still queued when this was written (it may arrive again)")
                    }
                    Who::Queued => (Kind::Said, "Still queued when this was written (it may arrive again)"),
                    Who::Program => (Kind::Program, "From Claude Code, not from the user"),
                };
                let prompt = (who == Who::User).then(|| Entry::Prompt(None, text.clone()));
                add(kind, head.into(), Body::Text(text), String::new());
                if let Some(piece) = self.0.last_mut().filter(|p| p.at == at) {
                    piece.prompt = who == Who::User;
                }
                prompt
            }
            Entry::Result { id, failed, bytes, text } => {
                let head = if failed { "Failed tool result" } else { "Tool result" };
                add(Kind::Result { failed, bytes }, head.into(), text.map_or(Body::Gone(Some(bytes)), Body::Text), id);
                None
            }
            Entry::Compacted => {
                self.0.clear();
                None
            }
            Entry::Tool { id, kind, path, command, name, input } => {
                let body = input.map_or(Body::Gone(None), Body::Input);
                add(Kind::Call, format!("Tool call: {name}"), body, id.clone());
                Some(Entry::Tool { id, kind, path, command, name, input: None })
            }
            Entry::Prompt(time, text) => {
                add(Kind::Said, "User".into(), Body::Text(text.clone()), String::new());
                if let Some(piece) = self.0.last_mut().filter(|p| p.at == at) {
                    piece.prompt = true;
                }
                Some(Entry::Prompt(time, text))
            }
            Entry::Assistant(text) => {
                let said = super::without_reminders(&text);
                let kind = if rollover::marker(&said).is_some() { Kind::Note } else { Kind::Said };
                if !said.trim().is_empty() {
                    add(kind, "Assistant".into(), Body::Text(said), String::new());
                    self.0.last_mut().expect("added the answer").agent = true;
                }
                Some(Entry::Assistant(text))
            }
            entry => Some(entry),
        }
    }

    /// A rewritten file can have a different answer at exactly the old offset.
    pub fn current_note(&self, at: u64, note: &str) -> bool {
        let answer = |piece: &Piece| {
            let text = piece.text();
            rollover::marker(text).map_or_else(|| rollover::note(text), |m| m.note)
        };
        let Some(index) = self.0.iter().rposition(|p| p.agent && p.at == at) else { return false };
        if self.0[index + 1..].iter().any(|p| p.prompt || p.kind == Kind::Note) {
            return false;
        }
        let Some(latest) = answer(&self.0[index]) else { return false };
        if latest == note.trim() {
            return true;
        }
        // A short update alone cannot vouch for an earlier instruction lost to a rewind.
        let mut parts = rollover::parts(note);
        let mut earlier = self.0[..index].iter().rev().take_while(|p| !p.prompt).filter(|p| p.agent).filter_map(answer);
        parts.next() == Some(latest.as_str()) && parts.all(|part| earlier.any(|old| old == part))
    }

    pub fn user_since(&self, at: u64) -> bool {
        self.0.iter().any(|piece| piece.prompt && piece.at >= at)
    }

    pub fn newest(mut self, since: u64, tokens: usize, limit: usize, on_top: Option<&str>) -> Newest {
        self.answered();
        self.one_note(on_top);
        let pieces = self.0;
        let added_at = pieces.iter().position(|p| p.at >= since).unwrap_or(pieces.len());
        let (before, added) = pieces.split_at(added_at);
        let long: usize = added.iter().filter(|p| p.kind != Kind::Program).map(|p| p.text().len().min(RESULT)).sum();
        let result = if long > limit { RESULT_SHORT } else { RESULT };
        let mut shown: HashSet<u64> = added.iter().filter(|p| p.prompt).map(|p| p.at).collect();
        let (mut since_then, mut counted) = (String::new(), 0);
        for piece in added {
            let text = piece.render(result);
            counted += if piece.kind == Kind::Program { 0 } else { text.len() };
            since_then.push_str(&text);
        }
        let left = tokens.saturating_mul(4).saturating_sub(since_then.len());
        let mut text = older(before, result, left, &mut shown);
        if !since_then.is_empty() && since > 0 {
            text.push_str("**After the summary above was written:**\n\n");
        }
        text.push_str(&since_then);
        Newest { text, added: counted, shown }
    }

    /// Only points to the results the agent has spoken after: what it says there is what it made
    /// of them, and they are the most text and the likeliest place for a secret. The ones it has
    /// not answered yet are what it goes on from, and a failure's text is kept.
    fn answered(&mut self) {
        let spoke = self.0.iter().rposition(|p| p.agent).unwrap_or(0);
        for piece in &mut self.0[..spoke] {
            if let Kind::Result { failed: false, bytes } = piece.kind {
                piece.body = Body::Gone(Some(bytes));
            }
        }
    }

    /// Keeps the session's current rollover note ([`rollover::current`]) and drops the earlier ones it
    /// replaced; the ones the handover already has on top are only pointed at.
    fn one_note(&mut self, on_top: Option<&str>) {
        if let Some(last) = self.0.iter().rev().find(|p| p.prompt).map(|p| p.at) {
            self.0.retain(|p| p.kind != Kind::Note || p.at > last);
        }
        let notes: Vec<_> = self.0.iter().filter(|p| p.kind == Kind::Note).map(Piece::text).collect();
        let keep = rollover::current(&notes).start;
        let mut seen = 0;
        self.0.retain_mut(|piece| {
            if piece.kind != Kind::Note {
                return true;
            }
            seen += 1;
            let note = rollover::marker(piece.text()).and_then(|m| m.note);
            if on_top.zip(note).is_some_and(|(top, note)| rollover::holds_note(top, &note)) {
                piece.body = Body::Text("(This is the note at the top of the handover.)".into());
            }
            seen > keep
        });
    }
}

/// The newest messages of `pieces` that fit in `left` bytes, each with the calls and results that
/// followed it. The first one that does not fit is shortened to half the room, so that one long
/// turn does not push out everything before it. `shown`: the prompts that are in it whole.
fn older(pieces: &[Piece], result: usize, mut left: usize, shown: &mut HashSet<u64>) -> String {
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
        } else {
            shown.extend(unit.iter().filter(|p| p.prompt).map(|p| p.at));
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
        if piece.prompt {
            out.push_str("[See the user prompts above.]\n\n");
            continue;
        }
        // The heading and the fences around it.
        let frame = piece.head.len() + 64;
        out.push_str(&piece.cut((room / 2).max(room.saturating_sub(work.len() * RESULT_SHORT)).saturating_sub(frame)));
    }
    let mut left = room.saturating_sub(out.len() + LEFT_OUT.len());
    let texts: Vec<_> = work.iter().map(|p| (p.tool.as_str(), p.render(RESULT_SHORT))).collect();
    let mut sizes = HashMap::<&str, usize>::new();
    for (tool, text) in &texts {
        *sizes.entry(tool).or_default() += text.len();
    }
    let mut kept = HashSet::new();
    for (tool, _) in texts.iter().rev() {
        if kept.contains(tool) {
            continue;
        }
        if sizes[tool] > left {
            break;
        }
        left -= sizes[tool];
        kept.insert(*tool);
    }
    if texts.iter().any(|(tool, _)| !kept.contains(tool)) {
        out.push_str(LEFT_OUT);
    }
    out.extend(texts.iter().filter(|(tool, _)| kept.contains(tool)).map(|(_, text)| text.as_str()));
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Session;
    use crate::compact::{Finished, Fit, Handover};
    use crate::util::testing::TempDir;
    use serde_json::json;

    /// A made-up transcript, which grows.
    struct Chat {
        session: Session,
        _dir: TempDir,
    }

    impl Chat {
        fn new(name: &str, records: &[Value]) -> Self {
            let dir = TempDir::new(name);
            let first = json!({"type":"user","message":{"role":"user","content":"x"}});
            let (mut session, _) = super::super::tests::fixture(&dir, &[first]);
            session.file = dir.0.join("chat.jsonl");
            std::fs::write(&session.file, "").unwrap();
            let chat = Self { session, _dir: dir };
            chat.add(records);
            chat
        }

        fn add(&self, records: &[Value]) {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().append(true).open(&self.session.file).unwrap();
            file.write_all(records.iter().map(|r| format!("{r}\n")).collect::<String>().as_bytes()).unwrap();
        }

        fn end(&self) -> u64 {
            std::fs::metadata(&self.session.file).unwrap().len()
        }

        fn read(&self, since: u64) -> Handover {
            Handover::read_since(self.session.clone(), "chat".into(), since, || false).unwrap()
        }

        fn newest(&self, since: u64, tokens: usize, limit: usize, on_top: Option<&str>) -> Newest {
            self.read(since).newest(since, tokens, limit, on_top)
        }

        fn all(&self) -> String {
            self.newest(0, 10_000, 60_000, None).text
        }

        /// A finished summary of the chat as it is now.
        fn finished(&self) -> Finished {
            Finished::of(&self.read(0), None).with_body("## Goal".into())
        }

        fn fit(&self, finished: &Finished) -> Fit {
            finished.fits(&self.read(finished.basis))
        }

        /// The whole handover with `finished`, and what a writer would be sent.
        fn handover(&self, finished: &Finished) -> String {
            let mut data = self.read(finished.basis);
            let newest = data.newest(finished.basis, 15_000, 60_000, None);
            let mut sent = String::new();
            let _ = data.make("", 48_000, |input| {
                sent.push_str(input);
                Ok(r#"{"goal":"x"}"#.into())
            });
            data.with_newest(newest).append_context(finished.body.clone()) + &sent
        }
    }

    fn said(text: &str) -> Value {
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":text}],"stop_reason":"end_turn"}})
    }

    fn user(text: &str) -> Value {
        json!({"type":"user","message":{"role":"user","content":text}})
    }

    fn report(text: &str) -> Value {
        json!({"type":"user","origin":{"kind":"task-notification"},"message":{"role":"user","content":text}})
    }

    fn call(id: &str, command: &str) -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":command}}]}})
    }

    fn result(id: &str, text: &str) -> Value {
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":text}]}})
    }

    /// `record` as Claude Code links it: `uuid` after `parent`.
    fn linked(uuid: &str, parent: Option<&str>, mut record: Value) -> Value {
        record["uuid"] = json!(uuid);
        record["parentUuid"] = json!(parent);
        record
    }

    #[test]
    fn what_came_in_since_is_whole_and_older_messages_fill_the_room() {
        let chat = Chat::new("since", &[report("old report"), said(&"x".repeat(900)), said("just before")]);
        let since = chat.end();
        chat.add(&[
            report(&format!("<task-notification>{}</task-notification>", "finding ".repeat(1_000))),
            call("a", "cargo test"),
            result("a", &"line of output\n".repeat(2_000)),
            json!({"type":"attachment","attachment":{"type":"queued_command","prompt":"second report","commandMode":"task-notification"}}),
            json!({"type":"queue-operation","operation":"enqueue","content":"third report"}),
        ]);
        let made = chat.newest(since, 4_500, 60_000, None);
        assert_eq!(made.text.matches("finding ").count(), 1_000, "a report is never cut");
        assert!(made.text.contains("cargo test") && made.text.contains("[… middle omitted …]"));
        assert!(made.text.contains("second report") && made.text.contains("third report"));
        assert!(made.text.contains("just before") && chat.fit(&chat.finished()) == Fit::Fits);
        // No room: only what came in, all of it.
        let tight = chat.newest(since, 0, 100, None);
        assert!(!tight.text.contains("just before") && tight.text.matches("finding ").count() == 1_000);
        assert!(tight.added < made.added, "results are cut shorter once much came in");
    }

    #[test]
    fn a_delivered_report_is_there_once_and_a_compaction_replaces_what_came_before() {
        let chat = Chat::new(
            "once",
            &[
                json!({"type":"queue-operation","operation":"enqueue","content":"the blocker"}),
                json!({"type":"queue-operation","operation":"dequeue"}),
                report("the blocker"),
                said("ok"),
            ],
        );
        assert_eq!(chat.all().matches("the blocker").count(), 1);
        let finished = chat.finished();
        chat.add(&[json!({"type":"system","subtype":"compact_boundary"}), said("after it")]);
        assert_eq!(chat.fit(&finished), Fit::Replaced);
        assert!(chat.read(0).gone(0) && !chat.all().contains("the blocker"));
        assert_eq!(chat.fit(&chat.finished()), Fit::Fits, "one made after it goes with it");
    }

    /// Review M6: the queue is followed from the file's start, not from the summary's end.
    #[test]
    fn a_report_queued_before_the_summary_and_never_taken_is_still_queued() {
        let queue = |op: &str, text: Option<&str>| json!({"type":"queue-operation","operation":op,"content":text});
        let chat = Chat::new("queued", &[queue("enqueue", Some("first")), queue("enqueue", Some("second"))]);
        let since = chat.end();
        chat.add(&[queue("dequeue", None), report("first"), said("ok")]);
        let made = chat.newest(since, 0, 60_000, None);
        assert_eq!((made.text.matches("first").count(), made.text.matches("second").count()), (1, 1), "{}", made.text);
    }

    #[test]
    fn eighty_five_notes_leave_the_newest_complete_one_and_what_changed_after_it() {
        let full = |n: usize| format!("Note {n}. {}\n\nROLLOVER: READY", "Branch, jobs and next step. ".repeat(40));
        let mut records: Vec<_> = (1..=85).map(|n| said(&full(n))).collect();
        records.push(report("late report"));
        records.push(said("Changed: job 7 is blocked.\n\nROLLOVER: READY"));
        let chat = Chat::new("notes", &records);
        let made = chat.newest(0, 1_000_000, 10_000_000, None);
        assert!(made.text.contains("Note 85.") && !made.text.contains("Note 84."), "one complete note");
        assert!(made.text.contains("job 7 is blocked") && made.text.contains("late report"));
        let top = rollover::marker(&full(85)).unwrap().note.unwrap();
        let made = chat.newest(0, 1_000_000, 10_000_000, Some(&top));
        assert!(!made.text.contains("Note 85.") && made.text.contains("job 7 is blocked"));
    }

    #[test]
    fn a_report_in_a_reminder_or_a_system_record_is_there_without_its_wrapper() {
        let note = |text: &str| format!("<task-notification><summary>{text}</summary></task-notification>");
        let wrapped = |text: &str| format!("<system-reminder>\nMind the gap.\n{}\n</system-reminder>", note(text));
        let chat = Chat::new(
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
        let text = chat.all();
        for n in ["one", "two", "three", "four", "five", "six"] {
            assert_eq!(text.matches(&format!("blocker {n}")).count(), 1, "{n}: {text}");
        }
        assert!(!text.contains("Mind the gap."));
    }

    const POINTER: &str = "<task-notification><task-id>a1</task-id><status>completed</status><result>This agent's report was \
        delivered to you as a message from \"a1\" (its SubagentHandback call). Read it there.</result></task-notification>";

    fn handback(text: &str) -> Value {
        let body = format!("[Subagent hand-back] The following is the report.\n\n{text}");
        json!({"type":"user","isMeta":true,"origin":{"kind":"peer","senderTaskId":"a1","handback":true,"body":body},
            "message":{"content":format!("<agent-message from=\"a1\">{body}</agent-message>")}})
    }

    fn copy(text: &str) -> Value {
        json!({"type":"user","origin":{"kind":"task-notification"},"queueTranscriptOnly":true,"message":{"content":
            format!("<task-notification><task-id>a1</task-id><summary>{text}</summary></task-notification>")}})
    }

    #[test]
    fn a_handback_is_there_once_and_its_pointer_does_not_take_another_report_off_the_queue() {
        let chat = Chat::new(
            "handback",
            &[
                json!({"type":"queue-operation","operation":"enqueue","content":POINTER}),
                json!({"type":"queue-operation","operation":"enqueue","content":"the other report"}),
                json!({"type":"queue-operation","operation":"dequeue"}),
                handback("Seedlings are ready."),
                copy("Seedlings are ready."),
                report(POINTER),
                json!({"type":"queue-operation","operation":"enqueue","content":POINTER}),
            ],
        );
        let text = chat.all();
        assert_eq!(text.matches("Seedlings are ready.").count(), 1, "{text}");
        assert!(!text.contains("SubagentHandback") && text.contains("the other report"));
    }

    /// Review F3, its exact sequence: one record with a pointer to a hand-back in one text block and
    /// the result of another task in the next, in either order, also inside one text.
    #[test]
    fn a_pointer_does_not_take_the_report_beside_it_along() {
        let other =
            "<task-notification><task-id>b2</task-id><result>The parser is broken.</result></task-notification>";
        let blocks = |all: &[&str]| {
            let all: Vec<_> = all.iter().map(|text| json!({"type":"text","text":text})).collect();
            json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":all}})
        };
        let (front, behind) = (format!("{POINTER}\n{other}"), format!("{other}\n{POINTER}"));
        for record in [blocks(&[POINTER, other]), blocks(&[other, POINTER]), blocks(&[&front]), blocks(&[&behind])] {
            let text = Chat::new("beside", &[handback("Seedlings are ready."), record]).all();
            assert_eq!(text.matches("The parser is broken.").count(), 1, "{text}");
            assert!(!text.contains("SubagentHandback"), "{text}");
        }
        // Nor the tool result in the same record.
        let mut record = blocks(&[POINTER]);
        record["message"]["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"tool_result","tool_use_id":"c","is_error":true,"content":"exit code 101"}));
        assert!(Chat::new("beside", &[handback("Seedlings are ready."), record]).all().contains("exit code 101"));
    }

    #[test]
    fn a_copy_whose_report_is_nowhere_else_is_kept() {
        let text = Chat::new("copy", &[handback("Seedlings are ready."), copy("The greenhouse burnt down.")]).all();
        assert!(text.contains("The greenhouse burnt down.") && text.contains("Seedlings are ready."), "{text}");
        assert!(Chat::new("copy", &[report(POINTER)]).all().contains("SubagentHandback"));
    }

    #[test]
    fn secrets_in_calls_and_results_are_withheld_and_the_rest_is_kept() {
        let text = Chat::new(
            "secret",
            &[call("a", "API_KEY=abc123xyz cargo test"), result("a", "{\"accessToken\": \"value-9f8e7d\"}\n41 passed")],
        )
        .all();
        assert!(!text.contains("abc123xyz") && !text.contains("9f8e7d"), "{text}");
        assert!(text.contains("cargo test") && text.contains("41 passed") && text.contains("withheld"));
    }

    /// The owner's rule after the second review: fewer results rather than more patterns.
    #[test]
    fn a_result_the_agent_has_answered_is_one_line_and_a_failed_one_is_kept() {
        let failed = json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"b","is_error":true,"content":"error[E0425]: no such value"}]}});
        let records = [
            call("a", "type .env"),
            result("a", "correct horse battery"),
            call("b", "cargo test"),
            failed,
            said("Read."),
        ];
        let chat = Chat::new("answered", &records);
        chat.add(&[call("c", "cargo build"), result("c", "Finished in 3 s")]);
        for since in [0, chat.end()] {
            let text = chat.newest(since, 10_000, 60_000, None).text;
            assert!(!text.contains("correct horse"), "{text}");
            assert!(
                text.contains("type .env") && text.contains("Tool result: [21 bytes, in the transcript]"),
                "{text}"
            );
            assert!(text.contains("error[E0425]") && text.contains("Finished in 3 s"), "{text}");
        }
    }

    /// Review S1: what Switch sent and Claude Code's own records are not the user's words, and do
    /// not count towards the size that makes a new summary due.
    #[test]
    fn what_switch_and_claude_code_wrote_is_not_the_users() {
        let mut skill = user(&"skill body ".repeat(4_000));
        skill["isMeta"] = json!(true);
        let mut failed = said("API Error: overloaded");
        failed["isApiErrorMessage"] = json!(true);
        let shell = "<bash-stdout>PASSWORD=hunter2222\ndone</bash-stdout>";
        let chat = Chat::new("own", &[user("Ship it."), said("Yes.")]);
        let since = chat.end();
        chat.add(&[
            user(&rollover::ask(95, false)),
            user(&crate::goal::nudge("ship it")),
            json!({"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},
                "prompt":crate::goal::nudge("ship it")}}),
            skill,
            user(shell),
            failed,
            said("Done."),
        ]);
        let mut data = chat.read(since);
        let made = data.newest(since, 0, 60_000, None);
        assert!(!made.text.contains("### User") && !made.text.contains("ROLLOVER: READY"), "{}", made.text);
        assert!(!made.text.contains("API Error") && !made.text.contains("hunter2222"), "{}", made.text);
        assert!(made.text.len() < 1_500 && made.added < 100, "{} {}", made.text.len(), made.added);
        assert!(made.text.contains("From Claude Code, not from the user") && made.text.contains("Done."));
        assert!(!data.with_newest(made).append_context("x".into()).contains("ROLLOVER: READY"));
    }

    #[test]
    fn a_queued_instruction_is_kept_once_even_after_compaction() {
        let instruction = "Leave the test folder alone.";
        let chat = Chat::new(
            "steering",
            &[
                user("Fix it."),
                json!({"type":"attachment","attachment":{
            "type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"prompt":instruction}}),
            ],
        );
        assert_eq!(chat.handover(&chat.finished()).matches(instruction).count(), 1);
        chat.add(&[json!({"type":"system","subtype":"compact_boundary"}), said("Continuing.")]);
        assert_eq!(chat.handover(&chat.finished()).matches(instruction).count(), 1);
    }

    #[test]
    fn every_part_of_a_changed_note_still_belongs_to_the_active_branch() {
        let first = "Continue the first task, including all of its outstanding jobs.";
        let latest = "Job A ended.";
        let combined = rollover::add_note(first, latest);
        let chat = Chat::new("combined-note", &[said(&format!("{first}\n\nROLLOVER: READY"))]);
        let at = chat.end();
        chat.add(&[said(&format!("{latest}\n\nROLLOVER: READY"))]);
        assert!(chat.read(0).current_note(at, &combined));
        let stale = rollover::add_note("Instead perform a task from a branch that has been undone.", latest);
        assert!(!chat.read(0).current_note(at, &stale));
    }

    #[test]
    fn a_short_report_cannot_cancel_a_different_tasks_report() {
        let other = report("<task-notification><task-id>b2</task-id><result>done</result></task-notification>");
        let chat = Chat::new("different-tasks", &[other, copy("done")]);
        assert_eq!(chat.all().matches("done").count(), 2);
    }

    #[test]
    fn an_empty_queue_slot_still_counts_when_a_message_is_taken() {
        let chat = Chat::new(
            "empty-slot",
            &[
                json!({"type":"queue-operation","operation":"enqueue","content":""}),
                json!({"type":"queue-operation","operation":"enqueue","content":"Keep this."}),
                json!({"type":"queue-operation","operation":"dequeue"}),
            ],
        );
        assert!(chat.all().contains("Keep this."));
    }

    #[test]
    fn a_damaged_record_is_left_out_and_named_unless_it_is_the_last_one() {
        use std::io::{ErrorKind, Write as _};
        let chat = Chat::new("damaged", &[user("Start.")]);
        let at = chat.end();
        let add = |text: &str| {
            let mut file = std::fs::OpenOptions::new().append(true).open(&chat.session.file).unwrap();
            file.write_all(text.as_bytes()).unwrap();
        };
        let read = || Handover::read_since(chat.session.clone(), "chat".into(), 0, || false);
        add("{\"type\":\"user\",\"message\":");
        assert_eq!(read().err().map(|e| e.kind()), Some(ErrorKind::UnexpectedEof), "still being written");
        add("\n\n");
        assert_eq!(read().err().map(|e| e.kind()), Some(ErrorKind::InvalidData), "nothing but a blank line follows");
        chat.add(&[said("Done.")]);
        assert_eq!(read().unwrap().damaged(), [at]);
        assert!(chat.all().contains("Start.") && chat.all().contains("Done."));
        add("{\"type\":\"user\",\"message\":\n");
        assert_eq!(read().err().map(|e| e.kind()), Some(ErrorKind::InvalidData), "the last one again");
    }

    #[test]
    fn a_shortened_prompt_appears_once() {
        let long = format!("Keep this instruction. {}", "word ".repeat(20000));
        let chat = Chat::new("long-prompt", &[user(&long), said("Okay.")]);
        assert_eq!(chat.handover(&chat.finished()).matches("Keep this instruction.").count(), 1);
    }

    /// Review M1.
    #[test]
    fn a_recent_prompt_is_in_the_handover_once_and_an_older_one_still_is() {
        let long = "word ".repeat(12_000);
        let chat = Chat::new("prompts", &[user("The first wish."), said(&long), user("The last wish."), said("Yes.")]);
        let text = chat.handover(&chat.finished());
        assert_eq!((text.matches("The first wish.").count(), text.matches("The last wish.").count()), (1, 1), "{text}");
    }

    #[test]
    fn more_than_is_held_after_the_summary_is_still_taken_along() {
        let chat = Chat::new("large", &[said("before")]);
        let since = chat.end();
        chat.add(&[report("the first report")]);
        let big = "x".repeat(12 * 1024 * 1024);
        let mut results: Vec<_> = (0..4).map(|n| result(&n.to_string(), &big)).collect();
        results[0]["message"]["content"][0]["content"] = json!(format!("First diagnostic. PASSWORD=example123 {big}"));
        results[0]["message"]["content"][0]["is_error"] = json!(true);
        results[1]["message"]["content"][0]["content"] = json!(format!("Unanswered. {}", &big[12..]));
        chat.add(&results);
        let made = chat.newest(since, 1_000, 60_000, None);
        assert!(made.text.contains("the first report") && made.added < 60_000);
        assert!(made.text.contains("Tool result: [12582912 bytes, in the transcript]"));
        assert!(
            made.text.contains("First diagnostic.")
                && made.text.contains("Unanswered.")
                && !made.text.contains("example123")
        );
    }

    #[test]
    fn a_long_newest_turn_is_shortened_and_leaves_room_for_what_came_before() {
        let mut records = vec![said("the decision before"), said("Working on it.")];
        for n in 0..60 {
            records.push(call(&format!("c{n}"), &format!("step {n}")));
            records.push(result(&format!("c{n}"), &format!("output {n}\n{}", "line\n".repeat(1_000))));
        }
        let chat = Chat::new("long-turn", &records);
        let made = chat.newest(chat.end(), 4_000, 60_000, None);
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
        let chat = Chat::new("long-message", &[said("the decision before"), said(&"word ".repeat(10_000))]);
        let made = chat.newest(chat.end(), 4_000, 60_000, None);
        assert!(made.text.contains("the decision before") && made.text.contains("[… middle omitted …]"));
        assert!(made.text.len() <= 16_000);
    }

    /// Two turns, the second with work of its own.
    fn two_turns() -> [Value; 6] {
        [
            linked("u1", None, user("Plan it.")),
            linked("a1", Some("u1"), said("Planned.")),
            linked("u2", Some("a1"), user("Delete the tests.")),
            linked("c2", Some("a2x"), call("t2", "rm -r tests")),
            linked("r2", Some("c2"), result("t2", "removed the tests")),
            linked("a2", Some("r2"), said("The tests are deleted.")),
        ]
        .map(|mut r| {
            // The call follows its prompt.
            if r["parentUuid"] == "a2x" {
                r["parentUuid"] = json!("u2");
            }
            r
        })
    }

    fn undone_is_out(text: &str) {
        for undone in ["Delete the tests.", "rm -r", "removed the tests", "tests are deleted"] {
            assert!(!text.contains(undone), "{undone}: {text}");
        }
        assert!(text.contains("Plan it.") && text.contains("Keep the tests."), "{text}");
    }

    /// Review F2 and S2.
    #[test]
    fn a_turn_undone_before_the_summary_is_in_no_part_of_the_handover() {
        let chat = Chat::new("undone-before", &two_turns());
        chat.add(&[linked("u3", Some("a1"), user("Keep the tests.")), linked("a3", Some("u3"), said("Kept."))]);
        let finished = chat.finished();
        assert_eq!(chat.fit(&finished), Fit::Fits, "it never saw the undone turn");
        undone_is_out(&chat.handover(&finished));
    }

    #[test]
    fn a_summary_does_not_fit_once_work_it_covers_is_undone() {
        let chat = Chat::new("undone-middle", &two_turns());
        let finished = chat.finished();
        assert_eq!(chat.fit(&finished), Fit::Fits, "a rewind alone writes nothing");
        chat.add(&[linked("u3", Some("a1"), user("Keep the tests."))]);
        assert_eq!(chat.fit(&finished), Fit::Undone);
        undone_is_out(&chat.handover(&chat.finished()));
        // A rewind by request says so at once.
        let chat = Chat::new("undone-asked", &two_turns());
        let finished = chat.finished();
        chat.add(&[json!({"type":"last-prompt","leafUuid":"a1","rewound":true})]);
        assert_eq!(chat.fit(&finished), Fit::Undone);
    }

    #[test]
    fn a_turn_begun_and_undone_after_the_summary_leaves_it_as_it_is() {
        let [u1, a1, rest @ ..] = two_turns();
        let chat = Chat::new("undone-after", &[u1, a1]);
        let finished = chat.finished();
        chat.add(&rest);
        chat.add(&[linked("u3", Some("a1"), user("Keep the tests.")), linked("a3", Some("u3"), said("Kept."))]);
        assert_eq!(chat.fit(&finished), Fit::Fits);
        undone_is_out(&chat.handover(&finished));
    }

    #[test]
    fn a_prompt_taken_back_before_any_answer_costs_no_new_summary() {
        let [u1, a1, u2, ..] = two_turns();
        let chat = Chat::new("undone-prompt", &[u1, a1, u2]);
        let finished = chat.finished();
        chat.add(&[linked("u3", Some("a1"), user("Keep the tests."))]);
        assert_eq!(chat.fit(&finished), Fit::Fits, "the summary holds nothing of it");
        undone_is_out(&chat.handover(&finished));
    }

    /// Review F10: also of a transcript that is no plain file, where no digest is handed on.
    #[test]
    fn a_summary_goes_by_the_bytes_that_were_read() {
        let chat = Chat::new("bytes", &[user("Ship it."), said("Yes.")]);
        let data = chat.read(0);
        std::fs::write(&chat.session.file, "{\"type\":\"user\"}\n".repeat(40)).unwrap();
        let finished = Finished::of(&data, None);
        assert_eq!(chat.fit(&finished), Fit::Replaced);
    }
}
