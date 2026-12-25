//! The sessions on disk: transcripts joined with the desktop apps' records.

use crate::util::{squeeze, str_field};
use crate::{App, Config, Roots, Session, SessionKind};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

mod archive_excerpts;
mod cache;
mod grouping;
mod prompts;
pub use archive_excerpts::archive_excerpts;
pub use cache::{RowActivity, ScanCache, Stamp, changed_row_activity, changed_row_activity_full};
pub use prompts::{TurnActivity, naming_prompts, row_activity, turn_activity};

/// How much of a transcript is read at its start and at its end.
const CHUNK: u64 = 256 * 1024;

/// Where a session's title came from, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum TitleFrom {
    Id,
    Prompt,
    Desktop,
    Ai,
    Custom,
}

/// Byte span and hash of the newest `session-owner` line found in a transcript, so a same-length
/// in-place edit of that record (followed by an append) is detected cheaply without rescanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerAnchor {
    /// Byte offset where the `session-owner` line starts (`0` or right after `\n`).
    pub offset: u64,
    /// Byte length of the line (without trailing `\r` or `\n`).
    pub len: usize,
    /// Hash of `file[offset .. offset + len]`.
    pub hash: u64,
}

/// A small fingerprint of the bytes immediately before `checked_end` (up to 4 KiB) plus the newest
/// `session-owner` record's anchor, used to verify that a grown transcript was appended to rather
/// than rewritten in place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TailCheck {
    /// Byte offset right after the last `\n` covered by the read (`0` when none).
    pub checked_end: u64,
    /// Number of bytes hashed immediately before `checked_end` (`<= 4096`).
    pub fp_len: usize,
    /// Hash of `file[checked_end - fp_len .. checked_end]`.
    pub fp: u64,
    /// Span and hash of the newest `session-owner` record, when one was found.
    pub owner_anchor: Option<OwnerAnchor>,
}

/// The lines of the head and the tail of a file, in file order, partial lines at the cut dropped.
struct Lines {
    head: Vec<u8>,
    tail: Vec<u8>,
    /// The cut tail half of the line straddling the start of `tail`, carried into a backwards scan.
    tail_cut: Vec<u8>,
    /// Last newline offset and 4 KiB pre-newline hash recorded before trimming `tail`.
    tail_check: TailCheck,
    whole: bool,
}

impl Lines {
    /// Reads at most `head_len` bytes of the start and `CHUNK` bytes of the end. With `head_len` 0
    /// only the tail is read.
    fn read(file: &Path, head_len: u64) -> Option<Lines> {
        let mut f = File::open(file).ok()?;
        let len = f.metadata().ok()?.len();
        Self::read_from(&mut f, len, head_len)
    }

    fn read_from(f: &mut File, len: u64, head_len: u64) -> Option<Lines> {
        if len <= head_len + CHUNK {
            let mut all = Vec::with_capacity(len as usize);
            f.take(len).read_to_end(&mut all).ok()?;
            let checked_end = all.iter().rposition(|&b| b == b'\n').map_or(0, |i| i as u64 + 1);
            let fp_len = checked_end.min(4096) as usize;
            let fp =
                if fp_len == 0 { 0 } else { hash_bytes(&all[checked_end as usize - fp_len..checked_end as usize]) };
            let tail_check = TailCheck { checked_end, fp_len, fp, owner_anchor: None };
            return Some(Lines { head: all, tail: Vec::new(), tail_cut: Vec::new(), tail_check, whole: true });
        }
        let mut head = vec![0; head_len as usize];
        f.read_exact(&mut head).ok()?;
        if let Some(end) = head.iter().rposition(|&b| b == b'\n') {
            head.truncate(end + 1);
        } else {
            head.clear();
        }
        // One byte more than the chunk: when it is the end of a line, only it is dropped, and the line
        // that starts at the chunk's first byte is kept.
        let tail_origin = len - CHUNK - 1;
        f.seek(SeekFrom::Start(tail_origin)).ok()?;
        let mut tail = Vec::with_capacity(CHUNK as usize + 1);
        f.take(CHUNK + 1).read_to_end(&mut tail).ok()?;
        // Record the last newline offset and pre-newline fingerprint before trimming `tail`, so a
        // final line longer than CHUNK whose only newline is at EOF still keeps `checked_end = len`.
        let checked_end = tail.iter().rposition(|&b| b == b'\n').map_or(0, |i| tail_origin + i as u64 + 1);
        let fp_len = checked_end.min(4096) as usize;
        let fp = if fp_len == 0 {
            0
        } else if checked_end - tail_origin >= fp_len as u64 {
            let end_in_tail = (checked_end - tail_origin) as usize;
            hash_bytes(&tail[end_in_tail - fp_len..end_in_tail])
        } else {
            f.seek(SeekFrom::Start(checked_end - fp_len as u64)).ok()?;
            let mut fp_buf = vec![0; fp_len];
            f.read_exact(&mut fp_buf).ok()?;
            hash_bytes(&fp_buf)
        };
        let tail_check = TailCheck { checked_end, fp_len, fp, owner_anchor: None };
        let tail_cut = match tail.iter().position(|&b| b == b'\n') {
            Some(start) => {
                let cut = tail[..start].to_vec();
                tail.drain(..=start);
                cut
            }
            None => {
                tail.clear();
                Vec::new()
            }
        };
        Some(Lines { head, tail, tail_cut, tail_check, whole: false })
    }

