//! "Clean up duplicates…": sessions whose every conversation record another surviving session
//! provably holds.
//!
//! Copies still collect (Open a copy, forks, `--fork-session`, account copies from before
//! `account_copy`). Every non-blank line of a transcript is parsed: only an explicit allow-list of
//! bookkeeping records may be ignored; every conversation-carrying record (`user`, `assistant`,
//! `attachment`, conversation/displayed `system` records including `away_summary`, `local_command`,
//! `stop_hook_summary`, `informational` and `task_notification`, and `queue-operation` enqueues)
//! is compared as a whole JSON record. Working folders and links between records are compared
//! separately using folder paths and a mapping of record UUIDs. Any malformed
//! line, unknown record type, oversized file, unreadable file, mid-read edit, ambiguous session id
//! across accounts, or sibling folder holding any file not byte-identical in the holder's folder
//! means **keep**.
//!
//! Two kinds are found:
//!
//! - **Copy:** session A begins with the same record as session B, is strictly shorter, and its
//!   records appear in B in the same order (a subsequence, counting repeats). Two sessions of
//!   equal length are never copies of each other.
//! - **Handed over (report-only):** the opening human message of session N is a handover note
//!   naming session O (`## Source session` with `ID: O`, or `"Read the handover file at …"` for a
//!   saved file named after O in Switch's `handover` folder), every conversation turn of O carries
//!   a usable timestamp, and O has no turn after that message. Because N holds only a summary,
//!   these rows are listed for information only and are never tickable or recyclable unless O also
//!   passes the full content-coverage check (in which case it is listed as a `Copy`).
//!
//! At Delete time, after the Recycle Bin preflight check and right before recycling, [`still_holds`]
//! re-reads the candidate's full content digest, the holder's scanned prefix digest, the 15-minute
//! quiet window, and the sibling folder match. Any sibling folder is snapshotted before the
//! transcript moves and re-checked with [`verify_folder_snapshot`] right before its own move.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use ring::digest::{Context, SHA256};

use crate::delete::is_reparse;

/// A transcript changed this recently may still be written to: it is left out.
pub const QUIET_MS: u64 = 15 * 60 * 1000;

/// A transcript (or sibling folder file) larger than this is skipped and kept.
pub const MAX_TRANSCRIPT: u64 = 64 * 1024 * 1024;

/// Top-level record fields that provably differ between a session copy/fork and the longer session
/// that holds its turns, carrying no conversation content of their own:
/// Every other field on a conversation-carrying record counts as content.
const PER_COPY_FIELDS: &[&str] = &[
    "sessionId", // The copy's own session UUID.
    "timestamp", // When the copy wrote or replayed the entry.
];

const RECORD_LINKS: [&str; 5] = [
    "parentUuid",              // The preceding record in the active branch.
    "logicalParentUuid",       // The parent across a compaction boundary.
    "sourceToolAssistantUUID", // The assistant record that produced a tool call.
    "leafUuid",                // The kept leaf of a rewind.
    "cutUuid",                 // The record cut off by a rewind.
];

/// Allow-listed bookkeeping record types that carry no conversation data and may be ignored.
/// Every other record type is either compared whole (less [`PER_COPY_FIELDS`]) or rejected as
/// unknown (keep).
const BOOKKEEPING: &[&str] = &[
    "progress",
    "summary",
    "ai-title",
    "agent-name",
    "cost-state",
    "data-flow-records",
    "data-flow-incomplete",
    "atis-latch",
    "session-owner",
    "mode",
    "permission-mode",
    "tools-used",
    "file-history-snapshot",
    "pr-link",
    "artifact-comment-monitor",
    "artifact-autoreact-ledger",
    "api-request",
    "api-request-blob",
    "api-request-shape",
    "derived-from",
    "relocated",
    "frame-link",
    "bridge-session",
];

/// Allow-listed `system` record subtypes that carry only timing/bookkeeping and are never shown.
const BOOKKEEPING_SYSTEM: &[&str] = &["turn_duration"];

/// Known `system` record subtypes that carry conversation or user-visible data (recaps, local
/// command output, hook errors, notices, compaction boundaries, task notifications, API errors)
/// and must be compared whole rather than skipped. Any other `system` subtype is unknown (keep).
const CONVERSATION_SYSTEM: &[&str] = &[
    "away_summary",
    "local_command",
    "stop_hook_summary",
    "informational",
    "compact_boundary",
    "microcompact_boundary",
    "task_notification",
    "api_error",
    "permission_retry",
];

