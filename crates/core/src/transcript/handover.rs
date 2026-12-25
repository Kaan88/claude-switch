//! The one reader of a transcript for a handover: the summary's evidence, the local facts and the
//! newest messages word for word ([`crate::compact`]) all come from the entries it hands out, so
//! that they agree on what each record is. Shares the view's record, tool, task and branch
//! parsers, without opening agent sidecars or the tool-result/picture pipeline.
//!
//! Whether a turn was undone by a rewind only shows in what comes after it ([`active::Active`]), so
//! the entries are held until the whole file is read; those off the active branch are left out.
use super::*;
use crate::handed_over::hex_lower;
use incoming::Notified;
use std::collections::{HashSet, VecDeque};
use std::io::BufReader;

pub(crate) enum Entry {
    Prompt(Option<String>, String),
    Assistant(String),
    Tool {
        id: String,
        kind: &'static str,
        path: Option<String>,
        command: Option<String>,
        name: String,
        /// With [`Reading::newest`] only; `None` too for one far back ([`HELD`]).
        input: Option<Value>,
    },
    /// A tool call that came back as an error (`is_error`), with the start and end of its text.
    /// A call the user declined is not a failure and is left out.
    Failed {
        id: String,
        text: String,
    },
    /// Any call's result, with [`Reading::newest`] only; `text` as `Tool::input`.
    Result {
        id: String,
        failed: bool,
        bytes: usize,
        text: Option<String>,
    },
    /// The native agent's notice that background work ended (`claude_switch_agent::news`),
    /// which no model answer followed: the model never read it, so the summary carries it. It
    /// is the program's, not the user's words.
    Notice(String),
    /// What reached the agent and is no prompt that started a turn, with [`Reading::newest`] only.
    Came(Who, String),
    /// Claude Code compacted the conversation here, with [`Reading::newest`] only.
    Compacted,
    /// The native agent replaced its conversation (an undo made final, a compaction): what came
    /// before is set aside, and the entries that follow are the conversation as it now is.
    Reset,
}

/// Whose words an [`Entry::Came`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    /// The user's, sent while a turn ran.
    User,
    Agent,
    Report,
    /// A message or report still in the queue at the file's end.
    Queued,
    /// Claude Code's own record (a reminder, a skill's text, a command's output).
    Program,
}

/// What a caller of [`read`] wants beside the summary's evidence.
#[derive(Clone, Copy, Default)]
pub(crate) struct Reading {
    /// The native agent's unanswered notices.
    pub notices: bool,
    /// The entries for the newest messages, and [`Snapshot::since`] for this offset.
    pub newest: Option<u64>,
}

pub(crate) struct Snapshot {
    pub tasks: Vec<Task>,
    pub size: u64,
    /// SHA-256 of those `size` bytes, as they were read.
    pub digest: String,
    /// The same for a transcript that may be handed over for good (a plain file).
    pub source: Option<crate::handed_over::SourceDigest>,
    pub since: Since,
    hidden: BTreeSet<u64>,
    compacted: Option<u64>,
    /// Where the damaged records are that were left out, with [`Reading::newest`] only.
    pub damaged: Vec<u64>,
}

impl Snapshot {
    /// Whether the record at `at` is no longer part of the conversation: undone by a rewind, or
    /// before Claude Code's last compaction.
    pub fn gone(&self, at: u64) -> bool {
        self.hidden.contains(&at) || self.compacted.is_some_and(|c| at < c)
    }

    /// Whether Claude Code compacted the conversation at or past `at`.
    pub fn compacted_since(&self, at: u64) -> bool {
        self.compacted.is_some_and(|c| c >= at)
    }
}

/// The transcript at [`Reading::newest`], for what was made from it then.
#[derive(Default)]
pub(crate) struct Since {
    /// SHA-256 of the bytes before it; `None` when the file is shorter.
    pub digest: Option<String>,
    /// Work before it was part of the conversation then and is undone now.
    pub undone: bool,
}

/// How much of the tool calls and results is held for the newest messages: the newest of them.
const HELD: usize = 32 * 1024 * 1024;

enum Step {
    Show(Entry),
    Results(Vec<native_tasks::Outcome>),
    Call(String, native_tasks::Call),
    Plan(Plan),
    /// A report recorded a second time: left out only if it is found where it says ([`Steps::settle`]).
    Mirror {
        from: Who,
        notified: Notified,
    },
}

impl Step {
    /// What a summary is written from.
    fn work(&self) -> bool {
        matches!(self, Step::Show(Entry::Assistant(_) | Entry::Tool { .. } | Entry::Failed { .. } | Entry::Notice(_)))
    }
}

/// What a record says, in order, until it is known what still counts.
#[derive(Default)]
struct Steps {
    all: Vec<(u64, Step)>,
    newest: bool,
    /// The calls and results that hold text, oldest first, with its size.
    held: VecDeque<(usize, usize)>,
    held_bytes: usize,
    /// Where each report was delivered: by task, sender or neither.
    reports: Vec<(Option<String>, usize)>,
    /// Calls to the task tools: their results (task subjects included) stay local, failed or not.
    plan_calls: HashSet<String>,
}

