//! "Clean up duplicates…": sessions whose every conversation record another surviving session
//! provably holds.
//!
//! Copies still collect (Open a copy, forks, `--fork-session`, account copies from before
//! `account_copy`). Every non-blank line of a transcript is parsed: only an explicit allow-list of
//! bookkeeping records may be ignored; every conversation-carrying record (`user`, `assistant`,
//! `attachment`, conversation/displayed `system` records including `away_summary`, `local_command`,
//! `stop_hook_summary`, `informational` and `task_notification`, and `queue-operation` enqueues;
//! [`crate::records`] says which is which)
//! is compared as a whole JSON record. Working folders and links between records are compared
//! separately using folder paths and a mapping of record UUIDs. Any malformed
//! line, unknown record type, oversized file, unreadable file, mid-read edit, ambiguous session id
//! across accounts, or sibling folder holding any file not byte-identical in the holder's folder
//! means **keep**.
//!
//! Two kinds are found:
//!
//! - **Copy:** session A begins with the same record as session B and its records appear in B in the
//!   same order (a subsequence, counting repeats). Of two sessions with the same records (a copy
//!   that was never used) only the one changed later is listed.
//! - **Handed over (report-only):** the opening human message of session N is a handover note
//!   naming session O (`## Source session` with `ID: O`, or `"Read the handover file at …"` for a
//!   saved file named after O in Switch's `handover` folder), every conversation turn of O carries
//!   a usable timestamp, and O has no turn after that message. Because N holds only a summary,
//!   these rows are listed for information only and are never tickable or eligible to hide unless O also
//!   passes the full content-coverage check (in which case it is listed as a `Copy`).
//!
//! Three things a copy never shares are not part of that comparison, because they carry nothing of
//! the chat: the context Claude Code writes for itself ([`records::own_context`]), the session's
//! name, and the record of a queued or last prompt whose own message the same transcript holds (that
//! message is compared). A turn on the active branch must also be on the other's: what a rewind left
//! behind there is no longer the chat a reader sees.
//!
//! A pair that is mostly the same but not wholly is reported as [`Kind::Almost`] with what the
//! shorter one has of its own. It can never be hidden.
//!
//! Right before hiding, [`still_holds`]
//! re-reads the full content digests of the candidate and the holder, the 15-minute
//! quiet window, and the sibling folder match. The sibling folder stays in place.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use ring::digest::{Context, SHA256};

pub mod hidden;

use crate::records::{self, Calls};
use crate::util::reparse as is_reparse;

/// A transcript changed this recently may still be written to: it is left out.
pub const QUIET_MS: u64 = 15 * 60 * 1000;

/// A transcript (or sibling folder file) larger than this is kept.
pub const MAX_TRANSCRIPT: u64 = 64 * 1024 * 1024;

/// A longer session may be this large and still be read to see what it holds. It is only read.
pub const MAX_HOLDER: u64 = 512 * 1024 * 1024;

/// Top-level record fields that differ between a session and its copy although the message under the
/// same UUID is the same: Claude Code gives a copy its own or leaves them out. They say which run
/// wrote the record and hold nothing of the conversation, so an original may also be deleted for a
/// copy without them. The one list for the duplicate check ([`Transcript`]), Undo ([`no_new_work`])
/// and the check of a whole copy ([`crate::transcript::ConversationHistory`]).
/// Every other field on a conversation-carrying record counts as content.
const PER_COPY_FIELDS: [&str; 9] = [
    "sessionId",          // The copy's own session UUID.
    "timestamp",          // When the copy wrote or replayed the entry.
    "requestSessionId",   // The session the request was sent for.
    "promptId",           // The id of the prompt's run.
    "slug",               // The name given to the session's plan file.
    "forkedFrom",         // The session and record a fork took it from.
    "turnAttributionKey", // Whom the turn's cost is counted for.
    "entrypoint",         // The program it ran in.
    "sessionKind",        // Whether it ran in the background.
];

