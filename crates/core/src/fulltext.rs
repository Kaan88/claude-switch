//! Read-only conversation search, with bounded lines and result excerpts.

use std::io::{self, BufRead, BufReader};
use std::ops::Range;

use serde_json::Value;

use crate::transcript::{LineKind, MAX_LINE, line_kind};

pub const SHOWN: usize = 3;
const CHUNK: usize = 64 * 1024;

/// A scan can be interrupted between chunks, even inside an oversized record.
/// Like the live reader, ignore unterminated lines (the writer may still be appending).
/// Replays native `claude-switch-native` `cut` and `replace` operations so undone or superseded
/// turns never leak into conversation search or details statistics (L5, L6).
pub(crate) fn records(
    input: impl io::Read,
    cancelled: impl Fn() -> bool,
    mut visit: impl FnMut(LineKind, &Value),
) -> io::Result<()> {
    let mut reader = BufReader::with_capacity(CHUNK, input);
    let mut line = Vec::new();
    let mut over = false;
    let mut unreadable = None;
    let mut native_mode = false;
    let mut native_records: Vec<(LineKind, Value, Option<String>)> = Vec::new();
    let mut byte_offset: u64 = 0;
    let mut visit_line = |bytes: &[u8], line_offset: u64| {
        const NATIVE_VER: &[u8] = b"\"claude-switch-native\"";
        const NATIVE_OP: &[u8] = b"\"native-agent\"";
        if !native_mode
            && (bytes.windows(NATIVE_VER.len()).any(|w| w == NATIVE_VER)
                || bytes.windows(NATIVE_OP.len()).any(|w| w == NATIVE_OP))
        {
            native_mode = true;
        }
        if native_mode {
            if let Err(err) = record_native(bytes, line_offset, &mut native_records) {
                unreadable = Some(err);
            }
        } else if let Err(err) = record(bytes, &mut visit) {
            unreadable = Some(err);
        }
    };
    while !cancelled() {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        let mut rest = chunk;
        while !rest.is_empty() && !cancelled() {
            let end = rest.iter().position(|&b| b == b'\n');
            let len = end.unwrap_or(rest.len());
            let part = &rest[..len];
            over |= len + usize::from(end.is_some()) > MAX_LINE - line.len();
            if end.is_some() {
                if !over {
                    if line.is_empty() {
                        visit_line(part, byte_offset);
                    } else {
                        let start = byte_offset.saturating_sub(line.len() as u64);
                        line.extend_from_slice(part);
                        visit_line(&line, start);
                    }
                }
                byte_offset += (len + 1) as u64;
                line.clear();
                over = false;
                rest = &rest[len + 1..];
            } else {
                if !over {
                    line.extend_from_slice(part);
                }
                byte_offset += len as u64;
                break;
            }
        }
        let len = chunk.len();
        reader.consume(len);
    }
    if unreadable.is_none() && native_mode && !cancelled() {
        for (kind, msg, _) in &native_records {
            if cancelled() {
                break;
            }
            visit(*kind, msg);
        }
    }
    unreadable.map_or(Ok(()), Err)
}