impl Steps {
    fn show(&mut self, at: u64, entry: Entry) {
        self.all.push((at, Step::Show(entry)));
    }

    fn hold(&mut self, at: u64, entry: Entry, bytes: usize) {
        self.held.push_back((self.all.len(), bytes));
        self.held_bytes += bytes;
        self.show(at, entry);
        while self.held_bytes > HELD && self.held.len() > 1 {
            let (old, bytes) = self.held.pop_front().expect("more than one");
            self.held_bytes -= bytes;
            match &mut self.all[old].1 {
                Step::Show(Entry::Tool { input, .. }) => *input = None,
                Step::Show(Entry::Result { text: Some(text), .. }) if text.len() > 400 => {
                    // A result might still be needed. Mask before cutting away a credential name.
                    let safe = crate::compact::withheld::text(text);
                    *text = crate::compact::excerpt(&safe, 400).into_owned();
                }
                _ => {}
            }
        }
    }

    fn came(&mut self, at: u64, from: Who, task: Option<String>, text: String) {
        if (self.newest || from == Who::User) && !text.trim().is_empty() {
            if matches!(from, Who::Agent | Who::Report) {
                self.reports.push((task, self.all.len()));
            }
            self.show(at, Entry::Came(from, text));
        }
    }

    /// `copy`: Claude Code marked the record as a copy of a report it delivered.
    fn notified(&mut self, at: u64, from: Who, notified: Notified, copy: bool) {
        match notified {
            Notified::Report { task, text } if !copy => self.came(at, from, task, text),
            notified => self.all.push((at, Step::Mirror { from, notified })),
        }
    }

    /// Drops each second record of a report that is there itself, and keeps the ones whose report
    /// is nowhere to be found: what one of those says would otherwise be lost.
    fn settle(&mut self, gone: impl Fn(u64) -> bool, cancelled: &impl Fn() -> bool) {
        if !self.all.iter().any(|(_, step)| matches!(step, Step::Mirror { .. })) {
            return;
        }
        let squash = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut reports = HashSet::new();
        let mut senders = HashSet::new();
        for (task, i) in std::mem::take(&mut self.reports) {
            if cancelled() {
                return;
            }
            let (at, Step::Show(Entry::Came(who, text))) = &self.all[i] else { continue };
            if gone(*at) {
                continue;
            }
            let report = if *who == Who::Agent
                && let Some(body) = incoming::handback_body(text)
            {
                if let Some(id) = task.as_ref() {
                    senders.insert(id.clone());
                }
                body
            } else {
                incoming::reported(text)
            };
            reports.insert((task, squash(report)));
        }
        for (_, step) in &mut self.all {
            if cancelled() {
                return;
            }
            if !matches!(step, Step::Mirror { .. }) {
                continue;
            }
            let Step::Mirror { from, notified } = std::mem::replace(step, Step::Results(Vec::new())) else {
                unreachable!()
            };
            let (found, text) = match notified {
                Notified::Pointer { task, sender, text } => {
                    (senders.contains(&sender) || task.is_some_and(|t| senders.contains(&t)), text)
                }
                Notified::Report { task, text } => {
                    let said = squash(incoming::reported(&text));
                    ((task.is_some() || said.len() >= 32) && reports.contains(&(task, said)), text)
                }
            };
            if !found {
                *step = Step::Show(Entry::Came(from, text));
            }
        }
    }
}
/// The native agent's wrapping of a message sent while it worked (`claude_switch_agent::steer`):
/// the user's own words are inside it.
const STEER_OPEN: &str = "<system-reminder>\nThe user sent this while you were working. Read it before you go on:\n\n";
const STEER_CLOSE: &str = "\n</system-reminder>";

fn unwrap_steer(text: &str) -> &str {
    text.strip_prefix(STEER_OPEN).and_then(|t| t.strip_suffix(STEER_CLOSE)).unwrap_or(text)
}

/// The native agent's wrapping of a notice sent while a turn ran (`claude_switch_agent::news`).
fn unwrap_notice(text: &str) -> &str {
    text.strip_prefix("<system-reminder>\n").and_then(|t| t.strip_suffix("\n</system-reminder>")).unwrap_or(text)
}

/// The notices of background work on the way through a file: each is held until it is known
/// whether a model answer followed it. One nobody answered is work the summary must carry.
#[derive(Default)]
struct Notices(Option<String>);

impl Notices {
    fn notice(&mut self, text: &str, at: u64, steps: &mut Steps) {
        self.flush(at, steps);
        self.0 = Some(text.to_owned());
    }

    /// A model answer: the notice before it was read.
    fn answered(&mut self) {
        self.0 = None;
    }

