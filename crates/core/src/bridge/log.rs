//! A job's output: its `<id>.jsonl` event stream read from the tail, then incrementally as it
//! grows, as the transcript reader does. The initial window covers the last [`START`] bytes
//! and backs up to whole records. Each read decodes at most [`STEP`] bytes, a line longer than
//! [`MAX_LINE`] is skipped (Antigravity can recover a tool completion from its header), and
//! at most [`KEEP`] entries are kept.
//!
//! A worker run by OpenCode writes `opencode run --format json` events:
//! `{type: "text"|"reasoning"|"tool_use"|"step_start"|"step_finish"|"error", part: {...}}`, a tool
//! call's `part` carrying `tool` and `state: {status, title, input}`. A Claude Code worker writes
//! `claude -p --output-format stream-json` messages: `system` (`init`, `api_retry`), `assistant`
//! and `user` with `message.content` blocks, and the closing `result`. Codex writes app-server
//! JSON-RPC frames or `codex exec --json` events. Both count as the same worker format.
//! Antigravity writes `agy --output-format stream-json` events with `init`, `step_update` and
//! `result` payloads.

mod agy;
mod codex;
mod display;

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::util::{squeeze, str_field};

/// The ordinary first window, before aligning to whole records.
pub const START: u64 = 256 * 1024;
/// The most stream data decoded in one read.
pub const STEP: usize = 1024 * 1024;
/// A longer line is skipped.
pub const MAX_LINE: usize = 4 * 1024 * 1024;
/// The most entries kept; older ones go.
pub const KEEP: usize = 2_000;
/// The longest text an entry keeps.
const TEXT: usize = 8 * 1024;
/// Lines of another format a stream may carry before it counts as mixed, as long as they are
/// fewer than its own.
const STRAYS: u64 = 8;
/// Lines of another format, in a row after the stream's own first lines, that make the stream
/// that format (read again from its start), when they are also more than twice its own: a stray
/// first record gives way to the stream, and two strays early on do not take it over.
const SWITCH: u64 = 3;