/// What a listed session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Every conversation record of it appears in the holder in the same order, and the holder has more.
    Copy,
    /// Report-only: a handover note opening the holder names it, and every turn predates the note.
    HandedOver,
}

impl Kind {
    /// Only full content-covered copies may be recycled by "Clean up duplicates…".
    pub fn recyclable(self) -> bool {
        self == Kind::Copy
    }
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

/// Byte count and SHA-256 content digest of a scanned file (or scanned prefix for a holder).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Digest {
    pub bytes: u64,
    pub sha256: [u8; 32],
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
    /// Whole-file content digest of the candidate at scan time ([`still_holds`]).
    pub digest: Digest,
    /// Scanned-prefix content digest of the holder at scan time ([`still_holds`]).
    pub holder_digest: Digest,
}

/// Why a listed session is kept when Delete is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Listed for information only (e.g. a handover whose holder keeps a summary, not its turns).
    ReportOnly,
    /// Its bytes no longer match the scanned digest, or it cannot be read cleanly.
    Changed,
    /// It was changed in the last [`QUIET_MS`].
    Fresh,
    /// The longer session that holds it is gone, unreadable, or its scanned prefix changed.
    HolderMissing,
    /// Its sibling folder holds a file not present byte-identical in the holder's folder.
    FolderHasUniqueFiles,
}

impl Kept {
    /// One clause for "… was kept: …".
    pub fn text(self) -> &'static str {
        match self {
            Kept::ReportOnly => {
                "it is report-only because the other session holds a handover summary, not its turns. Delete it from the session list if you no longer need it."
            }
            Kept::Changed => "its contents changed since the list was made. Scan again.",
            Kept::Fresh => "it was changed in the last 15 minutes. Scan again later.",
            Kept::HolderMissing => {
                "the session that holds its turns is gone or changed since the list was made. Scan again."
            }
            Kept::FolderHasUniqueFiles => {
                "its own folder holds files not identical in the holder's folder. Scan again."
            }
        }
    }
}

/// A handover note found in a transcript's opening human message.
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
    /// The file's modification time, milliseconds since 1970; 0 when unknown.
    pub modified_ms: u64,
    /// Byte count and SHA-256 of the whole file as scanned.
    pub digest: Digest,
    /// Conversation, title and resume records in file order.
    turns: Vec<Record>,
    project: Option<Arc<str>>,
    folders: HashMap<String, Arc<str>>,
    uuids: HashSet<Arc<str>>,
    repeated_uuid: bool,
    /// The newest usable timestamp among its conversation records.
    pub last_turn_ms: Option<i64>,
    /// True if any conversation record lacked a usable timestamp (disqualifies `HandedOver`).
    pub has_undated_turn: bool,
    /// The handover note in its opening human message, when that is one.
    pub note: Option<Note>,
    /// True once the session's opening human message (or an assistant turn) has been seen.
    opening_seen: bool,
}

#[derive(Clone, Debug)]
struct Record {
    digest: [u8; 32],
    cwd: Option<Arc<str>>,
    uuid: Option<Arc<str>>,
    links: [Option<Box<str>>; RECORD_LINKS.len()],
}

/// Compares recorded project paths without probing drives, network shares, or symlinks.
fn project_folder(cwd: &str) -> Option<Arc<str>> {
    let path = Path::new(cwd);
    if !path.is_absolute() || path.components().any(|c| c == std::path::Component::ParentDir) {
        return None;
    }
    #[cfg(windows)]
    {
        // Components normalize separators and interior dots. Keep prefixes, including verbatim
        // paths, distinct. Windows' ordinal case comparison is applied by same_project.
        let normalized: PathBuf = path.components().collect();
        normalized.to_str().map(|s| Arc::from(s.replace('/', "\\")))
    }
    #[cfg(not(windows))]
    Some(Arc::from(cwd))
}

fn same_project(a: Option<&str>, b: Option<&str>) -> bool {
    if a == b {
        return true;
    }
    let (Some(a), Some(b)) = (a, b) else { return false };
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::CompareStringOrdinal;
        let a: Vec<u16> = a.encode_utf16().collect();
        let b: Vec<u16> = b.encode_utf16().collect();
        // SAFETY: both UTF-16 buffers are live and their explicit lengths fit in i32
        // (any record is bounded by MAX_TRANSCRIPT).
        unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) == 2 }
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn record_id<'a>(v: &'a Value, field: &str) -> Option<Option<&'a str>> {
    if v[field].is_null() { Some(None) } else { v[field].as_str().filter(|id| !id.is_empty()).map(Some) }
}