    fn flush(&mut self, at: u64, steps: &mut Steps) {
        if let Some(text) = self.0.take() {
            steps.show(at, Entry::Notice(text));
        }
    }
    /// Of records kept back so far ([`retain_record`]), the notice no model answer followed:
    /// the last one that is a notice or an answer decides.
    fn unread_in(records: &[(LineKind, Value)]) -> Option<String> {
        for (_, r) in records.iter().rev() {
            if r["message"]["role"] == "assistant" && !flag(r, "isApiErrorMessage") {
                return None;
            }
            if let Some(text) = notice_of(r) {
                return Some(text);
            }
        }
        None
    }
}

/// A record of the native agent that is its notice of background work: the text, unwrapped.
fn notice_of(record: &Value) -> Option<String> {
    if record["version"] != "claude-switch-native" || record["origin"]["kind"] != "task-notification" {
        return None;
    }
    let content = &record["message"]["content"];
    let text = content
        .as_str()
        .into_iter()
        .chain(blocks(content).filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten()))
        .collect::<Vec<_>>()
        .join("\n");
    Some(unwrap_notice(&text).to_owned())
}

/// Calls carrying provider metadata have no lossless Claude Code block.
/// They live inline in the native message, even in a regular append.
fn native_tool(block: &Value) -> Option<Value> {
    use serde_json::json;
    match block["type"].as_str()? {
        "toolRequest" => {
            let call = &block["toolCall"]["value"];
            Some(json!({"type":"tool_use","id":block["id"],"name":call["name"],"input":call["arguments"]}))
        }
        "toolResponse" => {
            let result = &block["toolResult"]["value"];
            let text: Vec<_> =
                blocks(&result["content"]).filter(|b| b["type"] == "text" && b["annotations"].is_null()).collect();
            Some(json!({"type":"tool_result","tool_use_id":block["id"],"is_error":result["isError"],"content":text}))
        }
        _ => None,
    }
}

/// Turn a legacy replacement back into the same blocks as ordinary
/// records, including the calls that rebuild local plans and shell history.
/// The native agent's notice of background work keeps its marks, as the record it was has them.
fn replaced(m: &Value) -> Option<(LineKind, Value)> {
    use serde_json::json;
    let meta = &m["metadata"];
    let notice = meta["operations"]["background"]["ids"].is_array();
    if notice && meta["agentVisible"] != true {
        return None;
    }
    if (meta["userVisible"] != true && !notice) || meta["compactionSummary"] == true {
        return None;
    }
    let kind = match m["role"].as_str()? {
        "user" => LineKind::User,
        "assistant" => LineKind::Assistant,
        _ => return None,
    };
    let mut content = Vec::new();
    for b in blocks(&m["content"]) {
        match b["type"].as_str() {
            Some("text") if b["annotations"].is_null() => content.push(b.clone()),
            Some("image") => content.push(json!({"type":"image"})),
            _ => content.extend(native_tool(b)),
        }
    }
    let mut record = json!({"type":m["role"],"native":{"id":m["id"]},"timestamp":m["created"].as_i64().map(|n|n.to_string()),
        "message":{"role":m["role"],"content":content}});
    if notice {
        record["version"] = json!("claude-switch-native");
        record["origin"] = json!({"kind": "task-notification"});
    }
    Some((kind, record))
}

/// Keep the small handover inputs until we know which native turns survive.
/// Large tool output and pictures stay on disk.
fn retain_record(records: &mut Vec<(LineKind, Value)>, kind: LineKind, mut record: Value) {
    // Follow the native order, resolving references into the shared
    // content array only once. Never turn private text into evidence.
    if let Some(native) = record["native"].get("content").and_then(Value::as_array)
        && native.iter().any(|b| matches!(b["type"].as_str(), Some("toolRequest" | "toolResponse")))
    {
        let mut shared = record["message"]["content"].take();
        let content = blocks(&record["native"]["content"])
            .filter_map(|b| {
                if let Some(index) = b["cc"].as_u64() {
                    return shared.get_mut(index as usize).map(Value::take);
                }
                native_tool(b)
            })
            .collect();
        record["message"]["content"] = Value::Array(content);
    }
    let id = record["native"]["id"].take();
    record["native"] = serde_json::json!({"id":id});
    if let Some(parts) = record["message"]["content"].as_array_mut() {
        for block in parts {
            match block["type"].as_str() {
                Some("image") => *block = serde_json::json!({"type":"image"}),
                Some("tool_result") => {
                    let text = match &block["content"] {
                        Value::String(t) => crate::compact::excerpt(t, 4096).into_owned(),
                        other => blocks(other)
                            .filter_map(|p| p["text"].as_str())
                            .map(|t| crate::compact::excerpt(t, 4096))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    };
                    block["content"] = Value::String(text);
                }
                _ => {}
            }
        }
    }
    records.push((kind, record));
}

/// How much of a failed call's text the handover keeps: its first line, and its last lines.
const FAILED_TAIL_LINES: usize = 8;
const FAILED_CHARS: usize = 800;

