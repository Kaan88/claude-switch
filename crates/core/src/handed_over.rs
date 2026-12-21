//! Automatic cleanup of handed-over sessions once their successor is done.
//!
//! Automatic handover keeps the old session at handover time so the new session can read the old
//! transcript for details. Once the successor no longer needs it — its tab has ended (not running
//! or open in a tab) or it has itself handed over to a started session — the old session is moved
//! to the Recycle Bin using [`crate::delete::delete_unattended`] and the same checks as Delete
//! session. Pinned sessions, originals that gained conversation turns after the handover, and
//! sessions whose successor never started stay. See `docs/DESIGN.md`.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use ring::digest::{Context, SHA256};
use serde_json::Value;

use crate::delete::{Bin, account_projects_roots, delete_unattended, in_account_projects, is_link};
use crate::duplicates::MAX_TRANSCRIPT;
use crate::marks::Marks;
use crate::sessions::Stamp;
use crate::{Config, Roots, Session};

/// Minimal session metadata needed to evaluate handed-over cleanup candidates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub file: PathBuf,
}

impl Entry {
    pub fn from_sessions(sessions: &[Session]) -> Vec<Self> {
        sessions.iter().map(|s| Self { id: s.id.clone(), file: s.file.clone() }).collect()
    }
}

/// Why a handed-over session's successor no longer needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyReason {
    /// The successor is neither running nor open in any tab.
    SuccessorEnded,
    /// The successor has itself handed over to a started session.
    SuccessorHandedOver,
}

/// Why a handed-over session was kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepReason {
    Pinned,
    OriginalRunning,
    OriginalOpenInTab,
    Ambiguous,
    OutsideAccountRoot,
    SuccessorNeverStarted,
    SuccessorActive,
    OriginalChanged,
    OriginalUnverifiable,
}

impl KeepReason {
    pub fn text(self) -> &'static str {
        match self {
            Self::Pinned => "it is pinned",
            Self::OriginalRunning => "it is running",
            Self::OriginalOpenInTab => "it is open in a tab",
            Self::Ambiguous => "its session id exists at more than one transcript path",
            Self::OutsideAccountRoot => "its transcript is outside configured account folders",
            Self::SuccessorNeverStarted => "its successor has no started transcript",
            Self::SuccessorActive => "its successor is still active",
            Self::OriginalChanged => "it has conversation turns after the handover",
            Self::OriginalUnverifiable => "its transcript could not be verified as unchanged",
        }
    }

    /// True when the session should not be retried until its state changes.
    pub fn permanent_for_state(self) -> bool {
        matches!(self, Self::Ambiguous | Self::OutsideAccountRoot | Self::OriginalChanged | Self::OriginalUnverifiable)
    }
}

/// Unbound cryptographic digest of the exact source transcript prefix read when preparing a
/// handover, captured from the same stable read before any launch or successor exists (Blocker 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceDigest {
    pub file: PathBuf,
    pub covered_bytes: u64,
    pub digest: String,
}

impl SourceDigest {
    /// Binds this pre-captured source snapshot to `successor` and `skill_tail` without re-hashing.
    pub fn bind(&self, successor: &str, skill_tail: bool) -> Coverage {
        let successor_norm = if crate::launch::validate_session_id(successor).is_ok() {
            successor.to_ascii_lowercase()
        } else {
            successor.to_owned()
        };
        Coverage {
            successor: successor_norm,
            file: self.file.clone(),
            covered_bytes: self.covered_bytes,
            digest: self.digest.clone(),
            skill_tail,
            prompt_digest: None,
        }
    }
}

/// Lifecycle state of a persisted handover receipt (`Cause B`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptState {
    Prepared,
    Sent,
    Delivered,
    Failed,
    Unknown,
}

impl ReceiptState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Sent => "sent",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "prepared" => Some(Self::Prepared),
            "sent" => Some(Self::Sent),
            "delivered" => Some(Self::Delivered),
            "failed" => Some(Self::Failed),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Explicit source-goal snapshot captured at handover start so "had no goal" is distinguished
/// from "had this goal" and a goal created or edited afterwards is never stolen (Blocker 6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalSnapshot {
    Absent,
    Present { text: String, active: bool },
}