/// Reads one transcript whole, up to [`MAX_TRANSCRIPT`], refusing links, folders, oversized files,
/// read errors, malformed lines, unknown record types, and files that change while being read.
/// `None` keeps the session out of the list.
pub fn read(id: &str, key: FileKey) -> Option<Transcript> {
    read_within(id, key, MAX_TRANSCRIPT, || false)
}

/// [`read`] with a caller-supplied size limit (bytes) and cancellation check.
pub(crate) fn read_within(id: &str, key: FileKey, max: u64, cancelled: impl Fn() -> bool) -> Option<Transcript> {
    if cancelled() {
        return None;
    }
    let meta = std::fs::symlink_metadata(&key.file).ok()?;
    if !meta.is_file() || is_reparse(&meta) {
        return None;
    }
    let f = File::open(&key.file).ok()?;
    let before = crate::sessions::Stamp::of_file(&f)?;
    if before.size() > max {
        return None;
    }
    let mut t = Transcript { id: id.to_owned(), key, modified_ms: before.modified_ms(), ..Transcript::default() };
    let mut hasher = Context::new(&SHA256);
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
        hasher.update(&line);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { return None };
        if !v.is_object() || !t.add(&v) {
            return None;
        }
    }
    // Written to or replaced while it was read: discard rather than risk an inconsistent view.
    let same_handle = crate::sessions::Stamp::of_file(&f) == Some(before);
    let path_meta = std::fs::symlink_metadata(&t.key.file).ok()?;
    if !path_meta.is_file() || is_reparse(&path_meta) {
        return None;
    }
    let reopened = File::open(&t.key.file).ok()?;
    let same_path = crate::sessions::Stamp::of_file(&reopened) == Some(before);
    if !same_handle || !same_path || total != before.size() {
        return None;
    }
    t.digest = Digest { bytes: total, sha256: finish_sha256(hasher) };
    Some(t)
}

impl Transcript {
    /// Takes one parsed JSON object record of a transcript.
    ///
    /// Returns `true` if the record is allow-listed bookkeeping or a recognized conversation
    /// record, and `false` if it is malformed or of an unknown type (in which case callers keep
    /// the session).
    pub fn add(&mut self, v: &Value) -> bool {
        let Some(kind) = v.get("type").and_then(Value::as_str) else { return false };
        let Some(uuid) = record_id(v, "uuid") else { return false };
        let uuid = uuid.map(Arc::<str>::from);
        if let Some(uuid) = &uuid {
            self.repeated_uuid |= !self.uuids.insert(Arc::clone(uuid));
        }
        if is_bookkeeping(kind, v) {
            return true;
        }
        let metadata = matches!(kind, "custom-title" | "last-prompt" | "agent-setting");
        let recognized = match kind {
            "user" | "assistant" => !v["message"]["content"].is_null() || !v["toolUseResult"].is_null(),
            "attachment" => !v["attachment"].is_null(),
            "system" => v["subtype"].as_str().is_some_and(|s| CONVERSATION_SYSTEM.contains(&s)),
            "queue-operation" => v["operation"].as_str() == Some("enqueue"),
            _ => metadata,
        };
        if !recognized {
            return false;
        }
        let cwd = if v["cwd"].is_null() {
            None
        } else {
            let Some(raw) = v["cwd"].as_str() else { return false };
            let folder = match self.folders.get(raw) {
                Some(folder) => Arc::clone(folder),
                None => {
                    let Some(folder) = project_folder(raw) else { return false };
                    self.folders.insert(raw.to_owned(), Arc::clone(&folder));
                    folder
                }
            };
            self.project.get_or_insert_with(|| Arc::clone(&folder));
            Some(folder)
        };
        let mut links = [const { None }; RECORD_LINKS.len()];
        for (slot, field) in links.iter_mut().zip(RECORD_LINKS) {
            let Some(id) = record_id(v, field) else { return false };
            *slot = id.map(Box::from);
        }
        let mut h = Context::new(&SHA256);
        hash_record(v, &mut h);
        self.turns.push(Record { digest: finish_sha256(h), cwd, uuid, links });

        if metadata {
            return true;
        }

        let at = v["timestamp"].as_str().and_then(crate::transcript::timestamp_ms);
        if let Some(at) = at {
            self.last_turn_ms = Some(self.last_turn_ms.map_or(at, |l| l.max(at)));
        } else {
            self.has_undated_turn = true;
        }

        if !self.opening_seen {
            self.check_opening(kind, v, at);
        }
        true
    }