fn failure_excerpt(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || ["The user doesn't want to", "The user declined"].iter().any(|p| text.starts_with(p)) {
        return None;
    }
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    let mut kept: Vec<&str> = Vec::new();
    if lines.len() > FAILED_TAIL_LINES + 1 {
        kept.push(lines[0]);
        kept.push("[...]");
        kept.extend(&lines[lines.len() - FAILED_TAIL_LINES..]);
    } else {
        kept.extend(&lines);
    }
    let joined = kept.join("\n");
    if joined.chars().count() <= FAILED_CHARS {
        return Some(joined);
    }
    // Keep the end, where the error usually is.
    let skip = joined.chars().count() - FAILED_CHARS;
    Some(format!("[...]{}", joined.chars().skip(skip).collect::<String>()))
}

/// Record the offsets of payloads only at the content paths native
/// messages use. Tool arguments and arbitrary metadata are never pictures.
fn picture_offsets(record: &Value) -> std::collections::HashSet<u64> {
    fn picture(block: &Value) -> Option<u64> {
        match block["type"].as_str()? {
            "image" => block["data"].as_u64().or_else(|| block["source"]["data"].as_u64()),
            "resource" if block["resource"]["mimeType"].as_str()?.get(..6)?.eq_ignore_ascii_case("image/") => {
                block["resource"]["blob"].as_u64()
            }
            _ => None,
        }
    }
    let mut offsets = std::collections::HashSet::new();
    for message in [&record["native"], &record["message"]].into_iter().chain(blocks(&record["conversation"])) {
        for block in blocks(&message["content"]) {
            let parts = match block["type"].as_str() {
                Some("toolResponse") => &block["toolResult"]["value"]["content"],
                Some("tool_result") => &block["content"],
                _ => {
                    offsets.extend(picture(block));
                    continue;
                }
            };
            offsets.extend(blocks(parts).filter_map(picture));
        }
    }
    offsets
}

/// Native JSONL uses compact keys. Temporarily index candidate strings by
/// file position so the type and MIME can follow the payload. Serde reads
/// the complete string, including escaped quotes, without allocating it.
fn without_pictures(source: &mut File, count: u64, line: &mut Vec<u8>) -> io::Result<bool> {
    use std::io::{BufRead, Seek, SeekFrom};
    let start = source.stream_position()?;
    let mut input = BufReader::new((&mut *source).take(count));
    let mut fields = Vec::new();
    let mut pos = 0;
    while line.len() <= MAX_LINE {
        let room = MAX_LINE + 1 - line.len();
        let n = (&mut input).take(room as u64).read_until(b'"', line)?;
        if n == 0 {
            break;
        }
        pos += n as u64;
        if line.ends_with(br#""data":""#) || line.ends_with(br#""blob":""#) {
            let from = pos - 1;
            let reader = (&b"\""[..]).chain(&mut input);
            let mut string = serde_json::Deserializer::from_reader(reader).into_iter::<serde::de::IgnoredAny>();
            if !matches!(string.next(), Some(Ok(_))) {
                return Ok(false);
            }
            pos = from + string.byte_offset() as u64;
            line.pop();
            let at = line.len();
            line.extend_from_slice(from.to_string().as_bytes());
            fields.push((at..line.len(), from..pos));
        }
    }
    if line.len() > MAX_LINE || fields.is_empty() {
        return Ok(false);
    }
    let Ok(record) = serde_json::from_slice::<Value>(line) else { return Ok(false) };
    if !record["native"].is_object() && record["type"] != "native-agent" {
        return Ok(false);
    }
    let pictures = picture_offsets(&record);
    if pictures.is_empty() {
        return Ok(false);
    }
    let mut output = Vec::new();
    let mut cursor = 0;
    for (field, bytes) in fields {
        output.extend_from_slice(&line[cursor..field.start]);
        cursor = field.end;
        if pictures.contains(&bytes.start) {
            output.extend_from_slice(b"\"\"");
        } else {
            let len = bytes.end - bytes.start;
            if len > MAX_LINE.saturating_sub(output.len()) as u64 {
                return Ok(false);
            }
            source.seek(SeekFrom::Start(start + bytes.start))?;
            (&mut *source).take(len).read_to_end(&mut output)?;
        }
    }
    output.extend_from_slice(&line[cursor..]);
    *line = output;
    Ok(line.len() <= MAX_LINE)
}

/// Wraps a `Take<File>` and hashes every byte read in the same pass so the unbound source digest
/// covers the exact bytes the handover summary was built from (Blocker 2).
struct HashingRead {
    inner: std::io::Take<File>,
    ctx: ring::digest::Context,
    bytes: u64,
    /// The offset whose digest is wanted too, and that digest.
    since: Option<u64>,
    then: Option<String>,
}

impl HashingRead {
    fn new(file: File, limit: u64, since: Option<u64>) -> Self {
        let mut read = Self {
            inner: file.take(limit),
            ctx: ring::digest::Context::new(&ring::digest::SHA256),
            bytes: 0,
            since,
            then: None,
        };
        read.hash(&[]);
        read
    }