const RECORD_LINKS: [&str; 5] = [
    "parentUuid",              // The preceding record in the active branch.
    "logicalParentUuid",       // The parent across a compaction boundary.
    "sourceToolAssistantUUID", // The assistant record that produced a tool call.
    "leafUuid",                // The kept leaf of a rewind.
    "cutUuid",                 // The record cut off by a rewind.
];

/// What a listed session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Every conversation record of it appears in the holder in the same order, and the holder has more.
    Copy,
    /// Report-only: a handover note opening the holder names it, and every turn predates the note.
    HandedOver,
    /// Report-only: most of it is in the holder, but not all.
    Almost(Own),
}

/// What a session that is almost a copy has of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Own {
    /// This many messages (prompts, answers, tool calls and results) are in no form in the holder.
    Messages(usize),
    /// Every message is in the holder, but other records or their order differ.
    Records,
    /// Its records are all held, but its own folder has files the holder's folder lacks.
    Files,
    /// Its records are all held, but it is over [`MAX_TRANSCRIPT`].
    TooLarge,
}

/// Sessions the scan could not judge, or would have listed at a quieter moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// Held by another session, but running or changed in the last [`QUIET_MS`].
    pub busy: usize,
    /// Over [`MAX_HOLDER`], unreadable, or holding records Switch does not know.
    pub unread: usize,
}

/// Everything a scan has to say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub found: Vec<Found>,
    pub left_out: LeftOut,
}

impl Kind {
    /// Only full content-covered copies may be hidden by "Clean up duplicates…".
    pub fn hideable(self) -> bool {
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

/// Byte count and SHA-256 content digest of a scanned file.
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
    /// Whole-file content digest of the holder at scan time ([`still_holds`]).
    pub holder_digest: Digest,
}

/// Why a listed session is kept when Hide is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Listed for information only (e.g. a handover whose holder keeps a summary, not its turns).
    ReportOnly,
    /// Its bytes no longer match the scanned digest, or it cannot be read cleanly.
    Changed,
    /// It was changed in the last [`QUIET_MS`].
    Fresh,
    /// The longer session that holds it is gone, unreadable, or changed.
    HolderMissing,
    /// Its sibling folder holds a file not present byte-identical in the holder's folder.
    FolderHasUniqueFiles,
}

impl Kept {
    /// One clause for "… was kept: …".
    pub fn text(self) -> &'static str {
        match self {
            Kept::ReportOnly => "it is report-only because the other session holds a handover summary, not its turns.",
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
    /// The compared records in file order.
    turns: Vec<Record>,
    /// Uuids of records that are not compared, with the nearest compared record before each, so
    /// that a link to one of them is followed to what it stands for.
    passed: HashMap<Arc<str>, Option<Box<str>>>,
    /// Its prompts with their index in `turns`; only until [`Transcript::settle`].
    prompts: Prompts,
    branch: crate::transcript::Branch,
    /// How many records came so far.
    read: u64,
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
    /// It has a name of its own.
    named: bool,
    calls: Calls,
}

#[derive(Clone, Debug)]
struct Record {
    digest: [u8; 32],
    message: bool,
    /// Its place in the file.
    at: u64,
    /// No rewind left it behind.
    active: bool,
    cwd: Option<Arc<str>>,
    uuid: Option<Arc<str>>,
    links: [Option<Box<str>>; RECORD_LINKS.len()],
}

/// Compares recorded paths without filesystem access or case folding.
fn project_folder(cwd: &str) -> Option<Arc<str>> {
    #[cfg(windows)]
    let normalized = if cwd.starts_with(r"\\?\") { cwd.to_owned() } else { cwd.replace('/', "\\") };
    #[cfg(windows)]
    let cwd = normalized.as_str();
    let path = Path::new(cwd);
    if !path.is_absolute() || path.components().any(|c| c == std::path::Component::ParentDir) {
        return None;
    }
    #[cfg(windows)]
    let trimmed = cwd.trim_end_matches('\\');
    #[cfg(not(windows))]
    let trimmed = cwd.trim_end_matches('/');
    Some(Arc::from(if trimmed.is_empty() { "/" } else { trimmed }))
}

fn record_id<'a>(v: &'a Value, field: &str) -> Option<Option<&'a str>> {
    if v[field].is_null() { Some(None) } else { v[field].as_str().filter(|id| !id.is_empty()).map(Some) }
}