/// Parses one line of a native transcript, replaying `cut` (undo) and `replace` (compaction)
/// records in memory so only effective conversation history is emitted (L5, L6).
fn record_native(bytes: &[u8], line_offset: u64, out: &mut Vec<(LineKind, Value, Option<String>)>) -> io::Result<()> {
    if !bounded_structure(bytes, 65_536) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Conversation record exceeds the JSON structure budget",
        ));
    }
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else { return Ok(()) };
    if value["type"] == "native-agent" {
        if !crate::transcript::native_record_at(&value, line_offset) {
            return Ok(());
        }
        match value["op"].as_str() {
            Some("cut") => {
                if let Some(before) = value["before"].as_str()
                    && let Some(pos) = out.iter().position(|(_, _, nid)| nid.as_deref() == Some(before))
                {
                    out.truncate(pos);
                }
            }
            Some("replace") => {
                out.clear();
                for msg in value["conversation"].as_array().into_iter().flatten() {
                    if msg["metadata"]["userVisible"] == false {
                        continue;
                    }
                    let role = msg["role"].as_str().unwrap_or_default();
                    let kind = match role {
                        "user" => LineKind::User,
                        "assistant" => LineKind::Assistant,
                        _ => continue,
                    };
                    let mut blocks = Vec::new();
                    for item in msg["content"].as_array().into_iter().flatten() {
                        if let Some(text) = item["text"].as_str() {
                            blocks.push(serde_json::json!({"type": "text", "text": text}));
                        } else if item["type"] == "toolRequest" || item["toolRequest"].is_object() {
                            let id = item["id"].as_str().unwrap_or_default();
                            blocks.push(serde_json::json!({"type": "tool_use", "id": id}));
                        }
                    }
                    let native_id = msg["id"].as_str().map(str::to_owned);
                    let mut message = serde_json::json!({"role": role, "content": blocks});
                    if let Some(id) = &native_id {
                        message["id"] = serde_json::json!(id);
                    }
                    if let Some(u) = msg["metadata"]["usage"].as_object() {
                        let mut usage = serde_json::Map::new();
                        if let Some(v) = u.get("inputTokens").and_then(Value::as_u64) {
                            usage.insert("input_tokens".into(), serde_json::json!(v));
                        }
                        if let Some(v) = u.get("outputTokens").and_then(Value::as_u64) {
                            usage.insert("output_tokens".into(), serde_json::json!(v));
                        }
                        if let Some(v) = u.get("cacheReadTokens").and_then(Value::as_u64) {
                            usage.insert("cache_read_input_tokens".into(), serde_json::json!(v));
                        }
                        if let Some(v) = u.get("cacheWriteTokens").and_then(Value::as_u64) {
                            usage.insert("cache_creation_input_tokens".into(), serde_json::json!(v));
                        }
                        if !usage.is_empty() {
                            message["usage"] = Value::Object(usage);
                        }
                    }
                    out.push((kind, message, native_id));
                }
            }
            _ => {}
        }
        return Ok(());
    }
    let Some(kind) = line_kind(bytes) else { return Ok(()) };
    if !matches!(kind, LineKind::User | LineKind::Assistant) {
        return Ok(());
    }
    let expected = if kind == LineKind::User { "user" } else { "assistant" };
    let message = &value["message"];
    if value["type"] == expected
        && (kind != LineKind::User || crate::prompt_clean::main_user(&value))
        && ["isMeta", "isSidechain", "isCompactSummary", "isApiErrorMessage"].into_iter().all(|k| value[k] != true)
        && value["parent_tool_use_id"].is_null()
        && value["parentToolUseId"].is_null()
        && message.is_object()
    {
        let native_id = value["native"]["id"].as_str().map(str::to_owned);
        out.push((kind, message.clone(), native_id));
    }
    Ok(())
}

fn record(bytes: &[u8], visit: &mut impl FnMut(LineKind, &Value)) -> io::Result<()> {
    let Some(kind) = line_kind(bytes) else { return Ok(()) };
    if !bounded_structure(bytes, 65_536) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Conversation record exceeds the JSON structure budget",
        ));
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else { return Ok(()) };
    // A compaction of the main conversation is passed on as a `System` record: the boundary's
    // `compactMetadata`, or null for the summary.
    let compaction = value["type"] == "system" && value["subtype"] == "compact_boundary"
        || value["type"] == "user" && value["isCompactSummary"] == true;
    if compaction && value["isSidechain"] != true && value["parent_tool_use_id"].is_null() {
        let meta = if value["type"] == "system" { &value["compactMetadata"] } else { &Value::Null };
        visit(LineKind::System, if meta.is_object() { meta } else { &Value::Null });
        return Ok(());
    }
    if kind == LineKind::System {
        return Ok(());
    }
    if kind == LineKind::Attachment {
        if crate::prompt_clean::queued_human(&value).is_some() {
            // Move the blocks rather than copying a possibly large picture.
            let content = value["attachment"]["prompt"].take();
            value["attachment"]["content"] = content;
            visit(kind, &value["attachment"]);
        }
        return Ok(());
    }
    let expected = if kind == LineKind::User { "user" } else { "assistant" };
    let message = &value["message"];
    if value["type"] == expected
        && (kind != LineKind::User || crate::prompt_clean::main_user(&value))
        && ["isMeta", "isSidechain", "isCompactSummary", "isApiErrorMessage"].into_iter().all(|k| value[k] != true)
        && value["parent_tool_use_id"].is_null()
        && value["parentToolUseId"].is_null()
        && message.is_object()
    {
        visit(kind, message);
    }
    Ok(())
}