    /// Checks whether this record closes the session's opening slot (and if so, whether it is a
    /// handover note). Every human opener counts — including image-only or attachment-only user
    /// messages and queued human attachment prompts — as does an assistant turn.
    fn check_opening(&mut self, kind: &str, v: &Value, at: Option<i64>) {
        match kind {
            "assistant" => self.opening_seen = true,
            "user" => {
                if !crate::prompt_clean::main_user(v) {
                    return;
                }
                let content = &v["message"]["content"];
                let texts = prompt_texts(content);
                if texts.is_empty() && !has_human_attachment_block(content) {
                    return;
                }
                self.opening_seen = true;
                if let (Some(original), Some(at_ms)) = (texts.iter().find_map(|t| note_text_names(t)), at) {
                    self.note = Some(Note { original, at_ms });
                }
            }
            "attachment" => {
                let prompt = crate::prompt_clean::queued_human(v).or_else(|| {
                    let att = &v["attachment"];
                    let not_system_origin = att["origin"].is_null() || att["origin"]["kind"] == "human";
                    (att["type"] == "queued_command"
                        && att["commandMode"] == "prompt"
                        && not_system_origin
                        && !crate::prompt_clean::incoming_origin(v)
                        && ["isMeta", "isSidechain", "isCompactSummary", "isApiErrorMessage"]
                            .iter()
                            .all(|k| v[*k] != true))
                    .then(|| &att["prompt"])
                });
                let Some(prompt) = prompt else { return };
                let texts = prompt_texts(prompt);
                if texts.is_empty() && !has_human_attachment_block(prompt) {
                    return;
                }
                self.opening_seen = true;
                if let (Some(original), Some(at_ms)) = (texts.iter().find_map(|t| note_text_names(t)), at) {
                    self.note = Some(Note { original, at_ms });
                }
            }
            _ => {}
        }
    }
}

fn is_bookkeeping(kind: &str, v: &Value) -> bool {
    match kind {
        "system" => v["subtype"].as_str().is_some_and(|s| BOOKKEEPING_SYSTEM.contains(&s)),
        "queue-operation" => matches!(v["operation"].as_str(), Some("remove" | "dequeue" | "popAll")),
        _ => BOOKKEEPING.contains(&kind),
    }
}

/// True when a user message's `content` holds a non-text human attachment block (e.g. an image or
/// document) and is not a `tool_result` wrapper.
fn has_human_attachment_block(content: &Value) -> bool {
    let Some(blocks) = content.as_array() else { return false };
    let is_tool_result = blocks.iter().any(|b| b["type"] == "tool_result");
    !is_tool_result && blocks.iter().any(|b| b["type"].as_str().is_some_and(|t| t != "text"))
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

fn finish_sha256(context: Context) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes.copy_from_slice(context.finish().as_ref());
    bytes
}

