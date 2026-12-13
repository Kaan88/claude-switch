//! "Clean up duplicates…": sessions whose every turn another session also holds.
//!
//! Copies still collect (Open a copy, forks, `--fork-session`, account copies from before
//! `account_copy`). A session is read as the ordered list of its `user` and `assistant`
//! records, each by its content (its role and `message.content`, never its uuid, which a copy
//! changes). Two kinds are found:
//!
//! - **Copy:** session A begins with the same record as session B, is strictly shorter, and its
//!   records appear in B in the same order (a subsequence, counting repeats). Two sessions of
//!   equal length are not copies of each other, whichever changed later. Two sessions that went
//!   on separately from one handover note hold turns the other lacks, so neither is one.
//! - **Handed over:** the opening user message of session N is a handover note that names
//!   session O (`## Source session` with `ID: O`, or `"Read the handover file at …"` for a saved
//!   file named after O in Switch's `handover` folder), and O has no turn after that message.
//!   A note pasted into a later turn of an unrelated chat never counts.
//!
//! A running session, a transcript changed in the last [`QUIET_MS`], a transcript larger than
//! [`MAX_TRANSCRIPT`], or one that cannot be read whole without changing is never listed. Callers
//! run [`scan`] / [`scan_cancel`] off the window's thread and check each row again with
//! [`still_holds`] when Delete is pressed.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// A transcript changed this recently may still be written to: it is left out.
pub const QUIET_MS: u64 = 15 * 60 * 1000;

/// A transcript larger than this is not read for the list: it is skipped and kept.
pub const MAX_TRANSCRIPT: u64 = 64 * 1024 * 1024;

/// What a listed session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Every turn of it appears in the holder in the same order, and the holder has more turns.
    Copy,
    /// A handover note opening the holder names it, and it has no turn after the note.
    HandedOver,
}

/// Identifies one transcript file by its owning account slug and path on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FileKey {
    pub account: String,
    pub file: PathBuf,
}

/// One session transcript handed to [`scan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub key: FileKey,
}

/// A file's identity, size and modification time, as the scan read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub bytes: u64,
    /// Milliseconds since 1970; 0 when unknown.
    pub modified_ms: u64,
    /// Exact handle stamp (filesystem identity, size and sub-millisecond mtime) for files read
    /// from disk; `None` for synthetic transcripts built in memory.
    exact: Option<crate::sessions::Stamp>,
}

impl Stamp {
    fn from_file(file: &File) -> Option<Self> {
        let exact = crate::sessions::Stamp::of_file(file)?;
        Some(Self { bytes: exact.size(), modified_ms: exact.modified_ms(), exact: Some(exact) })
    }

    /// A stamp for synthetic in-memory transcripts in tests.
    #[cfg(test)]
    pub(crate) fn synthetic(bytes: u64, modified_ms: u64) -> Self {
        Self { bytes, modified_ms, exact: None }
    }
}

/// The file's [`Stamp`] now; `None` when it is missing, a link, a folder, or cannot be opened.
pub fn stamp(file: &Path) -> Option<Stamp> {
    let meta = std::fs::symlink_metadata(file).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let opened = File::open(file).ok()?;
    Stamp::from_file(&opened)
}

/// A session that can go, and the session that holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    /// The duplicate's owning account and transcript path as scanned.
    pub key: FileKey,
    pub holder: String,
    /// The holder's owning account and transcript path as scanned.
    pub holder_key: FileKey,
    pub kind: Kind,
    /// The duplicate's file stamp at the scan ([`still_holds`]).
    pub stamp: Stamp,
    /// The holder's file stamp at the scan.
    pub holder_stamp: Stamp,
}

/// Why a listed session is kept when Delete is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Its size, modification time or file identity changed since the scan, or it cannot be read.
    Changed,
    /// It was changed in the last [`QUIET_MS`].
    Fresh,
    /// The longer session that holds it is gone, shrank, or was replaced since the scan.
    HolderMissing,
}

impl Kept {
    /// One clause for "… was kept: …".
    pub fn text(self) -> &'static str {
        match self {
            Kept::Changed => "it changed since the list was made. Scan again.",
            Kept::Fresh => "it was changed in the last 15 minutes. Scan again later.",
            Kept::HolderMissing => "the session that holds its turns is no longer there as scanned. Scan again.",
        }
    }
}