/// Persisted handover receipt written before launch independently of any archive/delete option,
/// settled by one shared completion routine across live windows, second windows and restarts (`Cause B`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoverReceipt {
    pub state: ReceiptState,
    pub source_id: String,
    pub source_file: PathBuf,
    pub source_digest: Option<SourceDigest>,
    pub destination_id: String,
    pub destination_file: PathBuf,
    pub destination_is_native: bool,
    /// SHA-256 of the handover prompt as actually persisted (after native redaction).
    pub expected_prompt_digest: String,
    pub goal_snapshot: GoalSnapshot,
    pub had_pin: bool,
    pub saved_doc: Option<PathBuf>,
    /// Native handovers only: reversible archive mark applied ONLY once `state == Delivered`.
    pub archive_original: bool,
    pub earlier_handed_over_to: Option<String>,
    pub provisional_name: Option<String>,
}

/// Result of checking a destination transcript against a receipt's expected prompt digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryCheck {
    Delivered,
    Pending,
    Mismatch,
    Unreadable,
}

/// Evaluates whether `file` proves delivery of `expected_digest`.
/// Returns `Pending` if the file does not exist yet or holds no answered exchange yet,
/// `Delivered` if the exact expected first prompt was answered, `Mismatch` if a different prompt
/// was answered, and `Unreadable` if `expected_digest` is empty or the file cannot be read safely.
pub fn verify_receipt_delivery(file: &Path, expected_digest: &str) -> DeliveryCheck {
    if expected_digest.is_empty() {
        return DeliveryCheck::Unreadable;
    }
    let meta = match std::fs::symlink_metadata(file) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return DeliveryCheck::Pending,
        Err(_) => return DeliveryCheck::Unreadable,
    };
    if !meta.is_file() || is_link(&meta) || meta.len() > MAX_TRANSCRIPT {
        return DeliveryCheck::Unreadable;
    }
    if meta.len() == 0 {
        return DeliveryCheck::Pending;
    }
    match answered_prompt_status(file) {
        AnsweredStatus::Answered(digest) => {
            if digest.eq_ignore_ascii_case(expected_digest) {
                DeliveryCheck::Delivered
            } else {
                DeliveryCheck::Mismatch
            }
        }
        AnsweredStatus::Pending => DeliveryCheck::Pending,
        AnsweredStatus::Unreadable => DeliveryCheck::Unreadable,
    }
}

enum AnsweredStatus {
    Answered(String),
    Pending,
    Unreadable,
}

/// The exact source transcript boundary a handover summary covered, persisted with the
/// `handedOverTo` link so periodic cleanup only removes originals whose coverage can be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coverage {
    /// The successor session id this boundary belongs to (lowercased).
    pub successor: String,
    /// Canonical path of the source transcript when the summary was read.
    pub file: PathBuf,
    /// Byte length of the source transcript covered by the summary.
    pub covered_bytes: u64,
    /// Lowercase SHA-256 hex digest of the first `covered_bytes` bytes of `file`.
    pub digest: String,
    /// True for skill-initiated handovers (`/switch-compact`), where the skill's own
    /// closing tool-result/assistant tail past `covered_bytes` is allowed.
    pub skill_tail: bool,
    /// Digest of the exact first prompt the successor must answer.
    pub prompt_digest: Option<String>,
}

/// More appended than this since a summary is not read through; it counts as a change.
const COVER_READ: u64 = 8 * 1024 * 1024;

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_prefix(file: &mut File, len: u64) -> Option<String> {
    let mut ctx = Context::new(&SHA256);
    let mut remaining = len;
    let mut buf = [0u8; 16 * 1024];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = file.read(&mut buf[..want]).ok()?;
        if n == 0 {
            return None;
        }
        ctx.update(&buf[..n]);
        remaining -= n as u64;
    }
    Some(hex_lower(ctx.finish().as_ref()))
}