/// Reads one transcript whole, up to [`MAX_HOLDER`], refusing links, folders, oversized files,
/// read errors, malformed lines, unknown record types, and files that change while being read.
/// `None` keeps the session out of the list.
pub fn read(id: &str, key: FileKey) -> Option<Transcript> {
    read_within(id, key, MAX_HOLDER, || false)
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
    // A call only its announcement tells of: no other session can be shown to hold it.
    if !t.calls.all_recorded() {
        return None;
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
    t.settle();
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
        self.calls.add(v);
        self.read += 1;
        self.branch.record(self.read, v);
        // A name is shown with the session wherever it is listed; it is no part of the chat.
        let named = kind == "custom-title" && v["customTitle"].is_string();
        if named {
            self.named = v["customTitle"].as_str().is_some_and(|name| !name.trim().is_empty());
        }
        if is_bookkeeping(v) || records::own_context(v) || named {
            let Some(parent) = record_id(v, "parentUuid") else { return false };
            if let Some(uuid) = uuid {
                let parent = parent.and_then(|id| self.followed(id));
                self.passed.insert(uuid, parent);
            }
            return true;
        }
        let Some(digest) = record_digest(v) else { return false };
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
            *slot = id.and_then(|id| self.followed(id));
        }
        let message = matches!(kind, "user" | "assistant");
        self.prompts.note(self.turns.len(), v);
        self.turns.push(Record { digest, message, at: self.read, active: true, cwd, uuid, links });

        if matches!(kind, "custom-title" | "last-prompt" | "agent-setting") {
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

    /// The record a link to `id` stands for: itself, or the nearest compared one before it.
    fn followed(&self, id: &str) -> Option<Box<str>> {
        self.passed.get(id).map_or_else(|| Some(Box::from(id)), Clone::clone)
    }

    /// Once the whole file is read: marks what a rewind left behind, and drops the records that
    /// only repeat a prompt it holds.
    fn settle(&mut self) {
        let left = std::mem::take(&mut self.branch).left();
        for turn in &mut self.turns {
            turn.active = !left.contains(&turn.at);
        }
        let drop = std::mem::take(&mut self.prompts).repeated(|_| true);
        let mut at = 0;
        self.turns.retain(|_| {
            at += 1;
            !drop.contains(&(at - 1))
        });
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
                let texts = prompt_texts(content, crate::transcript::PasteEnvelope::User);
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
                let texts = prompt_texts(prompt, crate::transcript::PasteEnvelope::Queued);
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

/// The prompts of a transcript and the records that may only repeat one, each with its place among
/// the compared records.
#[derive(Clone, Debug, Default)]
pub(crate) struct Prompts {
    sent: Vec<(usize, String)>,
    /// Each is sent as one later prompt, or never.
    queued: Vec<(usize, String)>,
    last: Vec<(usize, String)>,
}

impl Prompts {
    /// Remembers the text of a prompt, and of a record that may only repeat one.
    pub(crate) fn note(&mut self, at: usize, v: &Value) {
        let mut sent = |content| self.sent.extend(plain_texts(content).0.into_iter().map(|text| (at, text)));
        match v["type"].as_str().unwrap_or_default() {
            "user" => sent(&v["message"]["content"]),
            "attachment" if v["attachment"]["type"] == "queued_command" => sent(&v["attachment"]["prompt"]),
            "queue-operation" => {
                if let (texts, true) = plain_texts(&v["content"])
                    && let [text] = texts.as_slice()
                {
                    self.queued.push((at, text.clone()));
                }
            }
            "last-prompt" if records::kind(v) == records::Kind::Aside => {
                self.last.push((at, squeezed(v["lastPrompt"].as_str().unwrap_or_default())));
            }
            _ => {}
        }
    }

    /// The records that only repeat a prompt which `counts` (is compared itself). A queued prompt
    /// is one for one later prompt of its own, so one that was never sent is not, also when its
    /// words were sent before. A last prompt is one when it is that of the messages right around it.
    pub(crate) fn repeated(&self, counts: impl Fn(usize) -> bool) -> HashSet<usize> {
        let prompts: Vec<_> = self.sent.iter().filter(|(at, _)| counts(*at)).collect();
        let mut repeated = HashSet::new();
        let mut later: HashMap<&str, std::collections::VecDeque<usize>> = HashMap::new();
        for (at, text) in &prompts {
            later.entry(text).or_default().push_back(*at);
        }
        for (at, text) in &self.queued {
            let Some(sent) = later.get_mut(text.as_str()) else { continue };
            while sent.front().is_some_and(|sent| sent < at) {
                sent.pop_front();
            }
            if sent.pop_front().is_some() {
                repeated.insert(*at);
            }
        }
        for (at, text) in &self.last {
            let next = prompts.partition_point(|(sent, _)| sent < at);
            let same = |sent: usize| {
                let of = prompts[sent].0;
                let whole = |words: &str| match text.strip_suffix('…') {
                    Some(cut) => words.starts_with(cut.trim_end()),
                    None => words == text,
                };
                prompts.iter().filter(|(at, _)| *at == of).any(|(_, words)| whole(&squeezed(words)))
            };
            if text.is_empty() || next > 0 && same(next - 1) || next < prompts.len() && same(next) {
                repeated.insert(*at);
            }
        }
        repeated
    }
}

/// Text with every run of whitespace as one space.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text blocks of a prompt, and whether text is all it has.
fn plain_texts(content: &Value) -> (Vec<String>, bool) {
    let plain = |text: &str| text.trim().replace("\r\n", "\n");
    match content {
        Value::String(text) => (vec![plain(text)], true),
        Value::Array(blocks) => {
            let texts: Vec<String> =
                blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).map(plain).collect();
            let all = texts.len() == blocks.len();
            (texts, all)
        }
        _ => (Vec::new(), false),
    }
}

/// Records a copy need not hold: bookkeeping, and announcements of calls whose own messages are
/// compared ([`Calls`] makes sure there is one for each).
fn is_bookkeeping(v: &Value) -> bool {
    matches!(records::kind(v), records::Kind::Bookkeeping | records::Kind::Running)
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
fn prompt_texts(content: &Value, envelope: crate::transcript::PasteEnvelope) -> Vec<String> {
    let raw: Vec<&str> = match content {
        Value::String(s) => vec![s.as_str()],
        Value::Array(blocks) => {
            blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect()
        }
        _ => return Vec::new(),
    };
    crate::prompt_clean::user_blocks(raw)
        .map(|block| match crate::transcript::unwrap_pastes(&block, envelope) {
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

/// Validate and hash a conversation record for duplicate and account-copy
/// checks. The type is part of the digest, even for identical message bodies.
fn record_digest(v: &Value) -> Option<[u8; 32]> {
    let recognized = match v["type"].as_str()? {
        "user" | "assistant" => !v["message"]["content"].is_null() || !v["toolUseResult"].is_null(),
        _ => matches!(records::kind(v), records::Kind::Conversation | records::Kind::Aside),
    };
    if !recognized {
        return None;
    }
    let mut h = Context::new(&SHA256);
    hash_record(v, &mut h);
    Some(finish_sha256(h))
}

#[cfg(test)]
fn fork_digest(v: &Value) -> Result<Option<[u8; 32]>, ()> {
    fork_digest_at(v, &v["cwd"], &v["parentUuid"])
}

/// Account forks preserve identity and links. Include the fields that the
/// duplicate matcher checks separately, even on records without a UUID; `cwd` and
/// `parent` are the folder and the parent to count for this record.
/// Only known bookkeeping can be skipped (and an announced call, which [`Calls`] looks up).
/// Unknown or invalid records fail proof.
pub(crate) fn fork_digest_at(v: &Value, cwd: &Value, parent: &Value) -> Result<Option<[u8; 32]>, ()> {
    if is_bookkeeping(v) {
        return Ok(None);
    }
    let mut h = Context::new(&SHA256);
    h.update(&record_digest(&without_display_path(v)).ok_or(())?);
    for field in ["uuid", "cwd"].into_iter().chain(RECORD_LINKS) {
        record_id(v, field).ok_or(())?;
        let counted = match field {
            "cwd" => cwd,
            "parentUuid" => parent,
            _ => &v[field],
        };
        hash_value(counted, &mut h);
    }
    Ok(Some(finish_sha256(h)))
}

/// A newer Claude Code adds to the file snippets it copies how the file's path is shown. The path
/// itself is in the record either way.
fn without_display_path(v: &Value) -> std::borrow::Cow<'_, Value> {
    let attachment = &v["attachment"];
    if attachment["type"] != "edited_text_file"
        || !attachment["filename"].is_string()
        || !attachment["displayPath"].is_string()
    {
        return std::borrow::Cow::Borrowed(v);
    }
    let mut v = v.clone();
    if let Some(attachment) = v["attachment"].as_object_mut() {
        attachment.remove("displayPath");
    }
    std::borrow::Cow::Owned(v)
}

/// The name that a `/rename` gave the session.
fn renamed_to(v: &Value) -> Option<&str> {
    let text = v["content"].as_str().filter(|_| v["type"] == "system" && v["subtype"] == "local_command")?;
    let part = |tag: &str| Some(text.split_once(&format!("<{tag}>"))?.1.split_once(&format!("</{tag}>"))?.0.trim());
    (part("command-name")? == "/rename").then(|| part("command-args")).flatten().filter(|name| !name.is_empty())
}

/// Claude Code's own reminder to Claude that the session is now called `name`.
fn tells_the_name(v: &Value, name: &str) -> bool {
    v["type"] == "user"
        && v["isMeta"] == true
        && v["message"]["content"].as_str().is_some_and(|text| {
            let inside =
                text.trim().strip_prefix("<system-reminder>").and_then(|t| t.strip_suffix("</system-reminder>"));
            inside.is_some_and(|text| text.contains(name) && !text.contains("system-reminder>"))
        })
}

/// Can the copy be undone without losing a message? Compare each conversation record
/// in order, including instructions still queued and turns since rewound in the copy.
/// Titles and other local display metadata do not count as work on a fresh copy, nor does the
/// reminder a `/rename` leaves. Claude Code may link a copied record to another one (it left out
/// the one between) and give it the copy's folder: with the original's UUID and content it is
/// still no new message.
pub fn no_new_work(original: &[u8], copy: &[u8]) -> bool {
    fn messages(bytes: &[u8]) -> Option<Vec<[u8; 32]>> {
        let mut found = Vec::new();
        let mut calls = records::Calls::default();
        let mut named: Option<String> = None;
        for line in bytes.split(|&b| b == b'\n').filter(|line| !line.trim_ascii().is_empty()) {
            let record: Value = serde_json::from_slice(line).ok()?;
            calls.add(&record);
            if let Some(name) = renamed_to(&record) {
                named = Some(name.to_owned());
            }
            match records::kind(&record) {
                records::Kind::Bookkeeping | records::Kind::Aside | records::Kind::Running => continue,
                records::Kind::Unknown | records::Kind::Elsewhere => return None,
                records::Kind::Conversation => {}
            }
            let known = record["uuid"].as_str().is_some_and(|id| !id.is_empty());
            if matches!(record["type"].as_str(), Some("user" | "assistant")) && !known {
                return None;
            }
            // Only right after the command, before anything else is said.
            if named.take().is_some_and(|name| tells_the_name(&record, &name)) {
                continue;
            }
            let (cwd, parent) =
                if known { (&Value::Null, &Value::Null) } else { (&record["cwd"], &record["parentUuid"]) };
            found.push(fork_digest_at(&record, cwd, parent).ok()??);
        }
        calls.all_recorded().then_some(found)
    }
    let Some(mut old) = messages(original).map(Vec::into_iter) else {
        return false;
    };
    let Some(new) = messages(copy) else {
        return false;
    };
    new.into_iter().all(|record| old.any(|other| other == record))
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
/// A digest of `v` that does not depend on the order of its keys.
pub(crate) fn value_digest(v: &Value) -> [u8; 32] {
    let mut h = Context::new(&SHA256);
    hash_value(v, &mut h);
    finish_sha256(h)
}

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
/// UUIDs and edges to records we cannot map (such as forward links) leave the copy kept. An edge to
/// a record that neither file has (what came before a compaction) is the same when its id is.
fn subsequence(part: &Transcript, whole: &Transcript) -> bool {
    if part.project.is_none() || part.project != whole.project || part.repeated_uuid || whole.repeated_uuid {
        return false;
    }
    let absent = |id: &str| !part.uuids.contains(id) && !whole.uuids.contains(id);
    let mut mapping: HashMap<&str, &str> = HashMap::new();
    let mut rest = whole.turns.iter();
    for (index, want) in part.turns.iter().enumerate() {
        let matches = |have: &Record| {
            want.digest == have.digest
                && (have.active || !want.active)
                && want.cwd == have.cwd
                && want.uuid.is_some() == have.uuid.is_some()
                && want.links.iter().zip(&have.links).all(|(from, to)| match (from.as_deref(), to.as_deref()) {
                    (None, None) => true,
                    (Some(from), Some(to)) => mapping.get(from).copied() == Some(to) || (from == to && absent(from)),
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
    prompt_texts(content, crate::transcript::PasteEnvelope::User).into_iter().find_map(|t| note_text_names(&t))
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
    let found = find_all(all, running, ambiguous, now_ms).found;
    found.into_iter().filter(|f| !matches!(f.kind, Kind::Almost(_))).collect()
}

/// As [`find_with_ambiguous`], with the pairs that are almost the same and what was left out.
pub fn find_all(all: &[Transcript], running: &HashSet<String>, ambiguous: &HashSet<String>, now_ms: u64) -> Scan {
    let mut left_out = LeftOut::default();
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
    // Longest holder first; break ties deterministically by a name, earlier change, id, then account.
    let rank = |i: usize| {
        let t = &all[i];
        (std::cmp::Reverse(t.turns.len()), !t.named, t.modified_ms, t.id.as_str(), t.key.account.as_str())
    };
    let mut out = Vec::new();
    let mut listed = HashSet::new();
    for (a, t) in all.iter().enumerate() {
        let Some(first) = t.turns.first() else { continue };
        let holder = by_first[&first.digest]
            .iter()
            .copied()
            .filter(|&b| {
                let (len, own) = (all[b].turns.len(), t.turns.len());
                // Of two with the same records the lower ranked one is the copy, so that one always stays.
                b != a && (len > own || len == own && rank(b) < rank(a)) && subsequence(t, &all[b])
            })
            .min_by(|&x, &y| rank(x).cmp(&rank(y)));
        if let Some(b) = holder {
            listed.insert(a);
            if !quiet(t, running, &all_ambiguous, now_ms) {
                left_out.busy += 1;
                continue;
            }
            let kind = if t.digest.bytes > MAX_TRANSCRIPT { Kind::Almost(Own::TooLarge) } else { Kind::Copy };
            out.push(between(&all[a], &all[b], kind));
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

    // Pairs that went on separately after most of the chat: never to hide, but worth a reason.
    let tail = out.len();
    for group in by_first.values().filter(|group| group.len() > 1) {
        let messages: HashMap<usize, HashMap<[u8; 32], usize>> = group.iter().map(|&i| (i, counted(&all[i]))).collect();
        for &a in group.iter().filter(|a| !listed.contains(*a) && !handed.contains(*a)) {
            let t = &all[a];
            let total = t.turns.iter().filter(|r| r.message).count();
            let holder = group
                .iter()
                .copied()
                .filter(|&b| b != a && rank(b) < rank(a) && t.project.is_some() && t.project == all[b].project)
                .map(|b| {
                    let held = |(digest, n): (&[u8; 32], &usize)| messages[&b].get(digest).map_or(0, |has| *has.min(n));
                    (messages[&a].iter().map(held).sum::<usize>(), b)
                })
                .max_by(|x, y| x.0.cmp(&y.0).then_with(|| rank(y.1).cmp(&rank(x.1))));
            let Some((shared, b)) = holder.filter(|(shared, _)| *shared >= 2 && shared * 2 >= total) else { continue };
            if !quiet(t, running, &all_ambiguous, now_ms) {
                left_out.busy += 1;
                continue;
            }
            let own = if shared < total { Own::Messages(total - shared) } else { Own::Records };
            out.push(between(t, &all[b], Kind::Almost(own)));
        }
    }
    out[tail..].sort_by(|x, y| x.id.cmp(&y.id));
    Scan { found: out, left_out }
}

/// How often each message of `t` occurs.
fn counted(t: &Transcript) -> HashMap<[u8; 32], usize> {
    let mut count = HashMap::new();
    for turn in t.turns.iter().filter(|r| r.message) {
        *count.entry(turn.digest).or_default() += 1;
    }
    count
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

fn digest_open_file(f: &File, max: u64) -> Option<(Digest, u64)> {
    digest_open_file_with(f, max, || {})
}

fn digest_open_file_with(mut f: &File, max: u64, before_final_stamp: impl FnOnce()) -> Option<(Digest, u64)> {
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
    before_final_stamp();
    let after = crate::sessions::Stamp::of_file(f)?;
    if after != before || total != before.size() {
        return None;
    }
    Some((Digest { bytes: total, sha256: finish_sha256(hasher) }, after.modified_ms()))
}

/// Checks right before hiding that a scan finding still holds:
/// - the candidate's whole file re-hashes to the exact scanned SHA-256 and byte length,
/// - the candidate has not been touched in the last [`QUIET_MS`],
/// - the holder still exists as a distinct regular file and re-hashes whole to the scanned
///   SHA-256: what it got since, a rewind among it, was not compared,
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
    if !found.kind.hideable() {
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
    if file_digest(&found.holder_key.file, MAX_HOLDER).map(|(digest, _)| digest) != Some(found.holder_digest) {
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

/// Reads every transcript within [`MAX_HOLDER`] and finds what can go.
pub fn scan(entries: &[Entry], running: &HashSet<String>, now_ms: u64) -> Vec<Found> {
    scan_cancel(entries, running, &HashSet::new(), now_ms, || false).unwrap_or_default()
}

/// As [`scan`], also treating `ambiguous` ids as keep and stopping early when `cancelled()` turns
/// true. Only what [`find`] lists: copies whose sibling folder is covered, and handed-over sessions.
pub fn scan_cancel(
    entries: &[Entry],
    running: &HashSet<String>,
    ambiguous: &HashSet<String>,
    now_ms: u64,
    cancelled: impl Fn() -> bool,
) -> Option<Vec<Found>> {
    let scan = scan_all(entries, running, ambiguous, now_ms, cancelled)?;
    Some(scan.found.into_iter().filter(|f| !matches!(f.kind, Kind::Almost(_))).collect())
}

/// Everything the scan has to say: also the pairs that are almost the same, a copy whose sibling
/// folder holds a file that is not byte-identical in the holder's folder among them, and what was
/// left out. `None` when `cancelled()` turned true.
pub fn scan_all(
    entries: &[Entry],
    running: &HashSet<String>,
    ambiguous: &HashSet<String>,
    now_ms: u64,
    cancelled: impl Fn() -> bool,
) -> Option<Scan> {
    let mut unread = 0;
    let mut all = Vec::with_capacity(entries.len());
    for entry in entries {
        if cancelled() {
            return None;
        }
        match read_within(&entry.id, entry.key.clone(), MAX_HOLDER, &cancelled) {
            Some(t) => all.push(t),
            None => unread += 1,
        }
    }
    if cancelled() {
        return None;
    }
    let mut scan = find_all(&all, running, ambiguous, now_ms);
    scan.left_out.unread = unread;
    for f in &mut scan.found {
        if cancelled() {
            return None;
        }
        if f.kind == Kind::Copy && !sibling_folder_covered(&f.key.file, &f.holder_key.file) {
            f.kind = Kind::Almost(Own::Files);
        }
    }
    Some(scan)
}

#[cfg(test)]
mod tests;