/// A handover note found in a transcript's opening prompt: the session it names and when it was
/// written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub original: String,
    pub at_ms: i64,
}

/// What the scan needs of one transcript.
#[derive(Clone, Debug, Default)]
pub struct Transcript {
    pub id: String,
    /// The owning account and file path as read.
    pub key: FileKey,
    /// The file's identity, size and modification time as read.
    pub stamp: Stamp,
    /// The `user` and `assistant` records, in file order, each as a hash of its content.
    pub turns: Vec<u64>,
    /// The newest timestamp of those records.
    pub last_turn_ms: Option<i64>,
    /// The handover note in its opening user message, when that is one.
    pub note: Option<Note>,
    /// True once the session's opening user prompt (or an assistant turn) has been seen.
    opening_seen: bool,
}

/// Reads one transcript whole, up to [`MAX_TRANSCRIPT`], refusing links, folders, oversized files,
/// read errors and files that change while being read. `None` keeps the session out of the list.
pub fn read(id: &str, key: FileKey) -> Option<Transcript> {
    read_within(id, key, MAX_TRANSCRIPT, || false)
}

/// [`read`] with a caller-supplied size limit (bytes) and cancellation check.
pub(crate) fn read_within(id: &str, key: FileKey, max: u64, cancelled: impl Fn() -> bool) -> Option<Transcript> {
    if cancelled() {
        return None;
    }
    let meta = std::fs::symlink_metadata(&key.file).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let f = File::open(&key.file).ok()?;
    let before = Stamp::from_file(&f)?;
    if before.bytes > max {
        return None;
    }
    let mut t = Transcript { id: id.to_owned(), key, stamp: before, ..Transcript::default() };
    let mut reader = BufReader::new((&f).take(max.saturating_add(1)));
    let mut line = Vec::new();
    let mut total = 0u64;
    loop {
        if cancelled() {
            return None;
        }
        line.clear();
        let n = reader.read_until(b'\n', &mut line).ok()?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max {
            return None;
        }
        // Cheap test first: progress and summary lines need no JSON parse.
        if !contains(&line, b"\"message\"") {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
        t.add(&v);
    }
    // Written to or replaced while it was read: discard rather than risk a partial view.
    let same_handle = Stamp::from_file(&f) == Some(before);
    let same_path = stamp(&t.key.file) == Some(before);
    (same_handle && same_path).then_some(t)
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

impl Transcript {
    /// Takes one record of the transcript; records other than `user` and `assistant` are skipped.
    pub fn add(&mut self, v: &Value) {
        let role = v["type"].as_str().unwrap_or("");
        if role != "user" && role != "assistant" {
            return;
        }
        let content = &v["message"]["content"];
        if content.is_null() {
            return;
        }
        let mut h = DefaultHasher::new();
        role.hash(&mut h);
        hash_value(content, &mut h);
        self.turns.push(h.finish());
        let at = v["timestamp"].as_str().and_then(crate::transcript::timestamp_ms);
        if let Some(at) = at {
            self.last_turn_ms = Some(self.last_turn_ms.map_or(at, |l| l.max(at)));
        }
        // Only the session's opening user message can be its handover note. Internal records
        // (`isMeta`, `/clear`, tool results) before the first human prompt are skipped; once a
        // real user message or an assistant turn is seen, no later message can count.
        if self.opening_seen {
            return;
        }
        if role == "assistant" {
            self.opening_seen = true;
            return;
        }
        if !crate::prompt_clean::main_user(v) {
            return;
        }
        let texts = prompt_texts(content);
        if texts.is_empty() {
            return;
        }
        self.opening_seen = true;
        if let (Some(original), Some(at_ms)) = (texts.iter().find_map(|t| note_text_names(t)), at) {
            self.note = Some(Note { original, at_ms });
        }
    }
}

/// Human-visible text blocks of a user message: runtime reminders and Switch's own over-notice
/// stripped, `<pasted_content>` unwrapped, and internal command/tool tags filtered out.
fn prompt_texts(content: &Value) -> Vec<String> {
    let raw: Vec<&str> = match content {
        Value::String(s) => vec![s.as_str()],
        Value::Array(blocks) => {
            blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect()
        }
        _ => return Vec::new(),
    };
    crate::prompt_clean::user_blocks(raw)
        .map(|block| match crate::transcript::unwrap_pastes(&block) {
            std::borrow::Cow::Borrowed(_) => block,
            std::borrow::Cow::Owned(unwrapped) => unwrapped,
        })
        .filter(|block| !block.trim().is_empty())
        .collect()
}

/// Hashes a JSON value with its objects' keys in sorted order, so that two copies written
/// with their keys in another order still match.
fn hash_value(v: &Value, h: &mut DefaultHasher) {
    match v {
        Value::Null => 0u8.hash(h),
        Value::Bool(b) => (1u8, b).hash(h),
        Value::Number(n) => (2u8, n.to_string()).hash(h),
        Value::String(s) => (3u8, s).hash(h),
        Value::Array(a) => {
            (4u8, a.len()).hash(h);
            for item in a {
                hash_value(item, h);
            }
        }
        Value::Object(o) => {
            (5u8, o.len()).hash(h);
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            for k in keys {
                k.hash(h);
                hash_value(&o[k], h);
            }
        }
    }
}

/// Whether `part` is an ordered subsequence of `whole` (counting repeats).
fn subsequence(part: &[u64], whole: &[u64]) -> bool {
    let mut rest = whole;
    for want in part {
        let Some(at) = rest.iter().position(|h| h == want) else { return false };
        rest = &rest[at + 1..];
    }
    true
}

/// The session a handover opening message names: either a `## Source session` section whose `ID:`
/// line gives the id, or Switch's file-based opening (`Read the handover file at "…"` for
/// `<id>-<20 digits>.md` in `claude-switch/handover`).
pub fn note_names(content: &Value) -> Option<String> {
    prompt_texts(content).into_iter().find_map(|t| note_text_names(&t))
}

/// [`note_names`] for one cleaned text block.
pub fn note_text_names(text: &str) -> Option<String> {
    if let Some(rest) = text.trim_start().strip_prefix("Read the handover file at \"") {
        let (raw_path, after) = rest.split_once('"')?;
        if !after.starts_with(" in full") {
            return None;
        }
        return saved_handover_names(raw_path);
    }
    let mut lines = text.lines().skip_while(|l| l.trim_end() != "## Source session").skip(1);
    lines.by_ref().take_while(|l| !l.starts_with("## ")).find_map(|l| {
        let id = l.strip_prefix("ID: ")?.trim();
        plain_id(id).then(|| id.to_owned())
    })
}

/// Whether `id` can name a session in a handover note.
fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The session a kept handover's file names (`compact::save`: `<id>-<20 digits>.md` in
/// `<appdata>/claude-switch/handover`), parsed across both Windows and Unix separators.
fn saved_handover_names(raw_path: &str) -> Option<String> {
    let parts: Vec<&str> = raw_path.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    let [.., app, folder, file] = parts.as_slice() else { return None };
    if !app.eq_ignore_ascii_case("claude-switch") || !folder.eq_ignore_ascii_case("handover") {
        return None;
    }
    let stem = file.strip_suffix(".md").or_else(|| file.strip_suffix(".MD"))?;
    let (id, time) = stem.rsplit_once('-')?;
    (time.len() == 20 && time.bytes().all(|b| b.is_ascii_digit()) && plain_id(id)).then(|| id.to_owned())
}

/// Whether `t` may be listed: not running, and not changed in the last [`QUIET_MS`].
fn quiet(t: &Transcript, running: &HashSet<String>, now_ms: u64) -> bool {
    t.stamp.modified_ms != 0
        && t.stamp.modified_ms.saturating_add(QUIET_MS) <= now_ms
        && !running.contains(&t.id.to_ascii_lowercase())
}

/// The sessions that can go, each with the session that holds it. `running` holds the running
/// sessions' ids in lower case. A session is listed once: as a copy if it is one, else as
/// handed over.
pub fn find(all: &[Transcript], running: &HashSet<String>, now_ms: u64) -> Vec<Found> {
    let mut by_first: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, t) in all.iter().enumerate() {
        if let Some(&first) = t.turns.first() {
            by_first.entry(first).or_default().push(i);
        }
    }
    // Longest holder first; break ties deterministically by earlier change, id, then file key.
    let rank = |i: usize| {
        let t = &all[i];
        (std::cmp::Reverse(t.turns.len()), t.stamp.modified_ms, t.id.as_str(), t.key.account.as_str())
    };
    let mut out = Vec::new();
    let mut listed = HashSet::new();
    for (a, t) in all.iter().enumerate() {
        let Some(first) = t.turns.first() else { continue };
        if !quiet(t, running, now_ms) {
            continue;
        }
        let holder = by_first[first]
            .iter()
            .copied()
            .filter(|&b| b != a && all[b].turns.len() > t.turns.len() && subsequence(&t.turns, &all[b].turns))
            .min_by(|&x, &y| rank(x).cmp(&rank(y)));
        if let Some(b) = holder {
            listed.insert(a);
            out.push(between(&all[a], &all[b], Kind::Copy));
        }
    }
    let mut by_id: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, t) in all.iter().enumerate() {
        by_id.entry(t.id.to_ascii_lowercase()).or_default().push(i);
    }
    let mut handed = HashSet::new();
    for n in all {
        let Some(note) = &n.note else { continue };
        let Some(matches) = by_id.get(&note.original.to_ascii_lowercase()) else { continue };
        // If two accounts each hold a separate file with this id, do not guess which was handed over.
        if matches.len() != 1 {
            continue;
        }
        let o = matches[0];
        let original = &all[o];
        if original.id.eq_ignore_ascii_case(&n.id) || listed.contains(&o) || !handed.insert(o) {
            continue;
        }
        let ended = original.last_turn_ms.is_some_and(|last| last <= note.at_ms);
        if ended && quiet(original, running, now_ms) {
            out.push(between(original, n, Kind::HandedOver));
        } else {
            handed.remove(&o);
        }
    }
    out
}