    fn iter(&self) -> impl DoubleEndedIterator<Item = &[u8]> + '_ {
        let mut all = split_lines(&self.head);
        all.extend(split_lines(&self.tail));
        all.into_iter()
    }

    fn recent(&self) -> impl Iterator<Item = &[u8]> {
        let buf = if self.whole {
            let start = self.head.len().saturating_sub(CHUNK as usize);
            let tail = &self.head[start..];
            if start == 0 || self.head[start - 1] == b'\n' {
                tail
            } else {
                tail.iter().position(|&b| b == b'\n').map_or(&[][..], |i| &tail[i + 1..])
            }
        } else {
            &self.tail
        };
        buf.rsplit(|&b| b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).filter(|l| !l.is_empty())
    }
}

/// The non-blank lines of a buffer, without their line ends.
fn split_lines(buf: &[u8]) -> Vec<&[u8]> {
    buf.split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
        .collect()
}

/// Whether a line holds `needle`: a cheap test before a line is parsed. A line that is not UTF-8
/// would not parse either.
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    match (std::str::from_utf8(hay), std::str::from_utf8(needle)) {
        (Ok(h), Ok(n)) => h.contains(n),
        _ => false,
    }
}

fn parse(line: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(line).ok().filter(Value::is_object)
}

fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// The text blocks of a message's content (a string, or blocks of which the `text` ones count).
fn texts(v: &Value) -> Vec<&str> {
    content_texts(&v["message"]["content"])
}

fn content_texts(content: &Value) -> Vec<&str> {
    match content {
        Value::String(s) => vec![s.as_str()],
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect(),
        _ => Vec::new(),
    }
}

/// The prompt a user line holds, when it is one a person typed.
fn prompt_of(v: &Value, max: usize) -> Option<String> {
    Some(squeeze(&prompt_text(v)?, max)).filter(|t| !t.is_empty())
}

fn prompt_text(v: &Value) -> Option<String> {
    if !crate::prompt_clean::main_user(v) {
        return None;
    }
    let clean = crate::prompt_clean::prompt_blocks(texts(v), crate::transcript::PasteEnvelope::User)
        .collect::<Vec<_>>()
        .join(" ");
    (!clean.trim().is_empty()).then_some(clean)
}

fn transcript_id(file: &Path) -> Option<&str> {
    let id = file.file_stem()?.to_str()?;
    (file.extension().is_some_and(|e| e == "jsonl") && !id.is_empty()).then_some(id)
}

fn read_inner(file: &Path, stamp: Stamp, lines: &Lines) -> Option<(Session, TitleFrom)> {
    let id = file.file_stem()?.to_str()?.to_string();
    let transcript_ms = stamp.modified_ms();
    let (last_prompt, turn_ended) = prompts::activity(lines);
    let grouping = grouping::head(&lines.head, &id);
    let (mut custom, mut ai, mut prompt) = (None::<String>, None::<String>, None::<String>);
    let mut is_session = false;
    for line in lines.iter() {
        let titled = contains(line, b"-title\"");
        let user = prompt.is_none() && contains(line, b"\"user\"");
        if !titled && !user {
            continue;
        }
        let Some(v) = parse(line) else { continue };
        match str_field(&v, "type") {
            Some("custom-title") => custom = str_field(&v, "customTitle").map(|s| squeeze(s, 200)).or(custom),
            Some("ai-title") => ai = str_field(&v, "aiTitle").map(|s| squeeze(s, 200)).or(ai),
            Some("user") if !flag(&v, "isSidechain") => {
                is_session = true;
                if prompt.is_none() {
                    prompt = prompt_of(&v, 80);
                }
            }
            _ => {}
        }
    }
    let (mut cwd, mut branch, mut entrypoint, mut model) =
        (None::<String>, None::<String>, None::<String>, None::<String>);
    let mut answered = false;
    for line in lines.iter().rev() {
        let needed = (!is_session || cwd.is_none()) && contains(line, b"\"cwd\"")
            || (!is_session || entrypoint.is_none()) && contains(line, b"\"entrypoint\"")
            || (!is_session || branch.is_none()) && contains(line, b"\"gitBranch\"")
            || model.is_none() && contains(line, b"\"model\"")
            || !answered && contains(line, b"\"assistant\"");
        if !needed {
            continue;
        }
        let Some(v) = parse(line) else { continue };
        if flag(&v, "isSidechain") {
            continue;
        }
        let kind = str_field(&v, "type");
        if matches!(kind, Some("user" | "assistant")) {
            is_session = true;
        }
        let take = |slot: &mut Option<String>, key: &str| {
            if slot.is_none() {
                *slot = str_field(&v, key).map(str::to_string);
            }
        };
        take(&mut cwd, "cwd");
        take(&mut branch, "gitBranch");
        take(&mut entrypoint, "entrypoint");
        if kind == Some("assistant") && !flag(&v, "isVirtual") {
            if model.is_none()
                && let Some(m) = v["message"]["model"].as_str().filter(|s| !s.is_empty())
            {
                model = Some(m.to_owned());
            }
            if !answered
                && !flag(&v, "isApiErrorMessage")
                && !flag(&v, "isMeta")
                && !flag(&v, "isCompactSummary")
                && texts(&v).iter().any(|t| !t.trim().is_empty())
            {
                answered = true;
            }
        }
        if is_session && cwd.is_some() && entrypoint.is_some() && branch.is_some() && model.is_some() && answered {
            break;
        }
    }
    if !is_session {
        return None;
    }
    let (title, from) = match (custom, ai, prompt) {
        (Some(t), _, _) => (t, TitleFrom::Custom),
        (None, Some(t), _) => (t, TitleFrom::Ai),
        (None, None, Some(t)) => (t, TitleFrom::Prompt),
        _ => (id.chars().take(8).collect(), TitleFrom::Id),
    };
    let session = Session {
        kind: SessionKind::Claude,
        title,
        named: from == TitleFrom::Custom,
        last_prompt,
        grouping,
        turn_ended,
        code_mode: false,
        answered,
        transcript_ms,
        cwd: cwd.map(PathBuf::from).unwrap_or_default(),
        branch,
        last_active_ms: transcript_ms,
        bytes: stamp.size(),
        last_app: if entrypoint.as_deref() == Some("claude-desktop") { App::Desktop } else { App::Cli },
        desktop_id: None,
        desktop_account: None,
        archived: false,
        worker: entrypoint.as_deref().is_some_and(|e| e.starts_with("sdk")),
        file: file.to_path_buf(),
        owner_uuid: None,
        model,
        endpoint: None,
        endpoint_id: None,
        id,
    };
    Some((session, from))
}