fn hash_str(h: &mut Context, s: &str) {
    h.update(&(s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

/// Hashes the record, excluding copy-specific fields and fields compared by the matcher.
fn hash_record(v: &Value, h: &mut Context) {
    let Value::Object(o) = v else {
        hash_value(v, h);
        return;
    };
    let mut keys: Vec<&String> = o
        .keys()
        .filter(|k| {
            let key = k.as_str();
            !PER_COPY_FIELDS.contains(&key) && !RECORD_LINKS.contains(&key) && !matches!(key, "cwd" | "uuid")
        })
        .collect();
    keys.sort();
    h.update(&[5]);
    h.update(&(keys.len() as u64).to_le_bytes());
    for k in keys {
        hash_str(h, k);
        hash_value(&o[k], h);
    }
}

/// Hashes a JSON value with its objects' keys in sorted order, so two copies written with keys in
/// another order still match.
fn hash_value(v: &Value, h: &mut Context) {
    match v {
        Value::Null => h.update(&[0]),
        Value::Bool(b) => h.update(&[1, u8::from(*b)]),
        Value::Number(n) => {
            h.update(&[2]);
            hash_str(h, &n.to_string());
        }
        Value::String(s) => {
            h.update(&[3]);
            hash_str(h, s);
        }
        Value::Array(a) => {
            h.update(&[4]);
            h.update(&(a.len() as u64).to_le_bytes());
            for item in a {
                hash_value(item, h);
            }
        }
        Value::Object(o) => {
            h.update(&[5]);
            h.update(&(o.len() as u64).to_le_bytes());
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            for k in keys {
                hash_str(h, k);
                hash_value(&o[k], h);
            }
        }
    }
}

/// Matches in file order and translates each edge through its already matched target. Duplicate
/// UUIDs and edges to records we cannot map (such as dangling or forward links) leave the copy kept.
fn subsequence(part: &Transcript, whole: &Transcript) -> bool {
    if part.project.is_none()
        || !same_project(part.project.as_deref(), whole.project.as_deref())
        || part.repeated_uuid
        || whole.repeated_uuid
    {
        return false;
    }
    let mut mapping: HashMap<&str, &str> = HashMap::new();
    let mut rest = whole.turns.iter();
    for (index, want) in part.turns.iter().enumerate() {
        let matches = |have: &Record| {
            want.digest == have.digest
                && same_project(want.cwd.as_deref(), have.cwd.as_deref())
                && want.uuid.is_some() == have.uuid.is_some()
                && want.links.iter().zip(&have.links).all(|(from, to)| match (from.as_deref(), to.as_deref()) {
                    (None, None) => true,
                    (Some(from), Some(to)) => mapping.get(from).copied() == Some(to),
                    _ => false,
                })
        };
        // The first content record must match the actual start, including project and links.
        let have = if index == 0 { rest.next().filter(|have| matches(have)) } else { rest.find(|have| matches(have)) };
        let Some(have) = have else { return false };
        if let (Some(from), Some(to)) = (want.uuid.as_deref(), have.uuid.as_deref()) {
            mapping.insert(from, to);
        }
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

/// Whether `t` may be listed: not running, not ambiguous, and not changed in the last [`QUIET_MS`].
fn quiet(t: &Transcript, running: &HashSet<String>, ambiguous: &HashSet<String>, now_ms: u64) -> bool {
    let id = t.id.to_ascii_lowercase();
    t.modified_ms != 0
        && t.modified_ms.saturating_add(QUIET_MS) <= now_ms
        && !running.contains(&id)
        && !ambiguous.contains(&id)
}

/// The sessions that can go, each with the session that holds it. `running` holds the running
/// sessions' ids in lower case. A session is listed once: as a copy if it is one, else as
/// handed over.
pub fn find(all: &[Transcript], running: &HashSet<String>, now_ms: u64) -> Vec<Found> {
    find_with_ambiguous(all, running, &HashSet::new(), now_ms)
}

/// As [`find`], additionally treating every lowercase session id in `ambiguous` (ids that exist at
/// more than one distinct physical path across accounts) as "keep".
pub fn find_with_ambiguous(
    all: &[Transcript],
    running: &HashSet<String>,
    ambiguous: &HashSet<String>,
    now_ms: u64,
) -> Vec<Found> {
    let mut by_id: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, t) in all.iter().enumerate() {
        by_id.entry(t.id.to_ascii_lowercase()).or_default().push(i);
    }
    let mut all_ambiguous = ambiguous.clone();
    for (id, indices) in &by_id {
        if indices.len() > 1 {
            all_ambiguous.insert(id.clone());
        }
    }

    let mut by_first: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
    for (i, t) in all.iter().enumerate() {
        if let Some(first) = t.turns.first() {
            by_first.entry(first.digest).or_default().push(i);
        }
    }
    // Longest holder first; break ties deterministically by earlier change, id, then account.
    let rank = |i: usize| {
        let t = &all[i];
        (std::cmp::Reverse(t.turns.len()), t.modified_ms, t.id.as_str(), t.key.account.as_str())
    };
    let mut out = Vec::new();
    let mut listed = HashSet::new();
    for (a, t) in all.iter().enumerate() {
        let Some(first) = t.turns.first() else { continue };
        if !quiet(t, running, &all_ambiguous, now_ms) {
            continue;
        }
        let holder = by_first[&first.digest]
            .iter()
            .copied()
            .filter(|&b| b != a && all[b].turns.len() > t.turns.len() && subsequence(t, &all[b]))
            .min_by(|&x, &y| rank(x).cmp(&rank(y)));
        if let Some(b) = holder {
            listed.insert(a);
            out.push(between(&all[a], &all[b], Kind::Copy));
        }
    }

    let mut handed = HashSet::new();
    for n in all {
        let Some(note) = &n.note else { continue };
        let original_key = note.original.to_ascii_lowercase();
        if all_ambiguous.contains(&original_key) {
            continue;
        }
        let Some(matches) = by_id.get(&original_key) else { continue };
        if matches.len() != 1 {
            continue;
        }
        let o = matches[0];
        let original = &all[o];
        if original.id.eq_ignore_ascii_case(&n.id) || listed.contains(&o) || !handed.insert(o) {
            continue;
        }
        // Every conversation turn in the original must have a usable timestamp <= the note time.
        let ended = !original.has_undated_turn
            && !original.turns.is_empty()
            && original.last_turn_ms.is_some_and(|last| last <= note.at_ms);
        if ended && quiet(original, running, &all_ambiguous, now_ms) {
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
        digest: t.digest,
        holder_digest: holder.digest,
    }
}

fn sibling_folder(transcript: &Path) -> Option<PathBuf> {
    let stem = transcript.file_stem()?;
    if stem.is_empty() {
        return None;
    }
    Some(transcript.parent()?.join(stem))
}

/// Content and filesystem-identity snapshot of a sibling `<id>/` folder taken before the
/// transcript moves, so [`verify_folder_snapshot`] can prove nothing in or about the folder
/// changed before the folder itself moves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSnapshot {
    canonical: PathBuf,
    identity: (u64, u64),
    digest: [u8; 32],
}

impl FolderSnapshot {
    /// Whether another tree, such as a backup, has the same relative paths and file bytes.
    pub fn same_contents(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

/// Captures a content + identity snapshot of `folder` (refusing symlinks, special files,
/// unreadable entries, or files over [`MAX_TRANSCRIPT`]).
pub fn snapshot_folder(folder: &Path) -> Option<FolderSnapshot> {
    let meta = std::fs::symlink_metadata(folder).ok()?;
    if is_reparse(&meta) || !meta.is_dir() {
        return None;
    }
    let canonical = std::fs::canonicalize(folder).ok()?;
    let identity = dir_identity(folder)?;
    let mut entries = Vec::new();
    collect_folder_entries(folder, folder, &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h = Context::new(&SHA256);
    h.update(&(entries.len() as u64).to_le_bytes());
    for (rel, is_dir, size, file_hash) in entries {
        let name = rel.as_os_str().as_encoded_bytes();
        h.update(&[u8::from(is_dir)]);
        h.update(&(name.len() as u64).to_le_bytes());
        h.update(name);
        h.update(&size.to_le_bytes());
        h.update(&file_hash);
    }
    Some(FolderSnapshot { canonical, identity, digest: finish_sha256(h) })
}

/// Re-verifies `folder` right before moving it: its canonical path, directory identity and full
/// file contents must still match `expected`, and every file inside it must still exist
/// byte-identical in `found.holder_key.file`'s sibling folder.
pub fn verify_folder_snapshot(folder: &Path, expected: &FolderSnapshot, found: &Found) -> Result<(), String> {
    let covered = folder_covered_by_holder(folder, &found.holder_key.file);
    let now = snapshot_folder(folder)
        .ok_or_else(|| "its contents or identity could not be verified before moving".to_owned())?;
    if now != *expected {
        return Err("its contents or identity changed while the transcript was moving".to_owned());
    }
    if !covered {
        return Err("its contents no longer match the holder's folder".to_owned());
    }
    Ok(())
}

fn dir_identity(dir: &Path) -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
        };
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated; `FILE_FLAG_BACKUP_SEMANTICS` opens a directory for
        // metadata queries with access mask 0 and full sharing, then closes it immediately.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `handle` is valid and `info` is writable.
        let ok = unsafe { GetFileInformationByHandle(handle, &mut info) } != 0;
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(handle) };
        if !ok {
            return None;
        }
        let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
        (index != 0).then_some((u64::from(info.dwVolumeSerialNumber), index))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::symlink_metadata(dir).ok()?;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = dir;
        None
    }
}

fn collect_folder_entries(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, bool, u64, [u8; 32])>) -> Option<()> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries {
        let entry = entry.ok()?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if is_reparse(&meta) {
            return None;
        }
        let rel = path.strip_prefix(root).ok()?.to_path_buf();
        if meta.is_dir() {
            out.push((rel, true, 0, [0; 32]));
            collect_folder_entries(root, &path, out)?;
        } else if meta.is_file() {
            let (digest, _) = file_digest(&path, MAX_TRANSCRIPT)?;
            out.push((rel, false, digest.bytes, digest.sha256));
        } else {
            return None;
        }
    }
    Some(())
}

/// True iff `candidate`'s sibling folder `<id>/` either does not exist, contains no files, or
/// every file inside it exists byte-identical at the same relative path inside `holder`'s sibling
/// folder (with no symlinks, unreadable entries or files over [`MAX_TRANSCRIPT`]).
pub fn sibling_folder_covered(candidate: &Path, holder: &Path) -> bool {
    let Some(cand_dir) = sibling_folder(candidate) else { return false };
    match std::fs::symlink_metadata(&cand_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(_) => return false,
        Ok(_) => {}
    }
    folder_covered_by_holder(&cand_dir, holder)
}

fn folder_covered_by_holder(cand_dir: &Path, holder: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(cand_dir) else { return false };
    if is_reparse(&meta) || !meta.is_dir() {
        return false;
    }
    let Some(hold_dir) = sibling_folder(holder) else { return false };
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(cand_dir), std::fs::canonicalize(&hold_dir))
        && a == b
    {
        return false;
    }
    walk_folder_matches(cand_dir, cand_dir, &hold_dir)
}