    fn hash(&mut self, bytes: &[u8]) {
        let first = self.since.and_then(|at| usize::try_from(at - self.bytes).ok()).filter(|n| *n <= bytes.len());
        let (before, after) = bytes.split_at(first.unwrap_or(0));
        if first.is_some() {
            self.ctx.update(before);
            self.then = Some(hex_lower(self.ctx.clone().finish().as_ref()));
            self.since = None;
        }
        self.ctx.update(after);
        self.bytes += bytes.len() as u64;
    }

    fn finish(self) -> (u64, String, Option<String>) {
        (self.bytes, hex_lower(self.ctx.finish().as_ref()), self.then)
    }
}
impl Read for HashingRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hash(&buf[..n]);
        Ok(n)
    }
}

fn texts(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    let parts = blocks(content).filter_map(|b| match b["type"].as_str() {
        Some("text") => b["text"].as_str(),
        Some("image") => Some("[picture, in the transcript]"),
        _ => None,
    });
    parts.collect::<Vec<_>>().join("\n")
}

/// Messages waiting for the agent. A `dequeue` names none and takes the oldest.
fn queue(waiting: &mut VecDeque<String>, record: &Value) {
    let content = record["content"].as_str();
    match record["operation"].as_str() {
        Some("enqueue") => waiting.push_back(content.unwrap_or_default().to_owned()),
        Some("remove") => {
            let place = waiting.iter().position(|text| Some(text.as_str()) == content).unwrap_or(0);
            waiting.remove(place);
        }
        Some("popAll") => waiting.clear(),
        _ => drop(waiting.pop_front()),
    }
}