/// Reads a native transcript through the single typed [`crate::native_history`] reader so
/// `branch`, `cwd`, coherent `(model, endpoint, endpoint_id)`, `last_prompt`, and `turn_ended`
/// always reflect the effective history (Cause A, Blocker 11, L7).
fn read_native_inner(file: &Path, f: &mut File, stamp: Stamp) -> Option<(Session, TitleFrom)> {
    let id = file.file_stem()?.to_str()?.to_string();
    let transcript_ms = stamp.modified_ms();
    f.seek(SeekFrom::Start(0)).ok()?;
    let eff = crate::native_history::read(f.take(stamp.size()), || false).ok()?;
    if !eff.saw_conversation_record {
        return None;
    }
    let (last_prompt, turn_ended) = eff.last_prompt_and_turn_ended();
    let answered = eff.first_delivered_prompt().is_some();
    let first_prompt = eff.first_prompt().map(|p| squeeze(&p, 80));
    let (title, from) = match (eff.custom_title, eff.ai_title, first_prompt) {
        (Some(t), _, _) => (squeeze(&t, 200), TitleFrom::Custom),
        (None, Some(t), _) => (squeeze(&t, 200), TitleFrom::Ai),
        (None, None, Some(t)) => (t, TitleFrom::Prompt),
        _ => (id.chars().take(8).collect(), TitleFrom::Id),
    };
    let session = Session {
        kind: SessionKind::Native,
        title,
        named: from == TitleFrom::Custom,
        last_prompt,
        grouping: Default::default(),
        turn_ended,
        code_mode: false,
        answered,
        transcript_ms,
        cwd: eff.cwd.unwrap_or_default(),
        branch: eff.branch,
        last_active_ms: transcript_ms,
        bytes: stamp.size(),
        last_app: App::Cli,
        desktop_id: None,
        desktop_account: None,
        archived: false,
        worker: false,
        file: file.to_path_buf(),
        owner_uuid: None,
        model: eff.latest_endpoint.model,
        endpoint: eff.latest_endpoint.endpoint,
        endpoint_id: eff.latest_endpoint.endpoint_id,
        id,
    };
    Some((session, from))
}

struct OwnerHit {
    owner: Option<String>,
    /// Byte offset of the line's first byte inside the searched buffer.
    start: usize,
    /// Byte length of the line (without trailing `\r` or `\n`).
    len: usize,
    /// Hash of `buf[start .. start + len]`.
    hash: u64,
}

impl OwnerHit {
    fn anchor(&self, buf_origin: u64) -> OwnerAnchor {
        OwnerAnchor { offset: buf_origin + self.start as u64, len: self.len, hash: self.hash }
    }
}

/// The last `session-owner` record in `buf` together with its byte span inside `buf`.
fn owner_in_buf(buf: &[u8]) -> Option<OwnerHit> {
    let mut end = buf.len();
    loop {
        let start = buf[..end].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let raw = &buf[start..end];
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if contains(line, b"\"session-owner\"")
            && let Some(v) = parse(line)
            && str_field(&v, "type") == Some("session-owner")
        {
            return Some(OwnerHit {
                owner: str_field(&v, "accountUuid").map(str::to_owned),
                start,
                len: line.len(),
                hash: hash_bytes(line),
            });
        }
        if start == 0 {
            return None;
        }
        end = start - 1;
    }
}