impl Coverage {
    /// Captures the covered boundary of `file` up to `covered_bytes` for handover to `successor`.
    pub fn capture(file: &Path, covered_bytes: u64, successor: &str, skill_tail: bool) -> Option<Self> {
        if crate::launch::validate_session_id(successor).is_err() && !crate::native_lock::valid_native_id(successor) {
            return None;
        }
        if covered_bytes > MAX_TRANSCRIPT {
            return None;
        }
        let meta = std::fs::symlink_metadata(file).ok()?;
        if !meta.is_file() || is_link(&meta) {
            return None;
        }
        let canonical = std::fs::canonicalize(file).ok()?;
        let mut f = File::open(file).ok()?;
        let before = Stamp::of_file(&f)?;
        if before.size() < covered_bytes || before.size() > MAX_TRANSCRIPT {
            return None;
        }
        let digest = sha256_prefix(&mut f, covered_bytes)?;
        // Reject if the file shrank or was replaced while hashing.
        let after = Stamp::of_file(&f)?;
        if after.size() < covered_bytes {
            return None;
        }
        let successor_norm = if crate::launch::validate_session_id(successor).is_ok() {
            successor.to_ascii_lowercase()
        } else {
            successor.to_owned()
        };
        Some(Self {
            successor: successor_norm,
            file: canonical,
            covered_bytes,
            digest,
            skill_tail,
            prompt_digest: None,
        })
    }

    pub fn for_prompt(mut self, prompt: &str) -> Self {
        self.prompt_digest = Some(prompt_digest(prompt));
        self
    }

    /// Verifies that `file` is the same canonical transcript, its first `covered_bytes` still
    /// match `digest`, and anything appended past `covered_bytes` is only bookkeeping (or a
    /// skill's closing tail when `skill_tail` is set). Returns the verified handle stamp.
    pub fn verify(&self, file: &Path) -> Result<Stamp, KeepReason> {
        self.verify_with_successor(file, None)
    }

    fn verify_with_successor(&self, file: &Path, successor: Option<&Path>) -> Result<Stamp, KeepReason> {
        if self.covered_bytes > MAX_TRANSCRIPT || self.digest.len() != 64 {
            return Err(KeepReason::OriginalUnverifiable);
        }
        let meta = std::fs::symlink_metadata(file).map_err(|_| KeepReason::OriginalUnverifiable)?;
        if !meta.is_file() || is_link(&meta) {
            return Err(KeepReason::OriginalUnverifiable);
        }
        let canonical = std::fs::canonicalize(file).map_err(|_| KeepReason::OriginalUnverifiable)?;
        if canonical != self.file {
            return Err(KeepReason::OriginalUnverifiable);
        }
        let mut f = File::open(file).map_err(|_| KeepReason::OriginalUnverifiable)?;
        let before = Stamp::of_file(&f).ok_or(KeepReason::OriginalUnverifiable)?;
        if before.size() > MAX_TRANSCRIPT {
            return Err(KeepReason::OriginalUnverifiable);
        }
        if before.size() < self.covered_bytes {
            return Err(KeepReason::OriginalChanged);
        }
        let fragment = transcript_fragment(&f, before.size()).map_err(|_| KeepReason::OriginalUnverifiable)?;
        if !fragment.is_empty() && !successor.is_some_and(|path| contains_fragment(path, &fragment)) {
            return Err(KeepReason::OriginalUnverifiable);
        }
        let complete_len = before.size() - fragment.len() as u64;
        let covered_bytes = self.covered_bytes.min(complete_len);
        let tail_len = complete_len - covered_bytes;
        if tail_len > COVER_READ {
            return Err(KeepReason::OriginalChanged);
        }
        f.rewind().map_err(|_| KeepReason::OriginalUnverifiable)?;
        let digest = sha256_prefix(&mut f, self.covered_bytes).ok_or(KeepReason::OriginalUnverifiable)?;
        if !digest.eq_ignore_ascii_case(&self.digest) {
            return Err(KeepReason::OriginalChanged);
        }
        f.seek(SeekFrom::Start(covered_bytes)).map_err(|_| KeepReason::OriginalUnverifiable)?;
        let mut tail = Vec::with_capacity(tail_len as usize);
        if (&f).take(tail_len).read_to_end(&mut tail).is_err() {
            return Err(KeepReason::OriginalUnverifiable);
        }
        if tail.len() as u64 != tail_len {
            return Err(KeepReason::OriginalUnverifiable);
        }
        let covered = if self.skill_tail {
            f.rewind().map_err(|_| KeepReason::OriginalUnverifiable)?;
            let session = file.file_stem().and_then(|stem| stem.to_str()).ok_or(KeepReason::OriginalUnverifiable)?;
            crate::records::skill_tail_covered(BufReader::new((&f).take(complete_len)), covered_bytes, session)
        } else {
            if covered_bytes != 0 && !tail.is_empty() {
                f.seek(SeekFrom::Start(covered_bytes - 1)).map_err(|_| KeepReason::OriginalUnverifiable)?;
                let mut previous = [0];
                f.read_exact(&mut previous).map_err(|_| KeepReason::OriginalUnverifiable)?;
                if previous != *b"\n" {
                    // This suffix can finish a record that was torn in the summary's snapshot.
                    return Err(KeepReason::OriginalChanged);
                }
            }
            crate::records::tail_covered(&tail)
        };
        if !covered {
            return Err(KeepReason::OriginalChanged);
        }
        let same_handle = Stamp::of_file(&f) == Some(before);
        let path_meta = std::fs::symlink_metadata(file).map_err(|_| KeepReason::OriginalUnverifiable)?;
        if !path_meta.is_file() || is_link(&path_meta) {
            return Err(KeepReason::OriginalUnverifiable);
        }
        let reopened = File::open(file).map_err(|_| KeepReason::OriginalUnverifiable)?;
        let same_path = Stamp::of_file(&reopened) == Some(before);
        if !same_handle || !same_path {
            return Err(KeepReason::OriginalUnverifiable);
        }
        Ok(before)
    }
}