/// What one record says, added to the pending steps.
fn record(steps: &mut Steps, unread: &mut Notices, notices: bool, at: u64, kind: LineKind, value: &Value) {
    if flag(value, "isSidechain") || flag(value, "isApiErrorMessage") || !value["parent_tool_use_id"].is_null() {
        return;
    }
    if flag(value, "isCompactSummary") || kind == LineKind::System && value["subtype"] == "compact_boundary" {
        if steps.newest {
            steps.show(at, Entry::Compacted);
        }
        return;
    }
    let content = &value["message"]["content"];
    // The native agent's notice of background work, which no answer followed (or none is
    // looked for): the program's, not the user's words.
    if let Some(text) = notice_of(value) {
        if notices {
            unread.notice(&text, at, steps);
        }
        return;
    }
    let notified = steps.newest.then(|| incoming::notified(value)).flatten();
    let delivered = notified.is_some();
    for one in notified.into_iter().flatten() {
        steps.notified(at, Who::Report, one, flag(value, "queueTranscriptOnly"));
    }
    let role = |role: &str| value["message"]["role"].as_str().is_none_or(|r| r == role);
    match kind {
        LineKind::User if role("user") => {
            let mut outcomes = native_tasks::outcomes(content, &value["toolUseResult"]);
            outcomes.retain(|outcome| steps.plan_calls.contains(&outcome.tool));
            if !outcomes.is_empty() {
                steps.all.push((at, Step::Results(outcomes)));
            }
            for block in blocks(content).filter(|b| b["type"] == "tool_result") {
                let Some(id) = string(&block["tool_use_id"]) else { continue };
                let failed = flag(block, "is_error");
                if failed && !steps.plan_calls.contains(&id) {
                    let text = match &block["content"] {
                        Value::String(text) => text.clone(),
                        other => blocks(other)
                            .filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    };
                    if let Some(text) = failure_excerpt(&crate::compact::withheld::text(&text)) {
                        steps.show(at, Entry::Failed { id: id.clone(), text });
                    }
                }
                if steps.newest {
                    let text = texts(&block["content"]);
                    let bytes = text.len();
                    steps.hold(at, Entry::Result { id, failed, bytes, text: Some(text) }, bytes);
                }
            }
            if delivered {
                return;
            }
            let parts = content.as_str().map(unwrap_steer).into_iter().chain(blocks(content).filter_map(|block| {
                match block["type"].as_str()? {
                    "text" => block["text"].as_str().map(unwrap_steer),
                    "image" => Some("[picture]"),
                    _ => None,
                }
            }));
            let text = if crate::prompt_clean::main_user(value) {
                crate::prompt_clean::user_blocks(parts).collect::<Vec<_>>().join("\n")
            } else {
                String::new()
            };
            // What Switch itself sent (a goal's reminder, the ask for a note) is not the user's prompt:
            // its work stays with the turn before.
            if crate::goal::is_nudge(&text) || crate::rollover::is_ask(&text) {
            } else if !text.is_empty() {
                steps.show(at, Entry::Prompt(string(&value["timestamp"]), text));
            } else if steps.newest {
                let origin = &value["origin"];
                let whole = texts(content);
                let mut said = crate::compact::without_reminders(&whole);
                let from = match origin["kind"].as_str() {
                    Some("task-notification") => Who::Report,
                    Some("peer") => Who::Agent,
                    _ => Who::Program,
                };
                if said.trim().is_empty() && from != Who::Program {
                    // A delivery that is all reminder is still a delivery.
                    said = string(&origin["body"]).unwrap_or(whole);
                }
                let task = string(&origin["senderTaskId"]).or_else(|| string(&origin["name"]));
                if flag(value, "queueTranscriptOnly") {
                    steps.notified(at, from, Notified::Report { task, text: said }, true);
                } else {
                    steps.came(at, from, task, said);
                }
            }
        }
        LineKind::Assistant if role("assistant") => {
            // A model answer: whatever notice came before it was read.
            unread.answered();
            if let Some(text) = content.as_str() {
                steps.show(at, Entry::Assistant(text.into()));
            }
            let mut cleaned = crate::prompt_clean::strip_blocks(
                blocks(content).filter_map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten()),
            )
            .into_iter();
            for block in blocks(content) {
                if block["type"] == "text" {
                    if block["text"].is_string()
                        && let Some(text) = cleaned.next().filter(|s| !s.is_empty())
                    {
                        steps.show(at, Entry::Assistant(text));
                    }
                } else if let Some((id, name, input)) = tool_use(block) {
                    if let Some(call) = native_tasks::Call::parse(name, input) {
                        steps.all.push((at, Step::Call(id.to_owned(), call)));
                    }
                    if matches!(name, "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" | "TodoWrite") {
                        steps.plan_calls.insert(id.to_owned());
                    }
                    if let Some(plan) = Plan::parse(name, input) {
                        steps.all.push((at, Step::Plan(plan)));
                    }
                    let path = matches!(name, "Write" | "Edit" | "MultiEdit")
                        .then(|| string(&input["file_path"]).or_else(|| string(&input["path"])))
                        .flatten();
                    let command = matches!(name, "Bash" | "PowerShell").then(|| string(&input["command"])).flatten();
                    let kind = match name {
                        "Write" => "Write",
                        "Edit" | "MultiEdit" => "Edit",
                        "Read" => "Read",
                        "Bash" | "PowerShell" => "Shell",
                        "Grep" | "Glob" => "Search",
                        "WebFetch" | "WebSearch" | "WebResearch" => "Web",
                        name if delegates(name) => "Delegate",
                        _ => "Other",
                    };
                    let (id, name) = (id.to_owned(), name.to_owned());
                    if steps.newest {
                        let size = input.to_string().len();
                        let input = Some(input.clone());
                        steps.hold(at, Entry::Tool { id, kind, path, command, name, input }, size);
                    } else {
                        steps.show(at, Entry::Tool { id, kind, path, command, name, input: None });
                    }
                }
            }
        }
        LineKind::Attachment if !delivered && value["attachment"]["type"] == "queued_command" => {
            let sent = &value["attachment"];
            if let Some(prompt) = crate::prompt_clean::queued_human(value) {
                let text = texts(prompt);
                let text = crate::prompt_clean::user_blocks([text.as_str()]).collect::<String>();
                if !crate::goal::is_nudge(&text) && !crate::rollover::is_ask(&text) {
                    steps.came(at, Who::User, None, text);
                }
            } else {
                let peer = sent["origin"]["kind"] == "peer";
                let task = string(&sent["origin"]["senderTaskId"]).or_else(|| string(&sent["origin"]["name"]));
                steps.came(at, if peer { Who::Agent } else { Who::Report }, task, texts(&sent["prompt"]));
            }
        }
        LineKind::System if steps.newest && !delivered && value["subtype"] == "task_notification" => {
            let said: Vec<_> = ["summary", "content", "result"].iter().filter_map(|key| value[*key].as_str()).collect();
            let task = string(&value["task_id"]);
            let status = value["status"].as_str().unwrap_or("unknown");
            let text = format!("Task {}: {status}\n{}", task.as_deref().unwrap_or("unknown"), said.join("\n"));
            steps.came(at, Who::Report, task, text);
        }
        _ => {}
    }
}