/// Cached owner-scan progress for one transcript in [`ScanCache`]. A validated anchor bounds the
/// backwards scan when the transcript grows. Without an anchor, search to the beginning.
#[derive(Clone, Debug)]
struct OwnerCache {
    owner: Option<String>,
    tail: TailCheck,
    /// Prefix length and hash of `lines.head`, to detect in-place rewrites that kept the file id.
    head_fp_len: usize,
    head_fp: u64,
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn head_fingerprint(head: &[u8]) -> (usize, u64) {
    let n = head.len().min(4096);
    (n, hash_bytes(&head[..n]))
}

/// Checks whether the bytes immediately before `prev.checked_end` still match `prev.fp`.
fn tail_matches(f: &mut File, len: u64, lines: &Lines, prev: TailCheck) -> std::io::Result<bool> {
    if prev.checked_end == 0 || prev.checked_end > len || prev.fp_len == 0 {
        return Ok(false);
    }
    let start = prev.checked_end - prev.fp_len as u64;
    if !lines.whole && !lines.tail.is_empty() {
        let tail_start = len.saturating_sub(lines.tail.len() as u64);
        if start >= tail_start {
            let from = (start - tail_start) as usize;
            return Ok(hash_bytes(&lines.tail[from..from + prev.fp_len]) == prev.fp);
        }
    }
    let mut buf = vec![0; prev.fp_len];
    f.seek(SeekFrom::Start(start))?;
    f.read_exact(&mut buf)?;
    Ok(hash_bytes(&buf) == prev.fp)
}

/// Checks whether the previously found `session-owner` record is still intact at its exact offset
/// and line boundaries.
fn anchor_matches(f: &mut File, len: u64, a: OwnerAnchor) -> std::io::Result<bool> {
    let Some(end) = a.offset.checked_add(a.len as u64) else { return Ok(false) };
    if end > len {
        return Ok(false);
    }
    let lead = usize::from(a.offset > 0);
    let trail = usize::from(end < len);
    let mut buf = vec![0; lead + a.len + trail];
    f.seek(SeekFrom::Start(a.offset - lead as u64))?;
    f.read_exact(&mut buf)?;
    if lead == 1 && buf[0] != b'\n' {
        return Ok(false);
    }
    if trail == 1 && !matches!(buf[lead + a.len], b'\n' | b'\r') {
        return Ok(false);
    }
    Ok(hash_bytes(&buf[lead..lead + a.len]) == a.hash)
}

type FoundOwner = (Option<String>, OwnerAnchor);

/// Scans backwards in `f` from `end` down to `floor` in [`CHUNK`]-byte steps, carrying `carry`
/// (the trailing bytes of a line cut at `end`, containing no `\n`). `floor_is_line_start` is true
/// when `floor == 0` or byte `floor - 1` is known to be `\n`. Stops as soon as the newest
/// `session-owner` record is found, returning `(found, bytes_read)`.
fn scan_owner_backwards(
    f: &mut File,
    mut end: u64,
    floor: u64,
    floor_is_line_start: bool,
    mut carry: Vec<u8>,
) -> std::io::Result<(Option<FoundOwner>, u64)> {
    let mut read_bytes = 0u64;
    while end > floor {
        let start = end.saturating_sub(CHUNK).max(floor);
        let n = (end - start) as usize;
        let mut buf = vec![0; n];
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut buf)?;
        read_bytes += n as u64;
        buf.extend_from_slice(&carry);
        let at_line_start = start == 0 || (start == floor && floor_is_line_start);
        let (first, whole, whole_origin) = if at_line_start {
            (Vec::new(), &buf[..], start)
        } else if let Some(i) = buf.iter().position(|&b| b == b'\n') {
            (buf[..i].to_vec(), &buf[i + 1..], start + i as u64 + 1)
        } else {
            (Vec::new(), &[][..], start)
        };
        if let Some(hit) = owner_in_buf(whole) {
            let anchor = hit.anchor(whole_origin);
            return Ok((Some((hit.owner, anchor)), read_bytes));
        }
        carry = first;
        end = start;
    }
    if end == floor
        && floor_is_line_start
        && !carry.is_empty()
        && let Some(hit) = owner_in_buf(&carry)
    {
        let anchor = hit.anchor(floor);
        return Ok((Some((hit.owner, anchor)), read_bytes));
    }
    Ok((None, read_bytes))
}

/// The account (`session-owner.accountUuid`) last recorded in `f`, scanning backwards in chunks
/// until the newest complete record is found or the head is reached. When `previous` is from an
/// earlier scan of the same grown file whose head, pre-`checked_end` bytes and cached owner record
/// are all unchanged, scans backwards down to the validated anchor's offset. Without an anchor,
/// a changed transcript may have gained its first owner in an earlier line, so search to the head.
fn read_owner_cached(
    f: &mut File,
    len: u64,
    lines: &Lines,
    previous: Option<&OwnerCache>,
) -> std::io::Result<(OwnerCache, u64)> {
    let (head_fp_len, head_fp) = head_fingerprint(&lines.head);
    let mut tail = lines.tail_check;
    if lines.whole {
        let hit = owner_in_buf(&lines.head);
        tail.owner_anchor = hit.as_ref().map(|h| h.anchor(0));
        return Ok((OwnerCache { owner: hit.and_then(|h| h.owner), tail, head_fp_len, head_fp }, 0));
    }
    let tail_start = len.saturating_sub(lines.tail.len() as u64);
    if let Some(hit) = owner_in_buf(&lines.tail) {
        tail.owner_anchor = Some(hit.anchor(tail_start));
        return Ok((OwnerCache { owner: hit.owner, tail, head_fp_len, head_fp }, 0));
    }
    if let Some(prev) = previous
        && let Some(anchor) = prev.tail.owner_anchor
        && lines.head.len() >= prev.head_fp_len
        && hash_bytes(&lines.head[..prev.head_fp_len]) == prev.head_fp
        && tail_matches(f, len, lines, prev.tail)?
        && anchor_matches(f, len, anchor)?
    {
        let floor = anchor.offset;
        if !lines.tail.is_empty() && floor >= tail_start {
            tail.owner_anchor = prev.tail.owner_anchor;
            return Ok((OwnerCache { owner: prev.owner.clone(), tail, head_fp_len, head_fp }, 0));
        }
        let (found, bytes) =
            scan_owner_backwards(f, len.saturating_sub(CHUNK + 1), floor, true, lines.tail_cut.clone())?;
        let owner = match found {
            Some((owner, anchor)) => {
                tail.owner_anchor = Some(anchor);
                owner
            }
            None => {
                tail.owner_anchor = prev.tail.owner_anchor;
                prev.owner.clone()
            }
        };
        return Ok((OwnerCache { owner, tail, head_fp_len, head_fp }, bytes));
    }
    let head_end = lines.head.len() as u64;
    let floor_is_line_start = head_end == 0 || lines.head.last() == Some(&b'\n');
    let (found, bytes) =
        scan_owner_backwards(f, len.saturating_sub(CHUNK + 1), head_end, floor_is_line_start, lines.tail_cut.clone())?;
    let owner = match found {
        Some((owner, anchor)) => {
            tail.owner_anchor = Some(anchor);
            owner
        }
        None => {
            let hit = owner_in_buf(&lines.head);
            tail.owner_anchor = hit.as_ref().map(|h| h.anchor(0));
            hit.and_then(|h| h.owner)
        }
    };
    Ok((OwnerCache { owner, tail, head_fp_len, head_fp }, bytes))
}