/// Cleanup needs stronger evidence than replay. A malformed complete line is unknown work,
/// and a fragment can only be discarded if the successor holds exactly those bytes.
fn transcript_fragment(mut file: &File, size: u64) -> std::io::Result<Vec<u8>> {
    file.rewind()?;
    let mut reader = BufReader::new(file.take(size));
    let mut total = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        total += n as u64;
        if n == 0 || line.last() != Some(&b'\n') {
            return if total == size { Ok(line) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) };
        }
        if !line.iter().all(u8::is_ascii_whitespace)
            && !serde_json::from_slice::<Value>(&line).is_ok_and(|record| record.is_object())
        {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
    }
}

fn contains_fragment(path: &Path, fragment: &[u8]) -> bool {
    let proved = || {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || is_link(&meta) {
            return Some(false);
        }
        let file = File::open(path).ok()?;
        let before = Stamp::of_file(&file)?;
        if before.size() > MAX_TRANSCRIPT || transcript_fragment(&file, before.size()).ok()? != fragment {
            return Some(false);
        }
        Some(Stamp::of_file(&file) == Some(before) && Stamp::of_file(&File::open(path).ok()?) == Some(before))
    };
    proved() == Some(true)
}

/// A handed-over session eligible to be moved to the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready {
    pub id: String,
    pub file: PathBuf,
    pub successor_id: String,
    pub reason: ReadyReason,
    /// The original transcript's stamp when verified unchanged; re-checked under the delete lock.
    pub stamp: Stamp,
    /// The persisted coverage boundary verified for this handover.
    pub coverage: Coverage,
    successor_file: PathBuf,
}

/// A handed-over session that was kept and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub id: String,
    pub successor_id: String,
    pub reason: KeepReason,
}

/// The decision for every handed-over session in the list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub ready: Vec<Ready>,
    pub kept: Vec<Kept>,
}

/// A session moved to the Recycle Bin by the cleanup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub id: String,
    pub folder_error: Option<String>,
    pub linked_folder: Option<PathBuf>,
    pub marks_error: Option<String>,
    pub meaning_error: Option<String>,
}

/// A ready session whose deletion was refused at the last moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub id: String,
    pub successor_id: String,
    pub reason: String,
}

/// What one cleanup pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub removed: Vec<Removed>,
    pub kept: Vec<Kept>,
    pub failed: Vec<Failed>,
}

pub fn prompt_digest(text: &str) -> String {
    hex_lower(&crate::duplicates::value_digest(&Value::String(text.replace("\r\n", "\n"))))
}

/// True when `file` is a regular, non-symlink transcript whose first effective user prompt matches
/// `expected_digest` (computed via [`prompt_digest`]) and has received a non-error assistant reply.
/// Understands both Claude Code transcripts and native agent transcripts (replaying native `cut`
/// and `replace` operations).
pub fn prompt_delivered(file: &Path, expected_digest: &str) -> bool {
    answered_prompt(file).is_some_and(|digest| digest.eq_ignore_ascii_case(expected_digest))
}

fn message_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    let blocks = content.as_array()?;
    blocks
        .iter()
        .map(|block| (block["type"] == "text").then(|| block["text"].as_str()).flatten())
        .collect::<Option<Vec<_>>>()
        .map(|texts| texts.join("\n"))
}