/// Reads `path` as it is now and hands `visit` what still counts of it, in order, each with its
/// record's offset. The records of the native agent, whose offsets say nothing (it rewrites its
/// conversation), come with the file's length.
pub(crate) fn read(
    path: &Path,
    cancelled: impl Fn() -> bool,
    want: Reading,
    mut visit: impl FnMut(u64, Entry),
) -> io::Result<Snapshot> {
    if path.parent().and_then(Path::file_name).is_some_and(|n| n == "subagents") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Expected a main transcript"));
    }
    let symlink_meta = std::fs::symlink_metadata(path).ok();
    let plain_file = symlink_meta.as_ref().is_some_and(|m| m.is_file() && !m.file_type().is_symlink());
    let canonical = plain_file.then(|| std::fs::canonicalize(path).ok()).flatten();
    // Bound the snapshot to the initial file length; a simultaneous append is for the next handover.
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    // Read as a stream and only what a handover can show is kept, so the size bounds time, not memory.
    // Long sessions with large tool output reach a few hundred MiB.
    if size > 2 * 1024 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Handover transcript exceeds 2 GiB"));
    }
    let stop = || io::Error::new(io::ErrorKind::Interrupted, "Handover cancelled");
    let mut reader = BufReader::new(HashingRead::new(file, size, want.newest));
    let mut line = Vec::new();
    // The native agent's records: which of its turns survive is known only at the end.
    let mut records = Vec::new();
    let mut steps = Steps { newest: want.newest.is_some(), ..Steps::default() };
    let mut unread = Notices::default();
    let mut active = active::Active::default();
    let mut waiting = VecDeque::new();
    // What was already undone at `want.newest`.
    let mut before = None;
    let mut damaged = Vec::new();
    // A damaged record that nothing followed yet: the last one may be what matters most.
    let mut last_damaged = None;
    let mut offset = 0;
    loop {
        if cancelled() {
            return Err(stop());
        }
        line.clear();
        let mut oversized = false;
        let start = offset;
        let (count, _) = bounded_line(&mut reader, &mut line, &mut oversized, MAX_LINE)?;
        offset += count;
        if count == 0 {
            break;
        }
        if oversized || !line.trim_ascii().is_empty() {
            damaged.extend(last_damaged.take().map(|(at, _)| at));
        }
        if before.is_none() && want.newest.is_some_and(|since| start >= since) {
            active.finish();
            before = Some(active.hidden().clone());
        }
        // Old native undo wrote the retained conversation as one line.
        // Keep the ordinary transcript cap for every other record.
        if oversized {
            use std::io::{Seek, SeekFrom};
            // Revisit this same file, even if its path now names another one.
            // Restore the position behind the buffered bytes before resuming the digest.
            let source = reader.get_mut().inner.get_mut();
            let resume = source.stream_position()?;
            source.seek(SeekFrom::Start(start))?;
            if without_pictures(source, count, &mut line)? {
                oversized = false;
            } else {
                line.clear();
                source.seek(SeekFrom::Start(start))?;
                let mut source = (&mut *source).take(count);
                (&mut source).take(4096).read_to_end(&mut line)?;
                // Sorted keys can put the conversation before the type.
                if count > (MAX_LINE as u64) * 2
                    || !line.windows(14).any(|w| w == b"\"native-agent\"" || w == b"\"conversation\"")
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "A transcript record exceeds 48 MiB"));
                }
                source.read_to_end(&mut line)?;
            }
            source.seek(SeekFrom::Start(resume))?;
        }
        if (oversized || line.windows(14).any(|w| w == b"\"native-agent\""))
            && let Ok(value) = serde_json::from_slice::<Value>(&line)
            && value["type"] == "native-agent"
            && (!oversized || value["op"] == "replace")
        {
            if !native_record_at(&value, start) {
                continue;
            }
            match value["op"].as_str() {
                Some("replace") => {
                    // A notice of background work that no answer followed before the
                    // replacement is work a handover carries; a compaction leaves it to the
                    // session. A replacement that reissues the notice supersedes the old one.
                    let reissued = value["conversation"].as_array().into_iter().flatten().any(|m| {
                        m["metadata"]["agentVisible"] == true
                            && m["metadata"]["operations"]["background"]["ids"].is_array()
                    });
                    steps.show(size, Entry::Reset);
                    if want.notices {
                        if reissued {
                            unread.answered();
                        } else if let Some(text) = Notices::unread_in(&records) {
                            unread.notice(&text, size, &mut steps);
                        }
                        unread.flush(size, &mut steps);
                    }
                    records.clear();
                    steps.plan_calls.clear();
                    for message in value["conversation"].as_array().into_iter().flatten() {
                        if let Some((kind, record)) = replaced(message) {
                            retain_record(&mut records, kind, record);
                        }
                    }
                }
                Some("cut") => {
                    if let Some(id) = value["before"].as_str()
                        && let Some(i) = records.iter().position(|(_, r)| r["native"]["id"] == id)
                    {
                        records.truncate(i);
                    }
                }
                Some("visibility") => {
                    if let Some(id) = value["message_id"].as_str()
                        && value["user_visible"] == false
                    {
                        records.retain(|(_, r)| r["native"]["id"].as_str() != Some(id));
                    }
                }
                _ => {}
            }
            continue;
        }
        if oversized {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "A transcript record exceeds 48 MiB"));
        }
        // As the view reads it (`View::line`): most attachments only give the branch their links.
        let kind = line_kind(&line);
        if kind.is_none() || kind == Some(LineKind::Attachment) && !notices::shown_attachment(&line) {
            active.line(start, &line);
            if want.newest.is_some()
                && line.windows(17).any(|w| w == b"\"queue-operation\"")
                && let Ok(value) = serde_json::from_slice::<Value>(&line)
                && value["type"] == "queue-operation"
            {
                queue(&mut waiting, &value);
            }
            continue;
        }
        let Some((kind, value)) = message_line_with_meta(&line) else {
            if want.newest.is_some() {
                let kind =
                    if line.ends_with(b"\n") { io::ErrorKind::InvalidData } else { io::ErrorKind::UnexpectedEof };
                last_damaged = Some((start, kind));
            }
            continue;
        };
        if value["native"].is_object() || !records.is_empty() {
            if !flag(&value, "isMeta") {
                retain_record(&mut records, kind, value);
            }
            continue;
        }
        if !flag(&value, "isSidechain") {
            let task = incoming::task_payload(kind, &value);
            let (delivery, notice) = incoming::delivery(kind, &value, task);
            active.value(start, &value, delivery, notice.is_some());
        }
        record(&mut steps, &mut unread, want.notices, start, kind, &value);
    }
    if let Some((at, kind)) = last_damaged {
        return Err(io::Error::new(kind, format!("Unreadable transcript record at byte {at}")));
    }
    drop(line);
    for (kind, value) in records {
        if cancelled() {
            return Err(stop());
        }
        record(&mut steps, &mut unread, want.notices, size, kind, &value);
    }
    unread.flush(size, &mut steps);
    for text in waiting {
        let mut notified = incoming::notified_in(&text);
        if notified.iter().all(|one| matches!(one, Notified::Report { .. })) {
            // Nothing in it is only a pointer: as it was queued.
            notified = vec![Notified::Report { task: None, text }];
        }
        for one in notified {
            steps.notified(size, Who::Queued, one, false);
        }
    }
    active.finish();
    let hides = |at: u64| active.hides(at);
    steps.settle(hides, &cancelled);
    if cancelled() {
        return Err(stop());
    }
    let (hashed, digest, then) = reader.into_inner().finish();
    let undone = before.is_some_and(|before| {
        let since = want.newest.unwrap_or(0);
        let gone = |at: u64| at < since && hides(at) && !before.contains(&at);
        steps.all.iter().any(|(at, step)| step.work() && gone(*at))
    });
    let mut tasks = Vec::new();
    let mut native = native_tasks::Tasks::default();
    let mut native_is_latest = false;
    let mut compacted = None;
    for (at, step) in steps.all {
        if cancelled() {
            return Err(stop());
        }
        if hides(at) {
            continue;
        }
        match step {
            Step::Show(entry) => {
                match entry {
                    Entry::Compacted => compacted = Some(at),
                    Entry::Reset => {
                        tasks.clear();
                        native = native_tasks::Tasks::default();
                        native_is_latest = false;
                    }
                    _ => {}
                }
                visit(at, entry);
            }
            Step::Call(id, call) => native.pend(&id, call),
            Step::Results(outcomes) => {
                for outcome in outcomes {
                    native_is_latest |= native.outcome(outcome, false);
                }
            }
            Step::Plan(plan) => {
                native_is_latest = false;
                match plan {
                    Plan::Snapshot(snapshot) => tasks = snapshot,
                    other => other.apply(&mut tasks),
                }
            }
            Step::Mirror { .. } => {}
        }
    }
    let source = canonical.filter(|_| hashed == size).map(|file| crate::handed_over::SourceDigest {
        file,
        covered_bytes: size,
        digest: digest.clone(),
    });
    if hashed != size {
        return Err(io::Error::other("the transcript got shorter while it was read"));
    }
    Ok(Snapshot {
        tasks: if native_is_latest { native.finish() } else { tasks },
        size,
        digest,
        source,
        since: Since { digest: then, undone },
        hidden: active.hidden().clone(),
        compacted,
        damaged,
    })
}
/// A tool call that hands work to an agent or worker: Claude Code's Agent (formerly Task),
/// messages to agents, workflows, and MCP tools named for workers or agents.
fn delegates(name: &str) -> bool {
    if matches!(name, "Agent" | "Task" | "SendMessage" | "Workflow") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.starts_with("mcp__") && ["worker", "agent", "delegate"].iter().any(|w| lower.contains(w))
}