/// Find a record boundary at or before the ordinary window, including at least eight
/// newline-terminated records if they fit. The bool means the first record is too long
/// to align and its remaining bytes must be skipped.
fn initial_offset(file: &mut File, len: u64) -> io::Result<(u64, bool)> {
    const RECORDS: usize = 8;
    let nominal = len - START;
    // Include the delimiter preceding a line of exactly MAX_LINE bytes.
    let floor = nominal.saturating_sub(MAX_LINE as u64 + 1);
    let mut chunk = vec![0; 64 * 1024];
    let mut end = len;
    let mut complete = 0;
    let mut aligned = None;
    while end > floor {
        let start = end.saturating_sub(chunk.len() as u64).max(floor);
        let bytes = &mut chunk[..(end - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(bytes)?;
        for (i, &byte) in bytes.iter().enumerate().rev() {
            if byte == b'\n' {
                let boundary = start + i as u64 + 1;
                if boundary <= nominal {
                    if aligned.is_none() && complete >= RECORDS && nominal - boundary >= START {
                        // The record across the window start is longer than the window itself and
                        // eight records follow it: begin after it rather than read it whole.
                        if let Some(after) = records_after_window(file, nominal, len, RECORDS)? {
                            return Ok((after, false));
                        }
                    }
                    aligned = Some(boundary);
                    if complete >= RECORDS {
                        return Ok((boundary, false));
                    }
                }
                complete += 1;
            }
        }
        // A dense tail already has enough records. Seek straight to the alignment scan.
        end = if complete >= RECORDS { start.min(nominal) } else { start };
    }
    if floor == 0 { Ok((0, false)) } else { Ok(aligned.map_or((nominal, true), |offset| (offset, false))) }
}

/// The first record boundary after `nominal`, when at least `records` complete records follow it.
fn records_after_window(file: &mut File, nominal: u64, len: u64, records: usize) -> io::Result<Option<u64>> {
    let mut chunk = vec![0; 64 * 1024];
    let mut at = nominal;
    let mut first = None;
    let mut seen = 0;
    while at < len {
        let n = chunk.len().min((len - at) as usize);
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut chunk[..n])?;
        for (i, &byte) in chunk[..n].iter().enumerate() {
            if byte == b'\n' {
                if first.is_none() {
                    first = Some(at + i as u64 + 1);
                } else {
                    seen += 1;
                    if seen >= records {
                        return Ok(first);
                    }
                }
            }
        }
        at += n as u64;
    }
    Ok(None)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Empty,
    Unknown,
    OpenCode,
    ClaudeCode,
    Codex,
    Antigravity,
    Mixed,
}

impl Format {
    fn event(v: &Value) -> Self {
        match str_field(v, "event") {
            Some("init") if v["conversation_id"].is_string() && v["init"]["tools"].is_array() => {
                return Self::Antigravity;
            }
            Some("step_update")
                if v["step_update"]["step_index"].is_u64() && v["step_update"]["step_type"].is_string() =>
            {
                return Self::Antigravity;
            }
            Some("result") if v["result"]["conversation_id"].is_string() && v["result"]["status"].is_string() => {
                return Self::Antigravity;
            }
            _ => {}
        }
        if v.get("method").is_some() {
            return Self::Codex;
        }
        match str_field(v, "type").unwrap_or("") {
            "thread.started" | "turn.started" | "turn.completed" | "turn.failed" => Self::Codex,
            "item.started" | "item.updated" | "item.completed" if v["item"].is_object() => Self::Codex,
            // OpenCode's carries an `error` object (a top-level `message` beside it does not make
            // it Codex's, which has only the message).
            "error" if !v["error"].is_null() => Self::OpenCode,
            "error" if v["message"].is_string() => Self::Codex,
            "text" | "reasoning" | "tool_use" | "step_start" | "step_finish" if v["part"].is_object() => Self::OpenCode,
            "assistant" | "user" if v["message"].is_object() => Self::ClaudeCode,
            // Claude Code's `system` records name their subtype, and its `result` a subtype or
            // whether it failed; a bare one (a wrapper's own line, say) says nothing about the
            // stream's format.
            "system" if v["subtype"].is_string() => Self::ClaudeCode,
            "result" if v["subtype"].is_string() || v["is_error"].is_boolean() => Self::ClaudeCode,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The worker's answer text.
    Text,
    /// Its reasoning, when the stream carries it.
    Thought,
    /// A tool call: `title` is the tool, `text` what it was called on.
    Tool,
    /// A failed tool call or an error event.
    Error,
    /// The end of the run.
    Result,
    /// A note: the run started, a retry.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub title: String,
    pub text: String,
}

impl Entry {
    fn new(kind: Kind, title: impl Into<String>, text: &str) -> Self {
        let text = if text.len() > TEXT {
            let mut end = TEXT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}…", &text[..end])
        } else {
            text.to_owned()
        };
        Self { kind, title: title.into(), text: text.trim().to_owned() }
    }
}

/// In-progress rows displayed below the job's history.
#[derive(Clone, Default)]
pub struct Pending {
    codex: codex::Pending,
    agy: agy::Pending,
}

impl Pending {
    pub fn rows(&self, live: bool) -> Vec<Entry> {
        let mut rows = self.codex.rows(live);
        rows.extend(self.agy.rows(live));
        rows
    }
}

/// The tail of one job's event stream.
pub struct Tail {
    path: PathBuf,
    format: Format,
    /// Where the next read starts.
    offset: u64,
    /// The start of a line not yet ended, or just its header when skipping an oversized line.
    carry: Vec<u8>,
    /// Inside a line too long to keep: skip to its end.
    skipping: bool,
    /// The file's creation time, to tell a replaced file from a grown one.
    created: Option<std::time::SystemTime>,
    pub entries: VecDeque<Entry>,
    pub pending: Pending,
    /// Entries before these were not read (the first read started inside the file) or were let go.
    pub cut: bool,
    /// Bumped whenever history or pending items change.
    pub revision: u64,
    /// Entries pushed since the last reset: `entries` are the last of them, so a reader that
    /// measured some can tell which are new.
    pub pushed: u64,
    /// Bumped when the stream is read again from its start (it shrank or was replaced).
    pub resets: u64,
    /// Lines read in the stream's own format, and lines that read as another one (skipped).
    kept: u64,
    strays: u64,
    /// The last other format seen, and how many of the strays were it.
    other: Option<(Format, u64)>,
    /// A line of the stream's own format came after the first of `other`: its own lines do not
    /// all lead, so `other` is strays in it, not the stream's format.
    interleaved: bool,
    /// The format was chosen over an earlier one by its count: it is kept from then on.
    chosen: bool,
    /// The stream turned out to be this format: read again from the start in it.
    switch: Option<Format>,
}

impl Tail {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            format: Format::Empty,
            offset: 0,
            carry: Vec::new(),
            skipping: false,
            created: None,
            entries: VecDeque::new(),
            pending: Pending::default(),
            cut: false,
            revision: 0,
            pushed: 0,
            resets: 0,
            kept: 0,
            strays: 0,
            other: None,
            interleaved: false,
            chosen: false,
            switch: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The message to show after a successful read with no entries.
    pub fn empty_message(&self) -> &'static str {
        match self.format {
            Format::Unknown | Format::Mixed => "No readable output.",
            _ => "No output yet.",
        }
    }

    /// Reads what was appended since the last read (at most [`STEP`] bytes). True when entries
    /// changed. A file that shrank or was replaced is read again from its tail.
    pub fn read(&mut self) -> io::Result<bool> {
        self.read_log(false)
    }

    /// Reads an ended job, where a complete record at EOF can lack its final newline.
    pub fn read_finished(&mut self) -> io::Result<bool> {
        self.read_log(true)
    }

    fn read_log(&mut self, finished: bool) -> io::Result<bool> {
        let file = crate::util::open_regular_file(&self.path)?;
        let meta = file.metadata()?;
        let created = meta.created().ok();
        let len = meta.len();
        let mut changed = false;
        if len < self.offset || (self.created.is_some() && created != self.created) {
            self.reset();
            changed = true;
        }
        self.created = created;
        Ok(self.read_available(file, len, finished)? || changed)
    }

    fn read_available(&mut self, mut file: File, len: u64, finished: bool) -> io::Result<bool> {
        if self.offset == 0 && len > START {
            let (offset, skipping) = match initial_offset(&mut file, len) {
                Ok(start) => start,
                // Truncated after metadata(). Leave the tail untouched and retry on the next poll.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(e) => return Err(e),
            };
            // Check complete opening records even when the tail begins halfway through another
            // format. Only the tail produces entries; never scan the intervening bytes.
            let mut head = Vec::new();
            file.rewind()?;
            (&mut file).take(8192).read_to_end(&mut head)?;
            for line in head.split_inclusive(|&b| b == b'\n') {
                if line.ends_with(b"\n") {
                    self.line(line, false);
                }
            }
            self.offset = offset;
            self.skipping = skipping;
            self.cut = self.offset > 0;
        }
        let before = self.revision;
        if len != self.offset {
            file.seek(SeekFrom::Start(self.offset))?;
            let want = (len - self.offset).min(STEP as u64);
            let mut bytes = Vec::with_capacity(want as usize);
            file.take(want).read_to_end(&mut bytes)?;
            self.offset += bytes.len() as u64;
            self.feed(&bytes);
        }
        if finished
            && self.offset == len
            && !self.skipping
            && self.switch.is_none()
            && self.format != Format::Mixed
            && let Ok(event) = serde_json::from_slice(&self.carry)
        {
            self.carry.clear();
            self.record(Some(event), true);
        }
        if let Some(format) = self.switch.take() {
            // Read again from the start (the next read), now in the format it turned out to be.
            self.reset();
            (self.format, self.chosen) = (format, true);
            return Ok(true);
        }
        Ok(self.revision != before)
    }

    /// More than [`STEP`] bytes are waiting: read again soon.
    pub fn behind(&self) -> bool {
        std::fs::metadata(&self.path).is_ok_and(|m| m.len() > self.offset)
    }

    fn reset(&mut self) {
        self.format = Format::Empty;
        self.offset = 0;
        self.carry.clear();
        self.skipping = false;
        self.entries.clear();
        self.pending = Pending::default();
        self.cut = false;
        self.revision += 1;
        self.pushed = 0;
        self.resets += 1;
        (self.kept, self.strays, self.other, self.chosen, self.switch) = (0, 0, None, false, None);
        self.interleaved = false;
    }

    fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() && self.switch.is_none() {
            let newline = bytes.iter().position(|&b| b == b'\n');
            if !self.skipping {
                self.carry.extend_from_slice(&bytes[..newline.unwrap_or(bytes.len())]);
                if self.carry.len() > MAX_LINE {
                    self.carry.truncate(8192);
                    self.skipping = true;
                }
            }
            let Some(end) = newline else { break };
            let line = std::mem::take(&mut self.carry);
            if self.skipping {
                self.skipping = false;
                if self.format == Format::Antigravity
                    && let Some(entry) = self.pending.agy.finish_oversized(&line)
                {
                    self.push(entry);
                }
            } else {
                self.line(&line, true);
            }
            bytes = &bytes[end + 1..];
        }
    }

    fn line(&mut self, line: &[u8], show: bool) {
        if self.format == Format::Mixed || line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        self.record(serde_json::from_slice(line).ok(), show);
    }

    fn record(&mut self, event: Option<Value>, show: bool) {
        let format = event.as_ref().map_or(Format::Unknown, Format::event);
        match (self.format, format) {
            (Format::Empty | Format::Unknown, _) => {
                self.format = format;
                self.kept += u64::from(format != Format::Unknown);
            }
            (_, Format::Unknown) => return,
            // A line that reads as another format in a stream whose format is known is skipped,
            // not taken as the stream's: one stray record (a wrapper's line, an `error` record
            // shaped like Codex's) used to blank everything already shown and everything after
            // it (review C6, 2026-12-03). Only a stream that is mostly another format is mixed.
            (known, other) if known != other => {
                // Counted for one other format: a line of yet another one starts the count again.
                self.other = match self.other {
                    Some((format, n)) if format == other => Some((format, n + 1)),
                    _ => {
                        self.interleaved = false;
                        Some((other, 1))
                    }
                };
                self.strays += 1;
                let (_, theirs) = self.other.unwrap_or((other, 0));
                if !self.chosen && !self.interleaved && theirs >= SWITCH && theirs > 2 * self.kept {
                    // The first lines were the strays: the stream is the other format. It is read
                    // again from the start in that one (`read_available`), which is never chosen
                    // again (review of C6: a leading stray blanked the output). Only while the
                    // stream's own lines all came first, and clearly fewer: a few strays early on
                    // never take a stream over (review round 2, H4).
                    self.switch = Some(other);
                } else if self.strays > STRAYS && self.strays > self.kept {
                    self.entries.clear();
                    self.pending = Pending::default();
                    self.format = Format::Mixed;
                    self.revision += 1;
                } else if show && let Some(v) = &event {
                    // A skipped error record is still shown, as its own format reads it: a
                    // wrapper's failure must not go unseen for being shaped otherwise.
                    let errors = entries(v, other);
                    if !errors.is_empty() && errors.iter().all(|e| e.kind == Kind::Error) {
                        for entry in errors {
                            self.push(entry);
                        }
                    }
                }
                return;
            }
            _ => {
                self.kept += 1;
                self.interleaved |= self.other.is_some();
            }
        }
        if show && let Some(v) = event {
            let mut rows = Vec::new();
            let pending_changed = match format {
                Format::Antigravity => self.pending.agy.observe(&v, &mut rows),
                Format::Codex => {
                    rows = codex::entries(&v);
                    self.pending.codex.observe(&v, &mut rows)
                }
                _ => {
                    rows = entries(&v, format);
                    false
                }
            };
            if pending_changed {
                self.revision += 1;
            }
            for entry in rows {
                self.push(entry);
            }
        }
    }

    fn push(&mut self, entry: Entry) {
        self.entries.push_back(entry);
        self.pushed += 1;
        while self.entries.len() > KEEP {
            self.entries.pop_front();
            self.cut = true;
        }
        self.revision += 1;
    }
}