fn bounded_structure(bytes: &[u8], mut remaining: usize) -> bool {
    let (mut quoted, mut escaped) = (false, false);
    for &b in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
            }
        } else if b == b'"' {
            quoted = true;
        } else if matches!(b, b'{' | b'[' | b',' | b':') {
            let Some(next) = remaining.checked_sub(1) else { return false };
            remaining = next;
        }
    }
    true
}

pub(crate) fn blocks(message: &Value) -> impl Iterator<Item = &Value> {
    message["content"].as_array().into_iter().flatten()
}

pub(crate) fn text(message: &Value) -> impl Iterator<Item = &str> {
    message["content"]
        .as_str()
        .into_iter()
        .chain(blocks(message).filter(|block| block["type"] == "text").filter_map(|block| block["text"].as_str()))
}

pub(crate) fn prompts(kind: LineKind, message: &Value) -> impl Iterator<Item = String> {
    use crate::transcript::PasteEnvelope;
    let envelope = if kind == LineKind::Attachment { PasteEnvelope::Queued } else { PasteEnvelope::User };
    crate::prompt_clean::prompt_blocks(text(message), envelope)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub line: String,
    /// Byte ranges in `line`, sorted and disjoint.
    pub matches: Vec<Range<usize>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hits {
    pub shown: Vec<Hit>,
    pub more: usize,
}

#[derive(Debug)]
pub struct Query(Vec<String>);

impl Query {
    pub fn new(text: &str) -> Option<Self> {
        let mut words: Vec<_> = text.split_whitespace().map(fold).collect();
        words.sort_unstable();
        words.dedup();
        (!words.is_empty()).then_some(Self(words))
    }

    /// Terms that are kept whole: a quoted phrase is one term, matched with its inner spaces as
    /// they are (a line is compared with its own spacing).
    pub fn from_terms(terms: &[String]) -> Option<Self> {
        let mut words: Vec<_> = terms.iter().map(|t| fold(t.trim())).filter(|t| !t.is_empty()).collect();
        words.sort_unstable();
        words.dedup();
        (!words.is_empty()).then_some(Self(words))
    }

    /// Publish each newly visible hit immediately, and publish the final overflow count once.
    pub fn scan(
        &self,
        input: impl io::Read,
        cancelled: impl Fn() -> bool,
        mut publish: impl FnMut(&Hits),
    ) -> io::Result<()> {
        let mut hits = Hits::default();
        let result = records(input, &cancelled, |kind, message| {
            if kind == LineKind::System {
                return;
            }
            let parts: Vec<_> = if matches!(kind, LineKind::User | LineKind::Attachment) {
                prompts(kind, message).map(std::borrow::Cow::Owned).collect()
            } else {
                text(message).map(std::borrow::Cow::Borrowed).collect()
            };
            for line in parts.iter().flat_map(|part| part.split(['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}'])) {
                if cancelled() {
                    break;
                }
                let folded = fold(line);
                if !self.0.iter().all(|part| folded.contains(part.as_str())) {
                    continue;
                }
                if hits.shown.len() < SHOWN {
                    hits.shown.push(self.excerpt(line, &folded));
                    publish(&hits);
                } else {
                    hits.more += 1;
                }
            }
        });
        if hits.more > 0 && !cancelled() {
            publish(&hits);
        }
        result
    }

    fn excerpt(&self, line: &str, folded: &str) -> Hit {
        let first = self.0.iter().filter_map(|word| folded.find(word)).min().unwrap_or_default();
        let (first, folded_start) = source_start(line, first);
        let from = line[..first].char_indices().rev().nth(31).map_or(0, |(i, _)| i);
        let tail = &line[from..];
        let to = from + tail.char_indices().nth(256).map_or(tail.len(), |(i, _)| i);
        let mut excerpt = String::new();
        if from > 0 {
            excerpt.push('…');
        }
        let shown = |c: char| if c.is_control() { ' ' } else { c };
        excerpt.extend(line[from..first].chars().map(shown));
        // Keep character-to-byte mapping in the rendered excerpt, including tabs/control text.
        let mut offsets = Vec::with_capacity(257);
        let mut pos = folded_start;
        let mut after_i = false;
        for c in line[first..to].chars() {
            offsets.push((pos, excerpt.len()));
            pos += folded_chars(c, &mut after_i).map(char::len_utf8).sum::<usize>();
            excerpt.push(shown(c));
        }
        offsets.push((pos, excerpt.len()));
        if to < line.len() {
            excerpt.push('…');
        }
        let mut ranges = Vec::new();
        for word in &self.0 {
            // Include matches crossing the right edge, without searching the whole line again.
            let end = folded.floor_char_boundary(pos.saturating_add(word.len() - 1).min(folded.len()));
            let mut cursor = folded_start;
            while let Some(i) = folded[cursor..end].find(word) {
                let start = cursor + i;
                if start >= pos {
                    break;
                }
                let a = offsets.partition_point(|&(pos, _)| pos <= start) - 1;
                let mut b = offsets.partition_point(|&(p, _)| p < (start + word.len()).min(pos));
                // A char that folded to nothing right after the match (the dot of a decomposed
                // `I` + U+0307) belongs to it.
                while b + 1 < offsets.len() && offsets[b + 1].0 == offsets[b].0 {
                    b += 1;
                }
                ranges.push(offsets[a].1..offsets[b].1);
                if start + word.len() >= pos {
                    break;
                }
                cursor = folded.ceil_char_boundary(start + 1);
            }
        }
        ranges.sort_unstable_by_key(|r| r.start);
        let mut matches: Vec<Range<usize>> = Vec::new();
        for r in ranges {
            if let Some(last) = matches.last_mut().filter(|last| last.end >= r.start) {
                last.end = last.end.max(r.end);
            } else {
                matches.push(r);
            }
        }
        Hit { line: excerpt, matches }
    }
}

fn fold(text: &str) -> String {
    if text.is_ascii() {
        let low = text.to_ascii_lowercase();
        return if low.contains('\\') { low.replace('\\', "/") } else { low };
    }
    let mut out = String::with_capacity(text.len());
    let mut after_i = false;
    for c in text.chars() {
        out.extend(folded_chars(c, &mut after_i));
    }
    out
}

/// Fold `c`, treating both slashes as `/`. The dot that lowercasing `İ` leaves
/// after its `i` (U+0307) is dropped, as in the Sessions search.
fn folded_chars(c: char, after_i: &mut bool) -> impl Iterator<Item = char> {
    let c = if c == '\\' { '/' } else { c };
    c.to_lowercase().filter(move |&l| {
        if l == '\u{307}' && *after_i {
            return false;
        }
        *after_i = l == 'i';
        true
    })
}

/// Source and folded byte at the beginning of the character containing the first hit.
fn source_start(text: &str, at: usize) -> (usize, usize) {
    if text.is_ascii() {
        // Lowercasing and slash folding both preserve ASCII byte offsets.
        return (at, at);
    }
    let (mut pos, mut after_i) = (0, false);
    for (i, c) in text.char_indices() {
        let len = folded_chars(c, &mut after_i).map(char::len_utf8).sum::<usize>();
        if pos + len > at {
            return (i, pos);
        }
        pos += len;
    }
    (text.len(), pos)
}

#[cfg(test)]
pub(crate) mod tests;