/// Owner update for a transcript whose stamp moved during an activity poll.
/// Returns `(owner_update, tail_check)` where `owner_update` is `None` when the file only grew
/// (verified by `previous_tail`'s pre-`checked_end` hash and cached owner record anchor) and no
/// newer `session-owner` record appeared after the anchor, or `Some(owner)` with the new
/// `owner_uuid`.
fn activity_owner_update(
    f: &mut File,
    len: u64,
    lines: &Lines,
    same_file_grew: bool,
    previous_tail: Option<TailCheck>,
) -> std::io::Result<(Option<Option<String>>, TailCheck)> {
    let mut tail = lines.tail_check;
    if lines.whole {
        let hit = owner_in_buf(&lines.head);
        tail.owner_anchor = hit.as_ref().map(|h| h.anchor(0));
        return Ok((Some(hit.and_then(|h| h.owner)), tail));
    }
    let tail_start = len.saturating_sub(lines.tail.len() as u64);
    if let Some(hit) = owner_in_buf(&lines.tail) {
        tail.owner_anchor = Some(hit.anchor(tail_start));
        return Ok((Some(hit.owner), tail));
    }
    if same_file_grew
        && let Some(prev) = previous_tail
        && let Some(anchor) = prev.owner_anchor
        && tail_matches(f, len, lines, prev)?
        && anchor_matches(f, len, anchor)?
    {
        let floor = anchor.offset;
        if !lines.tail.is_empty() && floor >= tail_start {
            tail.owner_anchor = prev.owner_anchor;
            return Ok((None, tail));
        }
        let (found, _) = scan_owner_backwards(f, len.saturating_sub(CHUNK + 1), floor, true, lines.tail_cut.clone())?;
        return Ok(match found {
            Some((owner, anchor)) => {
                tail.owner_anchor = Some(anchor);
                if Some(anchor) == prev.owner_anchor { (None, tail) } else { (Some(owner), tail) }
            }
            None => {
                tail.owner_anchor = prev.owner_anchor;
                (None, tail)
            }
        });
    }
    let (found, _) = scan_owner_backwards(f, len.saturating_sub(CHUNK + 1), 0, true, lines.tail_cut.clone())?;
    let owner = match found {
        Some((owner, anchor)) => {
            tail.owner_anchor = Some(anchor);
            owner
        }
        None => None,
    };
    Ok((Some(owner), tail))
}