/// The entries of one line of the stream; none for a line that is not an event shown here.
pub fn parse_line(line: &[u8]) -> Vec<Entry> {
    let Ok(v) = serde_json::from_slice::<Value>(line) else { return Vec::new() };
    entries(&v, Format::event(&v))
}

fn entries(v: &Value, format: Format) -> Vec<Entry> {
    match format {
        Format::Codex => return codex::entries(v),
        Format::Antigravity => {
            let mut rows = Vec::new();
            agy::Pending::default().observe(v, &mut rows);
            return rows;
        }
        Format::ClaudeCode | Format::OpenCode => {}
        _ => return Vec::new(),
    }
    let mut out = Vec::new();
    let kind = str_field(v, "type").unwrap_or("");
    let part = v.get("part");
    match kind {
        // OpenCode.
        "text" | "reasoning" if part.is_some() => {
            let text = part.and_then(|p| str_field(p, "text")).unwrap_or("");
            if !text.trim().is_empty() {
                let kind = if kind == "text" { Kind::Text } else { Kind::Thought };
                out.push(Entry::new(kind, "", text));
            }
        }
        "tool_use" if part.is_some() => {
            let part = part.unwrap();
            let tool = str_field(part, "tool").unwrap_or("tool");
            let state = part.get("state");
            let input = state.and_then(|s| s.get("input"));
            let target = state
                .and_then(|s| str_field(s, "title"))
                .map(str::to_owned)
                .or_else(|| input.map(summary))
                .unwrap_or_default();
            let failed = state.and_then(|s| str_field(s, "status")) == Some("error");
            if failed {
                let why = state.and_then(|s| str_field(s, "error")).unwrap_or("");
                let text = if why.is_empty() { target } else { format!("{target} — {}", squeeze(why, 300)) };
                out.push(Entry::new(Kind::Error, tool, &text));
            } else {
                out.push(Entry::new(Kind::Tool, tool, &target));
            }
        }
        "error" => {
            let e = v.get("error").unwrap_or(&Value::Null);
            let text = str_field(e, "message")
                .or_else(|| e.get("data").and_then(|d| str_field(d, "message")))
                .or_else(|| e.as_str())
                .map_or_else(|| squeeze(&e.to_string(), 400), |s| squeeze(s, 400));
            out.push(Entry::new(Kind::Error, "Error", &text));
        }
        // Claude Code.
        "system" => match str_field(v, "subtype") {
            Some("init") => {
                let model = str_field(v, "model").unwrap_or("Claude Code");
                out.push(Entry::new(Kind::Note, "Started", model));
            }
            Some("api_retry") => {
                let attempt = v.get("attempt").and_then(Value::as_u64).unwrap_or(0);
                out.push(Entry::new(Kind::Note, "Retrying", &format!("attempt {attempt}")));
            }
            _ => {}
        },
        "assistant" => {
            for block in blocks(v) {
                match str_field(block, "type") {
                    Some("text") => {
                        let text = str_field(block, "text").unwrap_or("");
                        if !text.trim().is_empty() {
                            out.push(Entry::new(Kind::Text, "", text));
                        }
                    }
                    Some("thinking") => {
                        let text = str_field(block, "thinking").unwrap_or("");
                        if !text.trim().is_empty() {
                            out.push(Entry::new(Kind::Thought, "", text));
                        }
                    }
                    Some("tool_use") => {
                        let tool = str_field(block, "name").unwrap_or("tool");
                        let target = block.get("input").map(summary).unwrap_or_default();
                        out.push(Entry::new(Kind::Tool, tool, &target));
                    }
                    _ => {}
                }
            }
        }
        "user" => {
            for block in blocks(v) {
                if str_field(block, "type") == Some("tool_result")
                    && block.get("is_error").and_then(Value::as_bool) == Some(true)
                {
                    let text = match block.get("content") {
                        Some(Value::String(s)) => squeeze(s, 300),
                        Some(Value::Array(items)) => squeeze(
                            &items.iter().filter_map(|i| str_field(i, "text")).collect::<Vec<_>>().join(" "),
                            300,
                        ),
                        _ => String::new(),
                    };
                    out.push(Entry::new(Kind::Error, "Tool failed", &text));
                }
            }
        }
        "result" => {
            let failed = v.get("is_error").and_then(Value::as_bool) == Some(true);
            let secs = v.get("duration_ms").and_then(Value::as_u64).map(|ms| ms / 1000);
            let title = if failed { "Ended with an error" } else { "Finished" };
            let text = secs.map(|s| format!("after {}", duration(s))).unwrap_or_default();
            out.push(Entry::new(if failed { Kind::Error } else { Kind::Result }, title, &text));
        }
        _ => {}
    }
    out
}