fn answered_prompt(file: &Path) -> Option<String> {
    match answered_prompt_status(file) {
        AnsweredStatus::Answered(d) => Some(d),
        AnsweredStatus::Pending | AnsweredStatus::Unreadable => None,
    }
}

fn answered_prompt_status(file: &Path) -> AnsweredStatus {
    let meta = match std::fs::symlink_metadata(file) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AnsweredStatus::Pending,
        Err(_) => return AnsweredStatus::Unreadable,
    };
    if !meta.is_file() || is_link(&meta) {
        return AnsweredStatus::Unreadable;
    }
    let Ok(f) = File::open(file) else { return AnsweredStatus::Unreadable };
    let Some(before) = Stamp::of_file(&f) else { return AnsweredStatus::Unreadable };
    if before.size() > MAX_TRANSCRIPT {
        return AnsweredStatus::Unreadable;
    }
    let mut reader = BufReader::new((&f).take(MAX_TRANSCRIPT.saturating_add(1)));
    let mut line = Vec::new();
    let mut total = 0u64;
    let mut claude_records: Vec<Value> = Vec::new();
    let mut native_acc: Option<crate::native_history::Accumulator> = None;
    loop {
        line.clear();
        let Ok(n) = reader.read_until(b'\n', &mut line) else { return AnsweredStatus::Unreadable };
        if n == 0 {
            break;
        }
        let line_start = total;
        total = total.saturating_add(n as u64);
        if total > MAX_TRANSCRIPT {
            return AnsweredStatus::Unreadable;
        }
        if line.last() != Some(&b'\n') {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&line) else { return AnsweredStatus::Unreadable };
        if !v.is_object() {
            return AnsweredStatus::Unreadable;
        }
        if native_acc.is_none() && crate::native_history::is_native_value(&v) {
            let mut acc = crate::native_history::Accumulator::new();
            for prev in claude_records.drain(..) {
                acc.feed_value(prev, 0);
            }
            native_acc = Some(acc);
        }
        if let Some(acc) = &mut native_acc {
            acc.feed_value(v, line_start);
        } else {
            claude_records.push(v);
        }
    }
    let same_handle = Stamp::of_file(&f) == Some(before);
    let Ok(path_meta) = std::fs::symlink_metadata(file) else { return AnsweredStatus::Unreadable };
    if !path_meta.is_file() || is_link(&path_meta) {
        return AnsweredStatus::Unreadable;
    }
    let Ok(reopened) = File::open(file) else { return AnsweredStatus::Unreadable };
    let same_path = Stamp::of_file(&reopened) == Some(before);
    if !same_handle || !same_path || total != before.size() {
        return AnsweredStatus::Pending;
    }

    if let Some(acc) = native_acc {
        return match acc.finish().first_delivered_prompt() {
            Some(d) => AnsweredStatus::Answered(d),
            None => AnsweredStatus::Pending,
        };
    }

    let mut prompt = None;
    let mut answered = false;
    let mut saw_error_since_prompt = false;
    let mut skipped_clear = false;
    for v in &claude_records {
        if v["isSidechain"] == true || v["isMeta"] == true || v["origin"]["kind"] == "task-notification" {
            continue;
        }
        let content = &v["message"]["content"];
        let Some(kind) = v["type"].as_str() else { return AnsweredStatus::Unreadable };
        match kind {
            "last-prompt" if crate::records::kind(v) == crate::records::Kind::Conversation => {
                return AnsweredStatus::Pending;
            }
            "user" if !answered => {
                if content.as_array().is_some_and(|blocks| {
                    !blocks.is_empty() && blocks.iter().all(|block| block["type"] == "tool_result")
                }) {
                    continue;
                }
                let Some(text) = message_text(content) else { return AnsweredStatus::Pending };
                let leading = text.trim_start();
                if leading.starts_with("<command-name>") {
                    if prompt.is_none() && !skipped_clear && crate::transcript::local_clear(&text) {
                        skipped_clear = true;
                        continue;
                    }
                    return AnsweredStatus::Pending;
                }
                if leading.is_empty() || crate::prompt_clean::internal_prefix(leading) {
                    continue;
                }
                if prompt.is_none() {
                    if leading.starts_with("[Request interrupted by user") {
                        return AnsweredStatus::Pending;
                    }
                    prompt = Some(prompt_digest(&crate::transcript::unwrap_pastes(
                        &text,
                        crate::transcript::PasteEnvelope::User,
                    )));
                } else if saw_error_since_prompt {
                    continue;
                } else {
                    return AnsweredStatus::Pending;
                }
            }
            "assistant" if prompt.is_some() && v["isCompactSummary"] != true => {
                if v["isApiErrorMessage"] == true {
                    saw_error_since_prompt = true;
                    continue;
                }
                if matches!(v["message"]["stop_reason"].as_str(), Some("end_turn" | "stop_sequence")) {
                    answered |= content.as_str().is_some_and(|text| !text.trim().is_empty())
                        || content.as_array().is_some_and(|blocks| {
                            !blocks.iter().any(|block| block["type"] == "tool_use")
                                && blocks.iter().any(|block| {
                                    block["type"] == "text"
                                        && block["text"].as_str().is_some_and(|t| !t.trim().is_empty())
                                })
                        });
                }
            }
            _ => {}
        }
    }
    match prompt.filter(|_| answered) {
        Some(d) => AnsweredStatus::Answered(d),
        None => AnsweredStatus::Pending,
    }
}