#[cfg(test)]
#[test]
fn picture_filter_preserves_data_and_blob_in_tool_arguments() {
    use serde_json::json;
    let t = crate::util::testing::TempDir::new("picture-filter");
    let file = t.0.join("record");
    let args = json!({"data":"quoted \"text\"","blob":"a\\b","nested":{"type":"image","data":"text"}});
    let record = json!({"native":{"content":[
        {"type":"toolRequest","toolCall":{"value":{"arguments":args}}},
        {"type":"image","data":"AAAA"},
        {"type":"toolResponse","toolResult":{"value":{"content":[
            {"type":"resource","resource":{"blob":"BBBB","mimeType":"image/png"}},
            {"type":"resource","resource":{"blob":"CCCC","mimeType":"audio/mp3"}}
        ]}}}
    ]}});
    std::fs::write(&file, record.to_string()).unwrap();
    let mut source = File::open(file).unwrap();
    let len = source.metadata().unwrap().len();
    let mut line = Vec::new();
    assert!(without_pictures(&mut source, len, &mut line).unwrap());
    let mut expected = record;
    expected["native"]["content"][1]["data"] = json!("");
    expected["native"]["content"][2]["toolResult"]["value"]["content"][0]["resource"]["blob"] = json!("");
    assert!(serde_json::from_slice::<Value>(&line).unwrap() == expected);
}