fn blocks(v: &Value) -> impl Iterator<Item = &Value> {
    v.get("message").and_then(|m| m.get("content")).and_then(Value::as_array).into_iter().flatten()
}

/// What a tool was called on, in one line: the first of its usual arguments.
fn summary(input: &Value) -> String {
    const KEYS: [&str; 10] = [
        "file_path",
        "filePath",
        "path",
        "command",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
        "notebook_path",
    ];
    KEYS.iter().find_map(|k| str_field(input, k)).map(|s| squeeze(s, 200)).unwrap_or_default()
}

/// Seconds as "42s", "3m 05s" or "1h 02m".
pub fn duration(secs: u64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, put};

    #[test]
    fn truncation_during_alignment_retries_from_fresh_metadata() {
        let dir = TempDir::new("bridge-alignment-race");
        let path = dir.0.join("job_a_1.jsonl");
        put(&path, "{\"type\":\"text\",\"part\":{\"text\":\"replacement\"}}\n");
        let mut tail = Tail::new(&path);
        assert!(!tail.read_available(File::open(&path).unwrap(), START * 2, false).unwrap());
        assert!(tail.entries.is_empty() && tail.behind());
        assert!(tail.read().unwrap());
        assert_eq!(tail.entries[0].text, "replacement");
    }
}