fn file_in_account_projects(file: &Path, projects_roots: &[PathBuf]) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(file) else { return false };
    if !meta.is_file() || is_link(&meta) {
        return false;
    }
    let Ok(canonical) = std::fs::canonicalize(file) else { return false };
    in_account_projects(&canonical, projects_roots)
}

fn successor_started(
    id: &str,
    coverage: Option<&Coverage>,
    marks: &Marks,
    by_id: &HashMap<String, &Entry>,
    all_ambiguous: &HashSet<String>,
    turns_cache: &mut HashMap<String, Option<String>>,
) -> bool {
    if marks.has_pending_handover_pin(id)
        || coverage.is_some_and(|c| c.prompt_digest.is_none() || !c.successor.eq_ignore_ascii_case(id))
    {
        return false;
    }
    let key = id.to_ascii_lowercase();
    if all_ambiguous.contains(&key) {
        return false;
    }
    let Some(entry) = by_id.get(&key) else { return false };
    let digest = turns_cache.entry(key).or_insert_with(|| answered_prompt(&entry.file));
    digest.as_ref().is_some_and(|digest| coverage.is_none_or(|c| c.prompt_digest.as_ref() == Some(digest)))
}

/// Evaluates all handed-over Claude sessions in `entries` and classifies each as ready to recycle
/// or kept (with the reason). Native sessions are NEVER automatically deleted after handover (`Cause B`).
pub fn plan(
    config: &Config,
    entries: &[Entry],
    marks: &Marks,
    running_ids: &HashSet<String>,
    open_tab_ids: &HashSet<String>,
    ambiguous_ids: &HashSet<String>,
) -> Plan {
    let mut by_id: HashMap<String, &Entry> = HashMap::new();
    let mut all_ambiguous: HashSet<String> = ambiguous_ids.iter().map(|s| s.to_ascii_lowercase()).collect();
    for entry in entries {
        let key = entry.id.to_ascii_lowercase();
        if by_id.insert(key.clone(), entry).is_some() {
            all_ambiguous.insert(key);
        }
    }
    let running: HashSet<String> = running_ids.iter().map(|s| s.to_ascii_lowercase()).collect();
    let open_tabs: HashSet<String> = open_tab_ids.iter().map(|s| s.to_ascii_lowercase()).collect();
    let projects_roots = account_projects_roots(config);
    let mut turns_cache = HashMap::new();

    let mut out = Plan::default();
    for entry in entries {
        // Native sessions are never automatically deleted after handover (only Claude-to-Claude).
        if crate::native_lock::valid_native_id(&entry.id) {
            continue;
        }
        let Some(successor_id) = marks.handed_over_to(&entry.id) else { continue };
        if crate::native_lock::valid_native_id(successor_id) {
            continue;
        }
        let o_key = entry.id.to_ascii_lowercase();
        let s_key = successor_id.to_ascii_lowercase();

        let keep = |reason: KeepReason| Kept { id: entry.id.clone(), successor_id: successor_id.to_owned(), reason };

        if all_ambiguous.contains(&o_key) {
            out.kept.push(keep(KeepReason::Ambiguous));
            continue;
        }
        if marks.pinned(&entry.id) {
            out.kept.push(keep(KeepReason::Pinned));
            continue;
        }
        if running.contains(&o_key) {
            out.kept.push(keep(KeepReason::OriginalRunning));
            continue;
        }
        if open_tabs.contains(&o_key) {
            out.kept.push(keep(KeepReason::OriginalOpenInTab));
            continue;
        }
        if !file_in_account_projects(&entry.file, &projects_roots) {
            out.kept.push(keep(KeepReason::OutsideAccountRoot));
            continue;
        }

        let coverage = marks.handed_over_coverage(&entry.id);
        if !successor_started(successor_id, coverage.as_ref(), marks, &by_id, &all_ambiguous, &mut turns_cache) {
            out.kept.push(keep(KeepReason::SuccessorNeverStarted));
            continue;
        }

        // Condition 2: the successor has itself handed over to a started session (chain).
        // Guard against cycles by requiring the next session to differ from both original and successor.
        let successor_handed_over = marks.handed_over_to(successor_id).is_some_and(|next_id| {
            !next_id.eq_ignore_ascii_case(&entry.id)
                && !next_id.eq_ignore_ascii_case(successor_id)
                && marks.handed_over_coverage(successor_id).is_some_and(|coverage| {
                    successor_started(next_id, Some(&coverage), marks, &by_id, &all_ambiguous, &mut turns_cache)
                })
        });

        // Condition 1: the successor's tab has ended (not running and not open).
        let reason = if successor_handed_over {
            ReadyReason::SuccessorHandedOver
        } else if !running.contains(&s_key) && !open_tabs.contains(&s_key) {
            ReadyReason::SuccessorEnded
        } else {
            out.kept.push(keep(KeepReason::SuccessorActive));
            continue;
        };

        // Require persisted coverage boundary for this exact handover link; keep originals whose
        // coverage cannot be shown.
        let Some(coverage) = coverage else {
            out.kept.push(keep(KeepReason::OriginalUnverifiable));
            continue;
        };
        let successor_file = &by_id[&s_key].file;
        let stamp = match coverage.verify_with_successor(&entry.file, Some(successor_file)) {
            Ok(stamp) => stamp,
            Err(keep_reason) => {
                out.kept.push(keep(keep_reason));
                continue;
            }
        };

        out.ready.push(Ready {
            id: entry.id.clone(),
            file: entry.file.clone(),
            successor_id: successor_id.to_owned(),
            reason,
            stamp,
            coverage,
            successor_file: successor_file.clone(),
        });
    }
    out
}