/// The JSON files two folder levels under `<desktop_dir>/claude-code-sessions` (account, organisation).
pub(crate) fn desktop_record_files(desktop_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|rd| rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    for account in subdirs(&desktop_dir.join("claude-code-sessions")) {
        for org in subdirs(&account) {
            let Ok(rd) = std::fs::read_dir(&org) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) == Some("json") && e.file_type().is_ok_and(|t| t.is_file()) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Adds `dir` to `seen` by its canonical path; false when it was there already or does not exist.
pub(crate) fn first_visit(seen: &mut HashSet<PathBuf>, dir: &Path) -> bool {
    match std::fs::canonicalize(dir) {
        Ok(c) => seen.insert(c),
        Err(_) => false,
    }
}

/// Every session of every account, newest first. Reads each account's `<cli_dir>/projects` (a folder
/// reached twice through a link counts once: sessions are unique by id, and paths are compared after
/// `canonicalize`) and each account's desktop records. Skips `subagents` folders and files that hold
/// no session lines. A desktop record's `priorCliSessionIds` are not sessions of their own: they are
/// left out when the record's current `cliSessionId` has a transcript. Never fails.
pub fn scan(roots: &Roots, config: &Config) -> Vec<Session> {
    ScanCache::default().scan(roots, config)
}

/// Like [`scan`], skipping `session-owner` discovery: used by Import, which runs on the window
/// thread and never launches the imported transcripts directly.
pub(crate) fn scan_without_owners(roots: &Roots, config: &Config) -> Vec<Session> {
    ScanCache::default().scan_with_owners(roots, config, false)
}

fn scan_cached(
    roots: &Roots,
    config: &Config,
    cached: &mut ScanCache,
    next: &mut ScanCache,
    read_owners: bool,
) -> Vec<Session> {
    let _ = roots;
    let mut found: HashMap<String, (Session, TitleFrom)> = HashMap::new();
    let mut paths_by_id: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut seen = HashSet::new();
    for account in &config.accounts {
        let projects = account.cli_dir.join("projects");
        if !first_visit(&mut seen, &projects) {
            continue;
        }
        let folders = match std::fs::read_dir(&projects) {
            Ok(folders) => folders,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    next.mark_partial();
                }
                continue;
            }
        };
        for folder in folders {
            let Ok(folder) = folder else {
                next.mark_partial();
                continue;
            };
            if folder.file_name() == "subagents" || crate::naming::is_private_project(&folder.file_name()) {
                continue;
            }
            match std::fs::metadata(folder.path()) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => continue,
                Err(_) => {
                    next.mark_partial();
                    continue;
                }
            }
            let Ok(files) = std::fs::read_dir(folder.path()) else {
                next.mark_partial();
                continue;
            };
            for file in files {
                let Ok(file) = file else {
                    next.mark_partial();
                    continue;
                };
                let index_transcript = match file.file_type() {
                    Ok(t) if t.is_file() => true,
                    Ok(t) if t.is_symlink() => match std::fs::metadata(file.path()) {
                        Ok(m) if m.is_file() => false,
                        Ok(_) => continue,
                        Err(_) => {
                            next.mark_partial();
                            continue;
                        }
                    },
                    Ok(_) => continue,
                    Err(_) => {
                        next.mark_partial();
                        continue;
                    }
                };
                let path = file.path();
                if let Some(stem_id) = transcript_id(&path) {
                    paths_by_id.entry(stem_id.to_ascii_lowercase()).or_default().push(path.clone());
                }
                if !index_transcript {
                    continue;
                }
                let Some((s, from)) = cached.transcript(path, next, read_owners) else { continue };
                if crate::naming::is_private_folder(&s.cwd) {
                    continue;
                }
                match found.get(&s.id) {
                    Some((old, _)) if old.last_active_ms >= s.last_active_ms => {}
                    _ => {
                        found.insert(s.id.clone(), (s, from));
                    }
                }
            }
        }
    }
    // The desktop records, oldest activity first so that a newer record of the same transcript wins.
    let mut records: Vec<(String, Value)> = Vec::new();
    let mut seen_desktop = HashSet::new();
    for account in &config.accounts {
        if !first_visit(&mut seen_desktop, &account.desktop_dir) {
            continue;
        }
        for path in desktop_record_files(&account.desktop_dir) {
            if let Some(v) = cached.desktop(path, next) {
                records.push((account.slug.clone(), v));
            }
        }
    }
    records.sort_by_key(|(_, v)| v.get("lastActivityAt").and_then(Value::as_u64).unwrap_or(0));
    let current: HashSet<String> =
        records.iter().filter_map(|(_, v)| str_field(v, "cliSessionId")).map(str::to_string).collect();
    let mut prior_ids: HashSet<String> = HashSet::new();
    for (slug, v) in &records {
        let cli_id = str_field(v, "cliSessionId").unwrap_or_default();
        let Some((s, from)) = found.get_mut(cli_id) else { continue };
        s.desktop_id = str_field(v, "sessionId").map(str::to_string);
        s.desktop_account = Some(slug.clone());
        s.archived = flag(v, "isArchived");
        if let Some(at) = v.get("lastActivityAt").and_then(Value::as_u64) {
            s.last_active_ms = s.last_active_ms.max(at);
        }
        if let Some(title) = str_field(v, "title").map(|t| squeeze(t, 200)).filter(|t| !t.is_empty())
            && *from <= TitleFrom::Desktop
        {
            s.title = title;
            *from = TitleFrom::Desktop;
        }
        if s.cwd.as_os_str().is_empty()
            && let Some(cwd) = str_field(v, "cwd")
        {
            s.cwd = PathBuf::from(cwd);
        }
        if let Some(prior) = v.get("priorCliSessionIds").and_then(Value::as_array) {
            prior_ids.extend(prior.iter().filter_map(Value::as_str).filter(|p| *p != cli_id).map(str::to_string));
        }
    }
    for id in prior_ids.difference(&current) {
        found.remove(id);
    }

    // Native agent sessions stored under `<settings>/native/<folder>/<session>.jsonl`.
    // Skipped for `scan_without_owners` (used only for Claude account Import).
    if read_owners {
        let native_base = roots.config_file().with_file_name("native");
        match std::fs::symlink_metadata(&native_base) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => next.mark_partial(),
            Ok(_) => match std::fs::read_dir(&native_base) {
                Err(_) => next.mark_partial(),
                Ok(dirs) => {
                    for dir in dirs {
                        let Ok(dir) = dir else {
                            next.mark_partial();
                            continue;
                        };
                        let Ok(ft) = dir.file_type() else {
                            next.mark_partial();
                            continue;
                        };
                        if !ft.is_dir() || ft.is_symlink() {
                            continue;
                        }
                        let Ok(files) = std::fs::read_dir(dir.path()) else {
                            next.mark_partial();
                            continue;
                        };
                        for file in files {
                            let Ok(file) = file else {
                                next.mark_partial();
                                continue;
                            };
                            let Ok(ft) = file.file_type() else {
                                next.mark_partial();
                                continue;
                            };
                            if !ft.is_file() || ft.is_symlink() {
                                continue;
                            }
                            let path = file.path();
                            if !path.extension().is_some_and(|e| e == "jsonl") {
                                continue;
                            }
                            if let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                                && crate::native_lock::valid_native_id(stem)
                            {
                                paths_by_id.entry(stem.to_ascii_lowercase()).or_default().push(path.clone());
                            }
                            let Some((mut s, from)) = cached.transcript(path, next, false) else { continue };
                            if s.cwd.as_os_str().is_empty()
                                || !crate::native_lock::valid_native_id(&s.id)
                                || crate::naming::is_private_folder(&s.cwd)
                            {
                                continue;
                            }
                            s.kind = SessionKind::Native;
                            s.worker = false;
                            s.archived = false;
                            s.owner_uuid = None;
                            found.entry(s.id.clone()).or_insert((s, from));
                        }
                    }
                }
            },
        }
    }
    next.set_ambiguous_ids(collect_ambiguous(paths_by_id));

    let mut sessions: Vec<Session> =
        found.into_values().map(|(s, _)| s).filter(|s| !crate::naming::is_private_folder(&s.cwd)).collect();
    sessions.sort_by(|a, b| b.last_active_ms.cmp(&a.last_active_ms).then_with(|| a.id.cmp(&b.id)));
    sessions
}