fn between(t: &Transcript, holder: &Transcript, kind: Kind) -> Found {
    Found {
        id: t.id.clone(),
        key: t.key.clone(),
        holder: holder.id.clone(),
        holder_key: holder.key.clone(),
        kind,
        stamp: t.stamp,
        holder_stamp: holder.stamp,
    }
}

/// Checks at Delete time that a scan finding still holds:
/// - the duplicate's file is still the exact same file (size, mtime and identity unchanged),
/// - it has not been touched in the last [`QUIET_MS`],
/// - the holder's transcript still exists (same file on disk, non-empty, not shrunk, not the
///   duplicate itself).
///
/// When in doubt, returns `Err` so the caller keeps the session.
pub fn still_holds(found: &Found, now_ms: u64) -> Result<(), Kept> {
    let Some(now) = stamp(&found.key.file) else {
        return Err(Kept::Changed);
    };
    if now != found.stamp {
        return Err(Kept::Changed);
    }
    if now.modified_ms == 0 || now.modified_ms.saturating_add(QUIET_MS) > now_ms {
        return Err(Kept::Fresh);
    }
    let Some(holder_now) = stamp(&found.holder_key.file) else {
        return Err(Kept::HolderMissing);
    };
    if holder_now.bytes == 0 || holder_now.bytes < found.holder_stamp.bytes {
        return Err(Kept::HolderMissing);
    }
    if let (Some(was), Some(is)) = (found.holder_stamp.exact, holder_now.exact)
        && was.identity().is_some()
        && is.identity().is_some()
        && was.identity() != is.identity()
    {
        return Err(Kept::HolderMissing);
    }
    let Ok(dup_real) = std::fs::canonicalize(&found.key.file) else {
        return Err(Kept::Changed);
    };
    let Ok(holder_real) = std::fs::canonicalize(&found.holder_key.file) else {
        return Err(Kept::HolderMissing);
    };
    if dup_real == holder_real {
        return Err(Kept::HolderMissing);
    }
    Ok(())
}

/// Reads every transcript within [`MAX_TRANSCRIPT`] and finds what can go.
pub fn scan(entries: &[Entry], running: &HashSet<String>, now_ms: u64) -> Vec<Found> {
    scan_cancel(entries, running, now_ms, || false).unwrap_or_default()
}

/// As [`scan`], stopping early and returning `None` when `cancelled()` turns true.
pub fn scan_cancel(
    entries: &[Entry],
    running: &HashSet<String>,
    now_ms: u64,
    cancelled: impl Fn() -> bool,
) -> Option<Vec<Found>> {
    let mut all = Vec::with_capacity(entries.len());
    for entry in entries {
        if cancelled() {
            return None;
        }
        if let Some(t) = read_within(&entry.id, entry.key.clone(), MAX_TRANSCRIPT, &cancelled) {
            all.push(t);
        }
    }
    if cancelled() {
        return None;
    }
    Some(find(&all, running, now_ms))
}

#[cfg(test)]
mod tests;