fn walk_folder_matches(cand_root: &Path, dir: &Path, hold_root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { return false };
        if is_reparse(&meta) {
            return false;
        }
        if meta.is_dir() {
            if !walk_folder_matches(cand_root, &path, hold_root) {
                return false;
            }
        } else if meta.is_file() {
            let Ok(rel) = path.strip_prefix(cand_root) else { return false };
            if !holder_file_matches(&path, meta.len(), hold_root, rel) {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

fn holder_file_matches(cand_file: &Path, cand_len: u64, hold_root: &Path, rel: &Path) -> bool {
    if cand_len > MAX_TRANSCRIPT {
        return false;
    }
    // Verify `hold_root` and every intermediate component of `rel` is a real non-symlink dir.
    let Ok(root_meta) = std::fs::symlink_metadata(hold_root) else { return false };
    if is_reparse(&root_meta) || !root_meta.is_dir() {
        return false;
    }
    let mut cur = hold_root.to_path_buf();
    let components: Vec<_> = rel.components().collect();
    if components.is_empty() {
        return false;
    }
    for comp in &components[..components.len() - 1] {
        cur.push(comp);
        let Ok(m) = std::fs::symlink_metadata(&cur) else { return false };
        if is_reparse(&m) || !m.is_dir() {
            return false;
        }
    }
    cur.push(components[components.len() - 1]);
    let Ok(hold_meta) = std::fs::symlink_metadata(&cur) else { return false };
    if is_reparse(&hold_meta) || !hold_meta.is_file() || hold_meta.len() != cand_len {
        return false;
    }
    files_byte_identical(cand_file, &cur, cand_len)
}

fn files_byte_identical(a: &Path, b: &Path, expected_len: u64) -> bool {
    let (Ok(mut fa), Ok(mut fb)) = (File::open(a), File::open(b)) else { return false };
    let mut buf_a = vec![0u8; 64 * 1024];
    let mut buf_b = vec![0u8; 64 * 1024];
    let mut read_total = 0u64;
    loop {
        let Ok(na) = read_chunk(&mut fa, &mut buf_a) else { return false };
        let Ok(nb) = read_chunk(&mut fb, &mut buf_b) else { return false };
        if na != nb || buf_a[..na] != buf_b[..nb] {
            return false;
        }
        if na == 0 {
            return read_total == expected_len;
        }
        read_total = read_total.saturating_add(na as u64);
        if read_total > expected_len {
            return false;
        }
    }
}

fn read_chunk(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Computes the exact whole-file SHA-256 digest of `file` (refusing symlinks, folders, read errors,
/// and any file exceeding `max` bytes).
pub fn file_digest(file: &Path, max: u64) -> Option<(Digest, u64)> {
    let meta = std::fs::symlink_metadata(file).ok()?;
    if !meta.is_file() || is_reparse(&meta) {
        return None;
    }
    digest_open_file(&File::open(file).ok()?, max)
}

fn digest_open_file(mut f: &File, max: u64) -> Option<(Digest, u64)> {
    let meta = f.metadata().ok()?;
    if !meta.is_file() || is_reparse(&meta) {
        return None;
    }
    let before = crate::sessions::Stamp::of_file(f)?;
    if before.size() > max {
        return None;
    }
    let mut hasher = Context::new(&SHA256);
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max {
            return None;
        }
        hasher.update(&buf[..n]);
    }
    let after = crate::sessions::Stamp::of_file(f)?;
    if after != before || total != before.size() {
        return None;
    }
    Some((Digest { bytes: total, sha256: finish_sha256(hasher) }, after.modified_ms()))
}

/// Computes the SHA-256 digest of the first `prefix_len` bytes of `file` (refusing symlinks,
/// folders, shorter files and read errors). Growth is allowed only after a newline.
pub fn prefix_digest(file: &Path, prefix_len: u64) -> Option<Digest> {
    if prefix_len == 0 || prefix_len > MAX_TRANSCRIPT {
        return None;
    }
    let meta = std::fs::symlink_metadata(file).ok()?;
    if !meta.is_file() || is_reparse(&meta) {
        return None;
    }
    let mut f = File::open(file).ok()?;
    let mut hasher = Context::new(&SHA256);
    let mut buf = [0u8; 64 * 1024];
    let mut remaining = prefix_len;
    let mut last = 0;
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = f.read(&mut buf[..want]).ok()?;
        if n == 0 {
            return None;
        }
        hasher.update(&buf[..n]);
        last = buf[n - 1];
        remaining -= n as u64;
    }
    if last != b'\n' && f.read(&mut buf[..1]).ok()? != 0 {
        return None;
    }
    Some(Digest { bytes: prefix_len, sha256: finish_sha256(hasher) })
}

/// Checks right before recycling (after the Recycle Bin preflight) that a scan finding still holds:
/// - the candidate's whole file re-hashes to the exact scanned SHA-256 and byte length,
/// - the candidate has not been touched in the last [`QUIET_MS`],
/// - the holder still exists as a distinct regular file and its scanned prefix re-hashes to the
///   exact scanned SHA-256,
/// - every file in the candidate's sibling folder (if any) still exists byte-identical in the
///   holder's sibling folder.
///
/// On any mismatch or read error, returns `Err` so the caller keeps the session.
pub fn still_holds(found: &Found, now_ms: u64) -> Result<(), Kept> {
    verify_coverage(found)?;
    verify_candidate(found, &found.key.file, now_ms)
}

/// Rechecks the holder and sibling directory before the final candidate digest check.
pub fn verify_coverage(found: &Found) -> Result<(), Kept> {
    if !found.kind.recyclable() {
        return Err(Kept::ReportOnly);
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
    if !sibling_folder_covered(&found.key.file, &found.holder_key.file) {
        return Err(Kept::FolderHasUniqueFiles);
    }
    if prefix_digest(&found.holder_key.file, found.holder_digest.bytes) != Some(found.holder_digest) {
        return Err(Kept::HolderMissing);
    }
    Ok(())
}

/// Re-reads the candidate at its original path before preparing a backup.
pub fn verify_candidate(found: &Found, path: &Path, now_ms: u64) -> Result<(), Kept> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| Kept::Changed)?;
    if !meta.is_file() || is_reparse(&meta) {
        return Err(Kept::Changed);
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
        options.share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|_| Kept::Changed)?;
    verify_candidate_handle(found, &file, now_ms)
}

/// Verifies the bytes and quiet window on the same open file that Windows will rename.
pub fn verify_candidate_handle(found: &Found, file: &File, now_ms: u64) -> Result<(), Kept> {
    if found.digest.bytes == 0 || found.digest.bytes > MAX_TRANSCRIPT {
        return Err(Kept::Changed);
    }
    let Some((digest, modified_ms)) = digest_open_file(file, found.digest.bytes) else {
        return Err(Kept::Changed);
    };
    if digest != found.digest {
        return Err(Kept::Changed);
    }
    if modified_ms == 0 || modified_ms.saturating_add(QUIET_MS) > now_ms {
        return Err(Kept::Fresh);
    }
    Ok(())
}

/// Reads every transcript within [`MAX_TRANSCRIPT`] and finds what can go.
pub fn scan(entries: &[Entry], running: &HashSet<String>, now_ms: u64) -> Vec<Found> {
    scan_cancel(entries, running, &HashSet::new(), now_ms, || false).unwrap_or_default()
}

/// As [`scan`], also treating `ambiguous` ids as keep, filtering out candidates whose sibling
/// folder holds any file not byte-identical in the holder's folder, and stopping early when
/// `cancelled()` turns true.
pub fn scan_cancel(
    entries: &[Entry],
    running: &HashSet<String>,
    ambiguous: &HashSet<String>,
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
    let mut found = Vec::new();
    for f in find_with_ambiguous(&all, running, ambiguous, now_ms) {
        if cancelled() {
            return None;
        }
        if sibling_folder_covered(&f.key.file, &f.holder_key.file) {
            found.push(f);
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests;