/// Lowercase session ids that map to more than one distinct physical transcript file across
/// `paths_by_id`. When `canonicalize` fails on a candidate, it is treated as distinct (fail-closed).
fn collect_ambiguous(paths_by_id: HashMap<String, Vec<PathBuf>>) -> HashSet<String> {
    let mut ambiguous = HashSet::new();
    for (id, paths) in paths_by_id {
        if paths.len() <= 1 {
            continue;
        }
        let mut physical = HashSet::new();
        let mut uncertain = false;
        for path in paths {
            match std::fs::canonicalize(&path) {
                Ok(real) => {
                    physical.insert(real);
                }
                Err(_) => {
                    uncertain = true;
                }
            }
        }
        if uncertain || physical.len() > 1 {
            ambiguous.insert(id);
        }
    }
    ambiguous
}

/// Scans `<settings>/native/<folder>/*.jsonl` and returns all lowercase native session ids that
/// exist at more than one distinct physical transcript path, together with a `partial` flag when
/// any existing native folder could not be read.
pub fn ambiguous_native_ids(roots: &Roots) -> (HashSet<String>, bool) {
    let mut paths_by_id: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut partial = false;
    let native_base = roots.config_file().with_file_name("native");
    match std::fs::symlink_metadata(&native_base) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (HashSet::new(), false),
        Err(_) => return (HashSet::new(), true),
        Ok(_) => {}
    }
    let Ok(dirs) = std::fs::read_dir(&native_base) else {
        return (HashSet::new(), true);
    };
    for dir in dirs {
        let Ok(dir) = dir else {
            partial = true;
            continue;
        };
        let Ok(ft) = dir.file_type() else {
            partial = true;
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(dir.path()) else {
            partial = true;
            continue;
        };
        for file in files {
            let Ok(file) = file else {
                partial = true;
                continue;
            };
            let Ok(ft) = file.file_type() else {
                partial = true;
                continue;
            };
            if !ft.is_file() || ft.is_symlink() {
                continue;
            }
            let path = file.path();
            if !path.extension().is_some_and(|e| e == "jsonl") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && crate::native_lock::valid_native_id(stem)
            {
                paths_by_id.entry(stem.to_ascii_lowercase()).or_default().push(path);
            }
        }
    }
    (collect_ambiguous(paths_by_id), partial)
}

/// Scans every account's `projects` folder (deduplicating shared links) and returns all lowercase
/// session ids that exist at more than one distinct physical transcript path, together with a
/// `partial` flag when any existing folder could not be read.
pub fn ambiguous_transcript_ids(config: &Config) -> (HashSet<String>, bool) {
    let mut paths_by_id: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut seen = HashSet::new();
    let mut partial = false;
    for account in &config.accounts {
        let projects = account.cli_dir.join("projects");
        match std::fs::symlink_metadata(&projects) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                partial = true;
                continue;
            }
            Ok(_) => {}
        }
        let Ok(canonical) = std::fs::canonicalize(&projects) else {
            partial = true;
            continue;
        };
        if !seen.insert(canonical) {
            continue;
        }
        let Ok(folders) = std::fs::read_dir(&projects) else {
            partial = true;
            continue;
        };
        for folder in folders {
            let Ok(folder) = folder else {
                partial = true;
                continue;
            };
            if folder.file_name() == "subagents" || crate::naming::is_private_project(&folder.file_name()) {
                continue;
            }
            match std::fs::metadata(folder.path()) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => continue,
                Err(_) => {
                    partial = true;
                    continue;
                }
            }
            let Ok(files) = std::fs::read_dir(folder.path()) else {
                partial = true;
                continue;
            };
            for file in files {
                let Ok(file) = file else {
                    partial = true;
                    continue;
                };
                match file.file_type() {
                    Ok(t) if t.is_file() => {}
                    Ok(t) if t.is_symlink() => match std::fs::metadata(file.path()) {
                        Ok(m) if m.is_file() => {}
                        Ok(_) => continue,
                        Err(_) => {
                            partial = true;
                            continue;
                        }
                    },
                    Ok(_) => continue,
                    Err(_) => {
                        partial = true;
                        continue;
                    }
                }
                let path = file.path();
                if let Some(stem_id) = transcript_id(&path) {
                    paths_by_id.entry(stem_id.to_ascii_lowercase()).or_default().push(path);
                }
            }
        }
    }
    (collect_ambiguous(paths_by_id), partial)
}

/// One transcript read alone (head and tail only, see `docs/DESIGN.md`), without desktop records.
/// `None` when the file is not a session's transcript.
pub fn read_transcript(file: &Path) -> Option<Session> {
    cache::read_transcript_entry(file).map(|(s, _)| s)
}

/// The sessions of one working folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// The folder. Empty for sessions that named none.
    pub cwd: PathBuf,
    /// The folder's last component, for a heading; `"(no folder)"` when empty.
    pub name: String,
    /// Indices into the slice that was grouped, newest first.
    pub sessions: Vec<usize>,
}

/// The agent the session runs as: Claude Code's own `agent-setting` record (`--agent <name>`,
/// last one wins). The transcript is read backwards from its end, a chunk at a time and at most
/// [`AGENT_SCAN`] bytes, so the newest record wins and an older one from the head never stands in
/// for a later change; `None` when none was found within that, for a plain session, or for a name
/// Switch would not pass.
pub fn agent_setting(file: &Path) -> Option<String> {
    let mut f = File::open(file).ok()?;
    let len = f.metadata().ok()?.len();
    let lock = || AGENT_KNOWN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Read before, and only grown since: only the new end is read (a record there is newer), the
    // last line read before again in case it was still being written (review M4: a 64 MiB read
    // each time the handover dialog opened, on the window's thread). The lock is not held while
    // the file is read.
    let earlier = lock().get(file).cloned();
    let floor = match &earlier {
        Some((at, found)) if *at == len => return found.clone(),
        Some((at, _)) if *at < len => at.saturating_sub(CHUNK),
        _ => 0,
    };
    // A read that failed is not remembered: the next call reads again.
    let found = match scan_agent(&mut f, len, floor).ok()? {
        Some(found) => found,
        None if floor > 0 => earlier.and_then(|(_, found)| found),
        None => None,
    };
    let mut known = lock();
    if known.len() >= AGENT_KNOWN_MAX {
        known.clear();
    }
    known.insert(file.to_owned(), (len, found.clone()));
    found
}