/// Runs one handed-over cleanup pass off the window thread for Claude-to-Claude handovers:
/// evaluates candidates against fresh `marks.json`, re-verifies original AND successor delivery
/// inside the final guard (Blocker 3), recycles via [`delete_unattended`], and cleans up marks.
#[allow(clippy::too_many_arguments)]
pub fn cleanup(
    roots: &Roots,
    config: &Config,
    entries: &[Entry],
    running_ids: &HashSet<String>,
    open_tab_ids: &HashSet<String>,
    ambiguous_ids: &HashSet<String>,
    bin: &dyn Bin,
    marks_read_only: bool,
) -> Report {
    let mut marks = match if marks_read_only { Marks::load_for_inventory(roots) } else { Marks::load(roots) } {
        Ok(m) => m,
        Err(_) => return Report::default(),
    };
    let planned = plan(config, entries, &marks, running_ids, open_tab_ids, ambiguous_ids);
    let projects_roots = account_projects_roots(config);
    let by_id: HashMap<String, &Entry> = entries.iter().map(|e| (e.id.to_ascii_lowercase(), e)).collect();
    let mut report = Report { kept: planned.kept, ..Report::default() };

    for item in planned.ready {
        let also = || -> Result<(), String> {
            let (saved_config, damaged) = crate::config::load_checked(roots);
            if damaged {
                return Err("config.json could not be read".into());
            }
            if !saved_config.compact.cleanup_handed_over {
                return Err("automatic handed-over cleanup is turned off".into());
            }
            let meta = std::fs::symlink_metadata(&item.file).map_err(|e| format!("could not read transcript: {e}"))?;
            if !meta.is_file() || is_link(&meta) {
                return Err("transcript is no longer a plain file".into());
            }
            let f = File::open(&item.file).map_err(|e| format!("could not open transcript: {e}"))?;
            if Stamp::of_file(&f) != Some(item.stamp) {
                return Err("the original transcript changed while checking".into());
            }
            if item.coverage.verify_with_successor(&item.file, Some(&item.successor_file)) != Ok(item.stamp) {
                return Err("the handover transcripts no longer prove the original is safe to recycle".into());
            }
            let saved_roots = account_projects_roots(&saved_config);
            if !file_in_account_projects(&item.file, &projects_roots)
                || !file_in_account_projects(&item.file, &saved_roots)
            {
                return Err("transcript is outside configured account folders".into());
            }
            // Blocker 3: re-verify the successor's existence, location, and effective delivered
            // prompt inside the final cleanup guard so a removed or replaced successor stops cleanup.
            if !file_in_account_projects(&item.successor_file, &projects_roots)
                || !file_in_account_projects(&item.successor_file, &saved_roots)
            {
                return Err("its successor transcript is missing or outside configured account folders".into());
            }
            let Some(expected_prompt) = item.coverage.prompt_digest.as_deref() else {
                return Err("its handover coverage has no prompt digest".into());
            };
            if !prompt_delivered(&item.successor_file, expected_prompt) {
                return Err("its successor no longer proves delivery of the handover prompt".into());
            }
            let saved = Marks::load_for_inventory(roots).map_err(|e| e.to_string())?;
            if saved.pinned(&item.id) {
                return Err("it is pinned".into());
            }
            if !saved.handed_over_to(&item.id).is_some_and(|to| to.eq_ignore_ascii_case(&item.successor_id)) {
                return Err("its handover link changed".into());
            }
            if saved.handed_over_coverage(&item.id).as_ref() != Some(&item.coverage) {
                return Err("its handover coverage boundary changed".into());
            }
            if item.reason == ReadyReason::SuccessorHandedOver {
                let Some(next_id) = saved.handed_over_to(&item.successor_id) else {
                    return Err("its successor's handover chain link is gone".into());
                };
                if next_id.eq_ignore_ascii_case(&item.id) || next_id.eq_ignore_ascii_case(&item.successor_id) {
                    return Err("its successor's handover chain link is cyclic".into());
                }
                let Some(next_cov) = saved.handed_over_coverage(&item.successor_id) else {
                    return Err("its successor's handover coverage is missing".into());
                };
                let Some(next_prompt) = next_cov.prompt_digest.as_deref() else {
                    return Err("its successor's handover prompt digest is missing".into());
                };
                let Some(next_entry) = by_id.get(&next_id.to_ascii_lowercase()) else {
                    return Err("the next session in the handover chain is missing".into());
                };
                if !file_in_account_projects(&next_entry.file, &saved_roots)
                    || !prompt_delivered(&next_entry.file, next_prompt)
                {
                    return Err("the next session in the handover chain no longer proves delivery".into());
                }
            }
            if item.reason == ReadyReason::SuccessorEnded {
                let (running, gap) = crate::running::scan_explained(roots, config);
                if let Some(gap) = gap {
                    return Err(format!("the running-session check was incomplete ({gap})"));
                }
                if crate::running::find(&running, &item.successor_id).is_some() {
                    return Err("its successor is running".into());
                }
            }
            Ok(())
        };

        match delete_unattended(roots, config, &item.id, &item.file, bin, also) {
            Ok(outcome) => {
                let marks_error = if marks_read_only {
                    None
                } else {
                    marks.forget_recycled(roots, &item.id).err().map(|e| e.to_string())
                };
                let meaning_error = forget_meaning_on_disk(roots, &item.id).err();
                report.removed.push(Removed {
                    id: item.id,
                    folder_error: outcome.folder_error,
                    linked_folder: outcome.plan.linked_folder,
                    marks_error,
                    meaning_error,
                });
            }
            Err(e) => {
                report.failed.push(Failed { id: item.id, successor_id: item.successor_id, reason: e.to_string() });
            }
        }
    }

    report
}

fn forget_meaning_on_disk(roots: &Roots, id: &str) -> Result<(), String> {
    let path = crate::meaning::Cache::path(roots);
    let mut cache = crate::meaning::Cache::load(&path);
    if cache.digests.remove(id).is_some() {
        cache.save(&path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