/// What [`agent_setting`] found per transcript, at the length it read: a transcript only grows,
/// so the next call reads only what was added.
type AgentKnown = HashMap<PathBuf, (u64, Option<String>)>;
static AGENT_KNOWN: std::sync::LazyLock<std::sync::Mutex<AgentKnown>> = std::sync::LazyLock::new(Default::default);
const AGENT_KNOWN_MAX: usize = 256;

/// The newest `agent-setting` record between `floor` and `len`, within [`AGENT_SCAN`] of the end:
/// `Some` with its usable name (or `None` for a name Switch would not pass), `None` when there is
/// no record there; an error when the file could not be read.
fn scan_agent(f: &mut File, len: u64, floor: u64) -> std::io::Result<Option<Option<String>>> {
    let mut end = len;
    // Bytes of a line cut at the start of the chunk read last, carried into the next one back.
    let mut carry: Vec<u8> = Vec::new();
    while end > floor && len - end < AGENT_SCAN {
        let start = end.saturating_sub(CHUNK).max(floor);
        let mut buf = vec![0; (end - start) as usize];
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut buf)?;
        buf.extend_from_slice(&carry);
        let (first, whole) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) if start > 0 => (buf[..i].to_vec(), &buf[i + 1..]),
            _ => (Vec::new(), &buf[..]),
        };
        let found = whole
            .rsplit(|&b| b == b'\n')
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
            .filter(|line| contains(line, b"\"agent-setting\""))
            .filter_map(parse)
            .find(|v| str_field(v, "type") == Some("agent-setting"));
        if let Some(v) = found {
            return Ok(Some(
                str_field(&v, "agentSetting")
                    .map(str::to_owned)
                    .filter(|name| crate::launch::session_agent_args(name).is_ok()),
            ));
        }
        carry = first;
        end = start;
    }
    Ok(None)
}

/// How far back from a transcript's end [`agent_setting`] looks.
const AGENT_SCAN: u64 = 64 * 1024 * 1024;

/// The key two folders are compared by: lower case, no trailing separator.
pub fn folder_key(cwd: &Path) -> String {
    let s = cwd.to_string_lossy().to_lowercase().replace('/', "\\");
    let trimmed = s.trim_end_matches('\\');
    if trimmed.is_empty() && !s.is_empty() { s } else { trimmed.to_string() }
}

/// A folder's last component, for a heading.
pub fn folder_name(cwd: &Path) -> String {
    if cwd.as_os_str().is_empty() {
        return "(no folder)".into();
    }
    let s = cwd.to_string_lossy();
    let trimmed = s.trim_end_matches(['\\', '/']);
    match trimmed.rsplit(['\\', '/']).next() {
        Some(last) if !last.is_empty() => last.to_string(),
        _ => s.into_owned(),
    }
}

/// Groups sessions by working folder (compared without regard to case or a trailing separator).
/// Groups are ordered by their newest session, newest first.
pub fn group_by_folder(sessions: &[Session]) -> Vec<Group> {
    let mut order: Vec<usize> = (0..sessions.len()).collect();
    order.sort_by(|&a, &b| sessions[b].last_active_ms.cmp(&sessions[a].last_active_ms).then(a.cmp(&b)));
    let mut groups: Vec<Group> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for i in order {
        let cwd = &sessions[i].cwd;
        let g = *by_key.entry(folder_key(cwd)).or_insert_with(|| {
            groups.push(Group { cwd: cwd.clone(), name: folder_name(cwd), sessions: Vec::new() });
            groups.len() - 1
        });
        groups[g].sessions.push(i);
    }
    groups
}

/// One piece of a conversation, for a preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewLine {
    /// True for what the user wrote, false for the assistant's text.
    pub from_user: bool,
    /// The text, with runs of white space as one space, cut to 400 characters.
    pub text: String,
}

/// The last `max` user prompts and assistant texts of a transcript, oldest first, read from the
/// file's tail only. Tool calls, tool results, meta lines, sidechains and prompts that start with
/// `<` are left out. Empty when nothing can be read.
pub fn preview(file: &Path, max: usize) -> Vec<PreviewLine> {
    if max == 0 {
        return Vec::new();
    }
    let Some(lines) = Lines::read(file, 0) else { return Vec::new() };
    let mut out = Vec::new();
    for line in lines.iter().rev() {
        if out.len() >= max {
            break;
        }
        if !contains(line, b"\"user\"") && !contains(line, b"\"assistant\"") {
            continue;
        }
        let Some(v) = parse(line) else { continue };
        if flag(&v, "isSidechain") || flag(&v, "isMeta") || flag(&v, "isCompactSummary") {
            continue;
        }
        let from_user = match str_field(&v, "type") {
            Some("user") => true,
            Some("assistant") => false,
            _ => continue,
        };
        let parts = texts(&v);
        if from_user && parts.iter().any(|t| t.trim_start().starts_with('<')) {
            continue;
        }
        let text = squeeze(&parts.join(" "), 400);
        if !text.is_empty() {
            out.push(PreviewLine { from_user, text });
        }
    }
    out.reverse();
    out
}

#[cfg(test)]
#[path = "sessions/tests.rs"]
mod tests;
