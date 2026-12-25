//! A session's history on disk: one append-only JSONL file in Claude Code's record shape
//! (docs/NATIVE-AGENT-PLAN.md, D3), so Switch's transcript reader and handover read it with no
//! second parser. Each record also carries what oi-kit needs to rebuild the conversation exactly
//! (`native`): the message's id, time and metadata, and any content block Claude Code has no shape
//! for. Messages the user never sees, and changes to earlier messages, are records of a type of our
//! own (`native-agent`) that the transcript reader skips.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use oi_kit_agent::operation::ConversationEffect;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, Role};
use serde_json::{Value, json};

/// Our own record type: hidden messages and changes to earlier messages.
pub const OWN_TYPE: &str = "native-agent";
const FORK_PREFIX: &str = "fork-prefix";
const PASTES: &str = "switch-pastes";

pub(crate) mod child_cost;
pub use child_cost::ChildCost;

pub(crate) fn set_pastes(message: &mut Message, text_len: usize, pastes: &[std::ops::Range<usize>]) {
    let mut valid: Vec<[usize; 2]> = Vec::new();
    let mut prev_end = 0;
    for r in pastes {
        if r.start >= prev_end && r.start < r.end && r.end <= text_len {
            valid.push([r.start, r.end]);
            prev_end = r.end;
        }
    }
    if !valid.is_empty() {
        message.metadata.set_operation_note(PASTES, "ranges", json!(valid));
    }
}

pub(crate) fn pastes(message: &Message, text: &str) -> Vec<std::ops::Range<usize>> {
    let Some(list) = message.metadata.operation_note(PASTES, "ranges").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.len());
    let mut prev_end = 0;
    for pair in list {
        let Some(arr) = pair.as_array() else { continue };
        let (Some(start), Some(end)) = (arr.first().and_then(Value::as_u64), arr.get(1).and_then(Value::as_u64)) else {
            continue;
        };
        let (start, end) = (start as usize, end as usize);
        if start >= prev_end
            && start < end
            && end <= text.len()
            && text.is_char_boundary(start)
            && text.is_char_boundary(end)
        {
            out.push(start..end);
            prev_end = end;
        }
    }
    out
}

pub(crate) fn mark_fork_prefix(conversation: &mut Conversation) {
    for message in conversation.messages_mut() {
        if let Some(inference) = &mut message.metadata.inference {
            inference.provider_session_id = None;
        }
        if !inherited(message)
            && crate::news::is_news(message)
            && let Some(MessageContent::Text(t)) = message.content.first_mut()
        {
            t.text.insert_str(
                0,
                "Historical notice from the source session. Its task IDs do not refer to jobs in this fork.\n",
            );
        }
        message.metadata.set_operation_note(FORK_PREFIX, "inherited", json!(true));
    }
}

pub(crate) fn inherited(message: &Message) -> bool {
    message.metadata.operation_note(FORK_PREFIX, "inherited").and_then(Value::as_bool) == Some(true)
}

use crate::panics::{Held as _, Mutex};
use crate::subagents::ChildRecord;
use crate::tools::shells::Record;

struct Replay {
    loaded: LoadedHistory,
    work: Vec<Record>,
    users: u64,
    calls: [u32; 4],
    digest: ring::digest::Context,
    end: FileEnd,
    modified: Option<SystemTime>,
}

impl Replay {
    fn load(file: &mut File, path: &Path, active: bool) -> io::Result<Self> {
        let end = FileEnd::read(file)?;
        let before = file.metadata()?.modified().ok();
        let mut work = Vec::new();
        let mut users = 0;
        let mut calls = [0; 4];
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let loaded = read(file, &mut work, &mut users, &mut calls, &mut digest, path, active)?;
        let modified = before.filter(|b| file.metadata().and_then(|m| m.modified()).ok() == Some(*b));
        Ok(Self { loaded, work, users, calls, digest, end, modified })
    }
}

enum Reopening {
    Changed,
    Reading(std::sync::mpsc::Receiver<io::Result<Replay>>),
    Ready(Box<io::Result<Replay>>),
}

pub struct History {
    #[cfg(test)]
    pub(crate) verification_calls: std::sync::atomic::AtomicUsize,
    reopening: Mutex<Option<Reopening>>,
    environment: Option<(String, Option<String>)>,
    pub(crate) work: Mutex<Vec<Record>>,
    /// Which Task call started which subagent, as the file has it, for the session to take.
    pub(crate) children: Mutex<Vec<ChildRecord>>,
    /// Shared with the editor and plan tools. Never held during disk access.
    pub(crate) plan: Arc<Mutex<crate::plan::Plan>>,
    /// None only for a new, empty file.
    pub(crate) opening_limit: Mutex<Option<usize>>,
    /// The newest choice wins, even if an earlier write is still in flight.
    pending_limit: Mutex<Option<usize>>,
    /// Records of subagents that could not be written yet ([`Self::child`]).
    unsaved_children: Mutex<Vec<ChildRecord>>,
    /// Whether there are such, to ask without waiting for a write under way.
    children_unsaved: std::sync::atomic::AtomicBool,
    pub(crate) users: std::sync::atomic::AtomicU64,
    /// The model calls by kind since the user's last message (`session::Calls`), as the file's
    /// newest `native-budget` record has them.
    pub(crate) calls: Mutex<[u32; 4]>,
    path: PathBuf,
    session_id: String,
    cwd: String,
    model: String,
    catalogue: Mutex<String>,
    cost: Mutex<RecordedCost>,
    child_cost_run: Mutex<Option<(String, String)>>,
    costs: Mutex<CostQueue>,
    /// Who has the writer since a model change ([`Self::replaced_by`]).
    successor: std::sync::OnceLock<Arc<History>>,
    /// Whether the writer is this instance's, to ask without waiting for a write under way.
    writable: std::sync::atomic::AtomicBool,
    endpoint_name: Option<String>,
    endpoint_id: Option<String>,
    state: Mutex<State>,
    title: Mutex<Option<String>>,
    /// The title is a rename's, as far as this instance has read the file.
    user_title: std::sync::atomic::AtomicBool,
    /// When the model's title was last compared with the work.
    named: Mutex<Option<NameCheck>>,
    /// The notices about instruction files already shown in this session, by their keys.
    told: Mutex<Vec<String>>,
    /// Takes the endpoint's keys out of whatever is written (an error text may repeat one).
    /// Shared with the session, which adds each key it takes; the same one stays through a
    /// writer taken over or replaced, so a key used before stays out.
    redactor: Arc<std::sync::Mutex<crate::redact::Redactor>>,
    /// Writing a record that holds this fails, for tests.
    #[cfg(any(test, feature = "fake"))]
    pub(crate) broken: Mutex<Option<String>>,
}

/// What the chat held when its name was last compared with its work: how many prompts of the
/// user's own there were, and the newest compaction summary's id. In the `native-budget` record of
/// that request, where older versions read past it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NameCheck {
    pub(crate) prompts: u64,
    pub(crate) summary: Option<String>,
}

/// The type of a record of extra cost. Not [`OWN_TYPE`]: older versions take an operation of that
/// they do not know for damage, and skip any other type.
const COST_TYPE: &str = "native-cost";

/// The type of a record of a subagent (`ChildRecord`); its own for the same reason.
const CHILD_TYPE: &str = "native-child";
const LIMIT_TYPE: &str = "native-subagent-limit";
const PLAN_TYPE: &str = "native-plan";

fn read_plan(record: &Value, plan: &mut crate::plan::Plan) {
    let document = &record["plan"];
    if let (Some(revision), Some(text)) = (document["revision"].as_u64(), document["text"].as_str())
        && revision > plan.revision
        && text.len() <= crate::plan::MAX_BYTES
    {
        *plan = crate::plan::Plan { revision, text: text.into(), saved: true };
    }
}

fn plan_record(session: &str, plan: &crate::plan::Plan) -> Value {
    json!({"type": PLAN_TYPE, "sessionId": session, "plan": {"revision": plan.revision, "text": plan.text}})
}

/// Extra cost not written yet ([`History::queue_cost`]).
#[derive(Default)]
struct CostQueue {
    nanos: u64,
    incomplete: bool,
    /// How much of `nanos` no window shows yet ([`RecordedCost::unshown`]).
    unshown: u64,
    /// A worker writes it.
    writing: bool,
    /// Some could not be written.
    lost: bool,
}

#[derive(Default, Clone)]
struct RecordedCost {
    nanos: u64,
    /// Recorded without the window, which adds it to what it shows ([`History::take_unshown_cost`]).
    unshown: u64,
    estimated: bool,
    /// At least one recorded model call had no price.
    incomplete: bool,
    /// Detached costs copied into a fork, independent of the source's child files.
    inherited_children: Vec<child_cost::Charge>,
    /// Assistant usage records written before `native_cost_tracked` was stored.
    legacy: Vec<(String, crate::Usage)>,
}

impl RecordedCost {
    fn total(&self) -> (u64, Option<bool>) {
        let estimated = if self.incomplete {
            Some(false)
        } else if self.estimated {
            Some(true)
        } else {
            None
        };
        (self.nanos, estimated)
    }

    fn note(&mut self, nanos: Option<u64>) {
        match nanos {
            Some(nanos) => {
                self.nanos = self.nanos.saturating_add(nanos);
                self.estimated = true;
            }
            None => self.incomplete = true,
        }
    }
}

struct State {
    writer: Writer,
    file: File,
    parent: Option<String>,
    submissions: HashSet<String>,
    end: Option<FileEnd>,
    /// The expected end after our own failed append and its separating newline.
    separated: Option<FileEnd>,
    /// The current turn's model calls that came without a count, since the last one that had a
    /// count, as the file has them when it was read ([`History::uncounted`]).
    uncounted: u32,
    request_ms: u64,
    /// All that this instance read and wrote: the file as long as no other program touches it.
    digest: ring::digest::Context,
    /// The file's time after our last write, when the time before that write was ours too. A time
    /// that something else changed is not taken for ours: `None` until a comparison was made.
    modified: Option<SystemTime>,
    /// The comparison made, or under way, for the file's time it names.
    verification: Option<Verification>,
}

/// A comparison of the whole file with [`State::digest`], made off the thread that found the
/// file's time changed (`History::current`).
struct Verification {
    modified: Option<SystemTime>,
    done: Arc<Done>,
}

/// The outcome of a comparison, once it ended.
#[derive(Default)]
struct Done(Mutex<Option<bool>>, std::sync::Condvar);

impl Done {
    fn get(&self) -> Option<bool> {
        *self.0.lock().unwrap()
    }

    fn set(&self, same: bool) {
        *self.0.lock().unwrap() = Some(same);
        self.1.notify_all();
    }

    /// Waits for the outcome; `None` when `deadline` passed first.
    fn wait(&self, deadline: Instant) -> Option<bool> {
        let mut outcome = self.0.lock().unwrap();
        while outcome.is_none() {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (waited, _) = self.1.wait_timeout(outcome, deadline - now).unwrap_or_else(|e| e.into_inner());
            outcome = waited;
        }
        *outcome
    }
}

/// What the file is against this instance's copy of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Current {
    Same,
    Changed,
    /// The file's time moved and no write of ours explains it: the whole file is being compared.
    Checking,
}

// Use the same OS lock and writer transfer as #173, on the sidecar shared with headless.
#[derive(Clone)]
pub struct LockedWriter {
    path: PathBuf,
    _lock: Option<Arc<WriterFile>>,
}

struct WriterFile {
    _file: File,
}

#[cfg(not(windows))]
impl Drop for WriterFile {
    fn drop(&mut self) {
        // A Unix child may have inherited this descriptor just before exec.
        let _ = self._file.unlock();
    }
}

impl LockedWriter {
    /// True when this handle owns a real OS exclusive lock (not the unsupported-FS fallback).
    pub fn has_lock(&self) -> bool {
        self._lock.is_some()
    }

    /// Acquires ownership before the transcript is opened or modified.
    pub fn acquire(path: &Path) -> io::Result<Self> {
        Self::acquire_mode(path, lock_writer, true)
    }

    /// Like [`Self::acquire`], but refuses filesystems where exclusive locking is unsupported
    /// instead of falling back to an unlocked handle (L4).
    pub fn acquire_strict(path: &Path) -> io::Result<Self> {
        Self::acquire_mode(path, lock_writer, false)
    }

    #[cfg(test)]
    fn acquire_with(path: &Path, lock: impl FnOnce(&File) -> io::Result<()>) -> io::Result<Self> {
        Self::acquire_mode(path, lock, true)
    }

    fn acquire_mode(
        path: &Path,
        lock: impl FnOnce(&File) -> io::Result<()>,
        allow_unsupported: bool,
    ) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Never unlink this file. Two programs could then lock different files for one session.
        let sidecar = path.with_extension("lock");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(sidecar)
            .map_err(|error| io::Error::new(error.kind(), format!("Cannot open the session lock: {error}")))?;
        match lock(&file) {
            Ok(()) => {
                let host = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
                let mut owner = format!("process {}", std::process::id());
                if !host.is_empty() {
                    owner.push_str(&format!(" on {host}"));
                }
                let _ = file.set_len(0).and_then(|()| file.write_all(owner.as_bytes()));
                Ok(Self { path: path.into(), _lock: Some(Arc::new(WriterFile { _file: file })) })
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut owner = String::new();
                let _ = file.take(256).read_to_string(&mut owner);
                let detail = if owner.is_empty() { String::new() } else { format!(" ({owner})") };
                Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("This session is in use by another writer{detail}. Try again after it closes."),
                ))
            }
            Err(e) if allow_unsupported && locking_unsupported(&e) => Ok(Self { path: path.into(), _lock: None }),
            Err(e) if locking_unsupported(&e) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This folder does not support exclusive session file locks.",
            )),
            Err(e) => Err(e),
        }
    }
}

fn writer_busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "This session is open for writing elsewhere.")
}

#[cfg(not(windows))]
fn lock_writer(file: &File) -> io::Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(writer_busy()),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(windows)]
fn lock_writer(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
    // Leave the owner hint at the start of the sidecar readable.
    let mut at = OVERLAPPED {
        Anonymous: OVERLAPPED_0 { Anonymous: OVERLAPPED_0_0 { Offset: 0, OffsetHigh: 1 << 30 } },
        ..OVERLAPPED::default()
    };
    // SAFETY: the file handle is live, synchronous, and owns the lock until it closes.
    if unsafe {
        LockFileEx(file.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, 1, 0, &mut at)
    } != 0
    {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) { Err(writer_busy()) } else { Err(error) }
}

fn locking_unsupported(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    if matches!(error.raw_os_error(), Some(libc::ENOLCK | libc::ENOSYS)) {
        return true;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        if matches!(error.raw_os_error().map(|e| e as u32), Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED)) {
            return true;
        }
    }
    false
}

enum Writer {
    Active(LockedWriter),
    Busy(String),
    Closed,
}

impl Writer {
    fn check(&self) -> io::Result<()> {
        match self {
            Self::Active(_) => Ok(()),
            Self::Busy(why) => Err(io::Error::new(io::ErrorKind::WouldBlock, why.clone())),
            Self::Closed => Err(io::Error::other("This session's writer closed.")),
        }
    }
}

const TAIL_BYTES: usize = 128;

#[derive(Clone, PartialEq, Eq)]
struct FileEnd {
    len: u64,
    tail: Vec<u8>,
}

impl FileEnd {
    fn read(file: &mut File) -> io::Result<Self> {
        let len = file.metadata()?.len();
        Self::read_at(file, len)
    }

    fn read_at(file: &mut File, len: u64) -> io::Result<Self> {
        let start = len.saturating_sub(TAIL_BYTES as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = vec![0; (len - start) as usize];
        file.read_exact(&mut tail)?;
        Ok(Self { len, tail })
    }

    fn advance(&mut self, bytes: &[u8]) {
        self.len += bytes.len() as u64;
        let keep = TAIL_BYTES.saturating_sub(bytes.len());
        self.tail.drain(..self.tail.len().saturating_sub(keep));
        self.tail.extend_from_slice(&bytes[bytes.len().saturating_sub(TAIL_BYTES)..]);
    }

    /// Advance over complete records that do not change the conversation being summarized.
    fn with_metadata(&self, file: &mut File) -> io::Result<Option<Self>> {
        let len = file.metadata()?.len();
        if len < self.len || Self::read_at(file, self.len)? != *self {
            return Ok(None);
        }
        let mut end = self.clone();
        let mut reader = BufReader::new(file.take(len - self.len));
        let mut line = Vec::new();
        while end.len < len {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 || !line.ends_with(b"\n") {
                return Ok(None);
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                end.advance(&line);
                continue;
            }
            let record = match serde_json::from_slice::<Value>(&line) {
                Ok(record) => record,
                Err(_) if torn(&line) => {
                    end.advance(&line);
                    continue;
                }
                Err(_) => return Ok(None),
            };
            // A record that changes no message of the conversation: a title, a note on one, which
            // instruction notices were told, or background work of the ledger.
            let bookkeeping = (matches!(record["op"].as_str(), Some("note" | "told" | "untold"))
                && parse(&record).is_some())
                || (record["op"] == "work" && record["item"].is_object())
                || (record["op"] == "cost" && record["nanos"].is_u64())
                || (record["op"] == "initial-environment" && record["date"].is_string());
            let harmless = matches!(record["type"].as_str(), Some("ai-title" | "custom-title" | COST_TYPE))
                || (record["type"] == OWN_TYPE
                    && (!claude_switch_core::transcript::native_record_at(&record, end.len) || bookkeeping));
            if !harmless {
                return Ok(None);
            }
            end.advance(&line);
        }
        Ok(Some(end))
    }
}

fn moved() -> io::Error {
    io::Error::other("The session file changed. Reopen the conversation before compacting it.")
}

impl State {
    fn separate_tail(&mut self) -> io::Result<()> {
        let end = FileEnd::read(&mut self.file)?;
        if end.tail.last().is_some_and(|b| *b != b'\n') {
            // An older writer may be appending concurrently. Only append to the file.
            let before = self.file.metadata().and_then(|m| m.modified()).ok();
            self.file.write_all(b"\n")?;
            self.wrote(b"\n", before);
        }
        if let Some(separated) = self.separated.take()
            && self.file.metadata()?.len() >= separated.len
            && FileEnd::read_at(&mut self.file, separated.len)? == separated
        {
            self.end = Some(separated);
        }
        Ok(())
    }

    fn append(&mut self, bytes: &[u8], replacing: bool, broken: bool) -> io::Result<()> {
        if !replacing && let Some(end) = &self.end {
            let from = end.len;
            self.end = end.with_metadata(&mut self.file)?;
            // Records another program added that do not change the conversation (a title) are
            // part of the file this instance holds once our record follows them.
            if let Some(advanced) = &self.end
                && (1..=1 << 20).contains(&(advanced.len - from))
            {
                self.file.seek(SeekFrom::Start(from))?;
                let mut skipped = vec![0; (advanced.len - from) as usize];
                self.file.read_exact(&mut skipped)?;
                self.digest.update(&skipped);
                // An external append can share our last write's timestamp on Windows.
                // Recheck the whole file even when the clock did not advance.
                self.modified = None;
                self.verification = None;
            }
        }
        // The time before our write. The one after it is ours only when this was the time our
        // last write left: a time that something else changed stays to be compared.
        let before = self.file.metadata().and_then(|m| m.modified()).ok();
        let mut remaining = if broken { &bytes[..bytes.len() / 2] } else { bytes };
        let attempted = remaining.len();
        let result = (|| {
            while !remaining.is_empty() {
                match self.file.write(remaining) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => remaining = &remaining[n..],
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            if broken { Err(io::Error::other("the disk is full")) } else { self.file.flush() }
        })();
        if let Err(error) = result {
            let written = attempted - remaining.len();
            if written > 0
                && written < bytes.len()
                && let Some(mut separated) = self.end.clone()
            {
                separated.advance(&bytes[..written]);
                separated.advance(b"\n");
                self.separated = Some(separated);
            }
            self.wrote(&bytes[..written], before);
            return Err(error);
        }
        self.wrote(bytes, before);
        if let Some(end) = &mut self.end {
            let previous = end.clone();
            end.advance(bytes);
            if replacing && FileEnd::read_at(&mut self.file, end.len)? != *end {
                *end = previous;
                return Err(moved());
            }
        }
        Ok(())
    }

    /// `bytes` of ours are in the file: they are part of what this instance holds, and the file's
    /// time is ours when the time before the write was the one our last write left, or one a
    /// comparison confirmed. Otherwise the time stays unverified (`History::current` compares).
    fn wrote(&mut self, bytes: &[u8], before: Option<SystemTime>) {
        self.digest.update(bytes);
        let ours = before.is_some() && (before == self.modified || self.confirmed(before));
        self.verification = None;
        self.modified = if ours { self.file.metadata().and_then(|m| m.modified()).ok() } else { None };
    }

    /// Whether the whole file was found to be ours while its time was `at`.
    fn confirmed(&self, at: Option<SystemTime>) -> bool {
        self.verification.as_ref().is_some_and(|v| v.modified == at && v.done.get() == Some(true))
    }

    /// The file against this instance's copy, starting a comparison off this thread when only the
    /// time says it may have changed. Never reads the body here.
    fn inspect(&mut self, path: &Path) -> Current {
        let Ok(mut file) = File::open(path) else { return Current::Changed };
        let Ok(modified) = file.metadata().and_then(|m| m.modified()) else { return Current::Changed };
        // A different end is conclusive.
        if self.end.as_ref().is_some_and(|end| FileEnd::read(&mut file).ok().as_ref() != Some(end)) {
            return Current::Changed;
        }
        if self.modified == Some(modified) {
            return Current::Same;
        }
        if let Some(check) = &self.verification
            && check.modified == Some(modified)
        {
            return match check.done.get() {
                Some(true) => Current::Same,
                Some(false) => Current::Changed,
                None => Current::Checking,
            };
        }
        let expected = self.digest.clone().finish();
        let done: Arc<Done> = Arc::default();
        crate::runtime::get().spawn_blocking({
            let done = done.clone();
            move || {
                let same = (|| -> io::Result<bool> {
                    file.rewind()?;
                    let mut actual = ring::digest::Context::new(&ring::digest::SHA256);
                    let mut buf = [0u8; 65536];
                    loop {
                        let n = file.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        actual.update(&buf[..n]);
                    }
                    Ok(file.metadata()?.modified()? == modified && actual.finish().as_ref() == expected.as_ref())
                })();
                done.set(same.unwrap_or(false));
            }
        });
        self.verification = Some(Verification { modified: Some(modified), done });
        Current::Checking
    }
}

static CLOSING_PATHS: LazyLock<(Mutex<HashMap<PathBuf, usize>>, Condvar)> =
    LazyLock::new(|| (Mutex::new(HashMap::new()), Condvar::new()));

/// Maximum time an opening worker waits for an in-process session close on the same history file
/// before falling through to `LockedWriter::acquire`.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

fn close_key(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

/// Registers an in-process session close for a history file path so an immediate reopen waits
/// off the window thread for close to finish releasing the writer instead of opening read-only.
pub(crate) struct ClosingPath {
    key: PathBuf,
}

impl ClosingPath {
    pub(crate) fn enter(path: &Path) -> Self {
        let key = close_key(path);
        let (lock, _) = &*CLOSING_PATHS;
        *lock.lock().unwrap().entry(key.clone()).or_insert(0) += 1;
        Self { key }
    }
}

impl Drop for ClosingPath {
    fn drop(&mut self) {
        let (lock, cv) = &*CLOSING_PATHS;
        let mut map = lock.lock().unwrap();
        if let Some(count) = map.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&self.key);
                cv.notify_all();
            }
        }
    }
}

fn wait_for_close(path: &Path, limit: Duration) {
    let key = close_key(path);
    let (lock, cv) = &*CLOSING_PATHS;
    let deadline = Instant::now() + limit;
    let mut map = lock.lock().unwrap();
    while map.get(&key).copied().unwrap_or(0) > 0 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let (guard, _) = cv.wait_timeout(map, deadline - now).unwrap_or_else(|e| e.into_inner());
        map = guard;
    }
}

impl History {
    /// Copies a native transcript's effective conversation history (replaying any `cut` and
    /// `replace` operations, omitting live work ledgers and undone turns) into a new session file
    /// under its own exclusive writer lock. Refuses to overwrite an existing destination (L4).
    /// What the source spent stays, also on what was undone: each answer keeps its price, and the
    /// rest are charges of their own at the same place, so a branch of the copy costs the same too.
    pub fn copy_effective(
        source: &Path,
        target: &Path,
        session_id: &str,
        parent_session_id: &str,
        cwd: &Path,
        fallback_model: Option<&str>,
    ) -> io::Result<()> {
        let dir = target.parent().ok_or_else(|| io::Error::other("The copy has no history folder."))?;
        std::fs::create_dir_all(dir)?;
        // Acquire a real exclusive destination lock before touching the destination path;
        // refuse unsupported-lock filesystems instead of falling back to an unlocked writer (L4).
        let _writer_lock = LockedWriter::acquire_strict(target)?;
        if target.exists() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "The copy destination already exists."));
        }
        // Read source ONCE into a single stable snapshot so conversation replay and endpoint/usage
        // metadata come from the exact same bytes (Section 5: copy consistency).
        let meta = std::fs::symlink_metadata(source)?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "The source transcript is not a regular file."));
        }
        let snapshot = std::fs::read(source)?;
        let mut work = Vec::new();
        let mut users = 0;
        let mut calls = [0; 4];
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let mut cursor = std::io::Cursor::new(snapshot.as_slice());
        let loaded = read(&mut cursor, &mut work, &mut users, &mut calls, &mut digest, source, false)?;

        // Read coherent `(model, endpoint, endpoint_id)` and per-message usage from the SAME snapshot.
        let eff = claude_switch_core::native_history::read(std::io::Cursor::new(snapshot.as_slice()), || false)?;
        let model = eff.latest_endpoint.model.clone().unwrap_or_else(|| fallback_model.unwrap_or_default().to_owned());
        let endpoint_name = eff.latest_endpoint.endpoint.clone();
        let endpoint_id = eff.latest_endpoint.endpoint_id.clone();
        let usage_by_id: std::collections::HashMap<String, Value> = eff
            .messages
            .iter()
            .filter_map(|m| {
                let id = m.id.as_ref()?;
                let u = m.message.get("usage").filter(|u| u.is_object())?;
                Some((id.clone(), u.clone()))
            })
            .collect();

        let temporary = dir.join(format!(".copy-{}.tmp", uuid::Uuid::new_v4()));
        let mut output = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        let cwd_str = cwd.to_string_lossy().into_owned();
        let result = (|| {
            let mut charges = loaded.cost.inherited_children.clone();
            child_cost::collect(source, &loaded.children, None, &mut charges);
            child_cost::write(&mut output, session_id, &charges)?;
            if let Some((date, branch)) = &loaded.environment {
                let mut env_rec = json!({
                    "type": OWN_TYPE,
                    "op": "initial-environment",
                    "date": date,
                    "branch": branch,
                    "sessionId": session_id,
                    "parentSessionId": parent_session_id,
                });
                if let Some(name) = &endpoint_name {
                    env_rec["nativeEndpoint"] = json!(name);
                }
                if let Some(id) = &endpoint_id {
                    env_rec["nativeEndpointId"] = json!(id);
                }
                serde_json::to_writer(&mut output, &env_rec).map_err(io::Error::other)?;
                output.write_all(b"\n")?;
            } else if endpoint_name.is_some() || endpoint_id.is_some() {
                let mut env_rec = json!({
                    "type": OWN_TYPE,
                    "op": "initial-environment",
                    "date": now().split('T').next().unwrap_or_default(),
                    "branch": Value::Null,
                    "sessionId": session_id,
                    "parentSessionId": parent_session_id,
                });
                if let Some(name) = &endpoint_name {
                    env_rec["nativeEndpoint"] = json!(name);
                }
                if let Some(id) = &endpoint_id {
                    env_rec["nativeEndpointId"] = json!(id);
                }
                serde_json::to_writer(&mut output, &env_rec).map_err(io::Error::other)?;
                output.write_all(b"\n")?;
            }
            let mut parent_uuid: Option<String> = None;
            let mut payments = child_cost::payments(&snapshot);
            let mut next = 0;
            for msg in loaded.conversation.messages() {
                // What was paid before this message and is not on one the copy has goes before it.
                let mut paid = None;
                let place = payments[next..].iter().position(|p| p.message.is_some() && p.message == msg.id);
                if let Some(place) = place.map(|n| next + n) {
                    for payment in &mut payments[next..place] {
                        payment.write(&mut output, session_id)?;
                    }
                    paid = payments[place].charge.take();
                    next = place + 1;
                }
                let uuid = uuid::Uuid::new_v4().to_string();
                let mut rec = format_record(
                    session_id,
                    &cwd_str,
                    &model,
                    endpoint_name.as_deref(),
                    endpoint_id.as_deref(),
                    msg,
                    None,
                    &uuid,
                    parent_uuid.as_deref(),
                );
                if rec["type"] == "assistant"
                    && rec["message"]["usage"].is_null()
                    && let Some(id) = msg.id.as_deref()
                    && let Some(u) = usage_by_id.get(id)
                {
                    rec["message"]["usage"] = u.clone();
                }
                child_cost::keep(&mut rec, paid);
                serde_json::to_writer(&mut output, &rec).map_err(io::Error::other)?;
                output.write_all(b"\n")?;
                parent_uuid = Some(uuid);
            }
            for payment in &mut payments[next..] {
                payment.write(&mut output, session_id)?;
            }
            if loaded.plan.revision != 0 {
                serde_json::to_writer(&mut output, &plan_record(session_id, &loaded.plan)).map_err(io::Error::other)?;
                output.write_all(b"\n")?;
            }
            serde_json::to_writer(
                &mut output,
                &json!({
                    "type": OWN_TYPE,
                    "op": FORK_PREFIX,
                    "sessionId": session_id,
                    "parentSessionId": parent_session_id,
                }),
            )
            .map_err(io::Error::other)?;
            output.write_all(b"\n")?;
            output.sync_all()
        })();
        drop(output);
        let result = result.and_then(|()| publish_new_file(&temporary, target, |a, b| std::fs::hard_link(a, b)));
        let _ = std::fs::remove_file(temporary);
        result
    }

    /// Copy the journal before the selected prompt. A later compaction or undo must
    /// not rewrite the new session's prefix.
    pub fn fork_before(source: &Path, target: &Path, session: &str, prompt: &str) -> io::Result<()> {
        Self::branch_at(source, target, session, prompt, false)
    }

    /// A branch reopens a prompt for editing, or keeps a completed answer.
    pub fn branch_at(
        source: &Path,
        target: &Path,
        session: &str,
        prompt: &str,
        include_answer: bool,
    ) -> io::Result<()> {
        let mut input = BufReader::new(File::open(source)?);
        let dir = target.parent().ok_or_else(|| io::Error::other("The fork has no history folder."))?;
        std::fs::create_dir_all(dir)?;
        let temporary = dir.join(format!(".fork-{}.tmp", uuid::Uuid::new_v4()));
        let mut output = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        let result = (|| {
            let mut line = Vec::new();
            let mut offset = 0;
            let mut plan = crate::plan::Plan::empty();
            let mut children = Vec::new();
            let mut charges = Vec::new();
            let mut saw_fork = false;
            let cutoff = loop {
                line.clear();
                let read = input.read_until(b'\n', &mut line)? as u64;
                if read == 0 {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "The message is no longer in the journal."));
                }
                let at = offset;
                offset += read;
                let Ok(mut record) = serde_json::from_slice::<Value>(&line) else { continue };
                let kind = record["type"].as_str();
                let selected = record["native"]["id"].as_str() == Some(prompt);
                let end_here = selected && include_answer && kind == Some("assistant");
                if selected && kind == Some("user") {
                    break child_cost::time(&record).map(str::to_owned);
                }
                if let Some(charge) = child_cost::Charge::from_archive(&record) {
                    charges.push(charge);
                    continue;
                }
                if kind == Some(CHILD_TYPE) {
                    children.extend(<ChildRecord as serde::Deserialize>::deserialize(&record["child"]).ok());
                    continue;
                }
                if record["op"] == FORK_PREFIX {
                    saw_fork = true;
                    children.clear();
                }
                if kind == Some(PLAN_TYPE) {
                    if claude_switch_core::transcript::native_record_at(&record, at) {
                        read_plan(&record, &mut plan);
                    }
                    continue;
                }
                // What the session paid beside its answers up to here stays with the copy, as the
                // answers' own cost does.
                if kind == Some(COST_TYPE) || (kind == Some(OWN_TYPE) && record["op"] == "cost") {
                    record["type"] = json!(COST_TYPE);
                    record["sessionId"] = json!(session);
                    serde_json::to_writer(&mut output, &record).map_err(io::Error::other)?;
                    output.write_all(b"\n")?;
                    continue;
                }
                if !matches!(kind, Some("user" | "assistant" | OWN_TYPE)) {
                    continue;
                }
                // The live ledger is not the conversation's: the fork starts none of the source's
                // work and is told of none, as it goes on in the source.
                if record["op"] == "work" {
                    continue;
                }
                // A replacement counts only at the byte it was written for. Read as it was here,
                // it is read so in the fork: at its new place, or not at all.
                if let Some(written_for) = record["replacesAt"].as_u64() {
                    if written_for != at {
                        continue;
                    }
                    record["replacesAt"] = json!(output.stream_position()?);
                }
                record["sessionId"] = json!(session);
                serde_json::to_writer(&mut output, &record).map_err(io::Error::other)?;
                output.write_all(b"\n")?;
                if end_here {
                    break child_cost::time(&record).map(str::to_owned);
                }
            };
            // An inherited prefix's archive may follow the selected message. Also reject reuse of
            // the selected answer ID, since providers can reuse IDs after retries or Undo.
            while include_answer || !saw_fork {
                line.clear();
                if input.read_until(b'\n', &mut line)? == 0 {
                    break;
                }
                let Ok(record) = serde_json::from_slice::<Value>(&line) else { continue };
                if include_answer && record["native"]["id"].as_str() == Some(prompt) {
                    return Err(io::Error::other("This message ID occurs more than once."));
                }
                if !saw_fork {
                    charges.extend(child_cost::Charge::from_archive(&record));
                    saw_fork = record["op"] == FORK_PREFIX;
                }
            }
            charges.retain(|charge| charge.before(cutoff.as_deref()));
            child_cost::collect(source, &children, cutoff.as_deref(), &mut charges);
            child_cost::write(&mut output, session, &charges)?;
            if plan.revision != 0 {
                serde_json::to_writer(&mut output, &plan_record(session, &plan)).map_err(io::Error::other)?;
                output.write_all(b"\n")?;
            }
            serde_json::to_writer(&mut output, &json!({"type": OWN_TYPE, "op": FORK_PREFIX, "sessionId": session}))
                .map_err(io::Error::other)?;
            output.write_all(b"\n")?;
            output.sync_all()
        })();
        drop(output);
        // Publish only a complete fork, and refuse a destination already claimed by another tab.
        let result = result.and_then(|()| std::fs::hard_link(&temporary, target));
        let _ = std::fs::remove_file(temporary);
        result
    }

    /// The exact file path owned by this `History`.
    /// True when this `History` holds a real OS exclusive writer lock (not read-only, closed,
    /// or the unsupported-filesystem fallback).
    pub fn has_exclusive_lock(&self) -> bool {
        matches!(&self.state.lock().unwrap().writer, Writer::Active(w) if w.has_lock())
    }

    /// Simulates an unsupported-lock filesystem (`Writer::Active` with `_lock: None`) for tests.
    #[cfg(any(test, feature = "fake"))]
    pub fn drop_lock_for_test(&self) {
        if let Writer::Active(w) = &mut self.state.lock().unwrap().writer {
            w._lock = None;
        }
    }

    /// The file is in use until the guard is dropped, as while a slow disk takes a record.
    #[cfg(any(test, feature = "fake"))]
    pub fn in_use_for_test(&self) -> impl Sized + '_ {
        self.state.lock().unwrap()
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn fail_reopen_for_test(&self, fail: bool) {
        *self.broken.lock().unwrap() = fail.then(|| "reopen".into());
    }

    /// Reads the conversation, opening read-only if another writer owns the file. Only the
    /// writer may create the file or separate a line cut short by a crash from the next record.
    pub fn open(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        redactor: crate::redact::Redactor,
    ) -> io::Result<(History, Conversation)> {
        Self::open_mode(path, session_id, cwd, model, redactor, true, false)
    }

    /// Opens an existing history file without ever creating a new file on disk if it is missing
    /// (Blocker 3).
    pub fn open_existing(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        redactor: crate::redact::Redactor,
    ) -> io::Result<(History, Conversation)> {
        Self::open_mode(path, session_id, cwd, model, redactor, false, false)
    }

    /// Opens an existing history file requiring a real OS exclusive writer lock (Blocker 6).
    pub fn open_existing_strict(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        redactor: crate::redact::Redactor,
    ) -> io::Result<(History, Conversation)> {
        Self::open_mode(path, session_id, cwd, model, redactor, false, true)
    }

    fn open_mode(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        redactor: crate::redact::Redactor,
        create: bool,
        strict_lock: bool,
    ) -> io::Result<(History, Conversation)> {
        if !create && !path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("The session's history file is no longer on disk: {}", path.display()),
            ));
        }
        crate::runtime::waiting(|| wait_for_close(path, CLOSE_WAIT));
        if strict_lock {
            let writer = LockedWriter::acquire_strict(path)?;
            return Self::open_locked(path, session_id, cwd, model, Writer::Active(writer), redactor, create);
        }
        match LockedWriter::acquire(path) {
            Ok(writer) => Self::open_locked(path, session_id, cwd, model, Writer::Active(writer), redactor, create),
            Err(error) => {
                match Self::open_locked(path, session_id, cwd, model, Writer::Busy(error.to_string()), redactor, false)
                {
                    Err(read) if read.kind() == io::ErrorKind::NotFound => Err(error),
                    other => other,
                }
            }
        }
    }

    pub(crate) fn with_writer(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        writer: LockedWriter,
        redactor: crate::redact::Redactor,
    ) -> io::Result<(History, Conversation)> {
        if path != writer.path {
            return Err(io::Error::other("The writer belongs to a different session file."));
        }
        Self::open_locked(path, session_id, cwd, model, Writer::Active(writer), redactor, true)
    }

    fn open_locked(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        writer: Writer,
        redactor: crate::redact::Redactor,
        create: bool,
    ) -> io::Result<(History, Conversation)> {
        Self::open_replay(path, session_id, cwd, model, writer, redactor, create, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn open_replay(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        writer: Writer,
        redactor: crate::redact::Redactor,
        create: bool,
        replay: Option<Replay>,
    ) -> io::Result<(History, Conversation)> {
        let active = matches!(writer, Writer::Active(_));
        let mut file = if active {
            // Older writers can still append without the lock. The OS must choose EOF at write time.
            OpenOptions::new().read(true).append(true).create(create).open(path)?
        } else {
            File::open(path)?
        };
        let Replay { loaded, work, users, calls, digest, end, modified } = match replay {
            Some(replay) => {
                if replay.modified.is_none()
                    || replay.modified != file.metadata()?.modified().ok()
                    || FileEnd::read(&mut file)? != replay.end
                {
                    return Err(moved());
                }
                replay
            }
            None => Replay::load(&mut file, path, active)?,
        };
        let LoadedHistory {
            conversation,
            environment,
            parent,
            submissions,
            title,
            user_title,
            named,
            complete,
            uncounted,
            request_ms,
            told,
            cost,
            children,
            plan,
            limit,
        } = loaded;
        let mut state = State {
            writer,
            file,
            parent,
            submissions,
            uncounted,
            request_ms,
            end: complete.then(|| end.clone()),
            separated: None,
            digest,
            modified,
            verification: None,
        };
        if active {
            state.separate_tail()?;
            if complete {
                state.end = end.with_metadata(&mut state.file)?;
            }
        }
        let history = History {
            #[cfg(test)]
            verification_calls: Default::default(),
            reopening: Mutex::default(),
            environment,
            work: Mutex::new(work),
            children: Mutex::new(children),
            plan: Arc::new(Mutex::new(plan)),
            opening_limit: Mutex::new(limit.or((end.len != 0).then_some(crate::subagents::DEFAULT_LIMIT))),
            pending_limit: Mutex::default(),
            unsaved_children: Mutex::default(),
            children_unsaved: false.into(),
            users: users.into(),
            calls: Mutex::new(calls),
            path: path.to_path_buf(),
            session_id: session_id.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            model: model.into(),
            catalogue: Mutex::new(String::new()),
            cost: Mutex::new(cost),
            child_cost_run: Mutex::default(),
            costs: Default::default(),
            successor: Default::default(),
            writable: active.into(),
            endpoint_name: None,
            endpoint_id: None,
            state: Mutex::new(state),
            title: Mutex::new(title),
            user_title: user_title.into(),
            named: Mutex::new(named),
            told: Mutex::new(told),
            redactor: Arc::new(std::sync::Mutex::new(redactor)),
            #[cfg(any(test, feature = "fake"))]
            broken: Default::default(),
        };
        Ok((history, conversation))
    }

    pub(crate) fn writer_status(&self) -> io::Result<()> {
        self.state.lock().unwrap().writer.check()
    }

    /// Whether [`Self::writer_status`] is an error, as far as the last change of the writer says.
    /// Never waits.
    pub(crate) fn is_read_only(&self) -> bool {
        !self.writable.load(std::sync::atomic::Ordering::Acquire)
    }

    fn closed(&self, state: &mut State) {
        state.writer = Writer::Closed;
        self.writable.store(false, std::sync::atomic::Ordering::Release);
    }

    pub fn has_submission(&self, id: &str) -> bool {
        self.state.lock().unwrap().submissions.contains(id)
    }

    /// A reader may have received saved work from another window since opening the file.
    pub fn refresh_submissions(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        if matches!(state.writer, Writer::Busy(_)) {
            let mut file = File::open(&self.path)?;
            if let Some(old) = &state.end
                && old.with_metadata(&mut file)?.is_some()
            {
                return Ok(());
            }
            let (mut work, mut users) = (Vec::new(), 0);
            state.submissions.extend(
                read(
                    &mut file,
                    &mut work,
                    &mut users,
                    &mut [0; 4],
                    &mut ring::digest::Context::new(&ring::digest::SHA256),
                    &self.path,
                    false,
                )?
                .submissions,
            );
        }
        Ok(())
    }

    pub(crate) fn take_writer(
        &self,
        recover: impl FnOnce(&History, &mut Conversation) -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Conversation>> {
        let mut old = self.state.lock().unwrap();
        if matches!(old.writer, Writer::Busy(_)) {
            drop(old);
            crate::runtime::waiting(|| wait_for_close(&self.path, CLOSE_WAIT));
            old = self.state.lock().unwrap();
        }
        match old.writer {
            Writer::Active(_) => return Ok(None),
            Writer::Closed => old.writer.check()?,
            Writer::Busy(_) => {}
        }
        let writer = LockedWriter::acquire(&self.path)?;
        let (history, mut conversation) = Self::with_writer(
            &self.path,
            &self.session_id,
            Path::new(&self.cwd),
            &self.model,
            writer,
            Default::default(),
        )?;
        // The keys used before stay out: the file keeps the redactor it shares with its session.
        let history = history.keeping_out(self.redactor.clone());
        recover(&history, &mut conversation)?;
        self.users.store(history.users.into_inner(), std::sync::atomic::Ordering::Release);
        *self.calls.lock().unwrap() = history.calls.into_inner().unwrap();
        *self.work.lock().unwrap() = history.work.into_inner().unwrap();
        *self.children.lock().unwrap() = history.children.into_inner().unwrap();
        *self.plan.held() = history.plan.held().clone();
        *self.opening_limit.lock().unwrap() = history.opening_limit.into_inner().unwrap();
        *old = history.state.into_inner().unwrap();
        *self.title.lock().unwrap() = history.title.into_inner().unwrap();
        self.user_title.store(history.user_title.into_inner(), std::sync::atomic::Ordering::Release);
        *self.named.lock().unwrap() = history.named.into_inner().unwrap();
        *self.told.lock().unwrap() = history.told.into_inner().unwrap();
        {
            let mut cost = self.cost.lock().unwrap();
            let unshown = cost.unshown;
            *cost = RecordedCost { unshown, ..history.cost.into_inner().unwrap() };
        }
        self.writable.store(true, std::sync::atomic::Ordering::Release);
        Ok(Some(conversation))
    }

    /// Poll from the picker before taking the pending choice. Only the path travels
    /// to the worker, so closing or cancelling cannot leave a writer behind.
    pub fn prepare_reopen(&self, wake: crate::Wake) -> bool {
        use std::sync::mpsc;
        let mut pending = self.reopening.lock().unwrap();
        match pending.as_ref() {
            Some(Reopening::Ready(_)) => true,
            Some(Reopening::Reading(rx)) => {
                let result = match rx.try_recv() {
                    Ok(result) => result,
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(_) => Err(io::Error::other("Reading the conversation stopped.")),
                };
                *pending = Some(Reopening::Ready(Box::new(result)));
                true
            }
            None | Some(Reopening::Changed) => {
                let path = self.path.clone();
                let (tx, rx) = mpsc::channel();
                *pending = Some(Reopening::Reading(rx));
                crate::runtime::get().spawn_blocking(move || {
                    let result = crate::panics::caught_now(|| {
                        File::open(&path).and_then(|mut file| Replay::load(&mut file, &path, true))
                    })
                    .unwrap_or_else(|_| Err(io::Error::other("Reading the conversation stopped.")));
                    if tx.send(result).is_ok() {
                        wake();
                    }
                });
                false
            }
        }
    }

    /// The switch saved more of this session (for instance a completed job)
    /// after the worker read it. A fresh read can now include those records.
    pub fn replay_changed(&self) -> bool {
        matches!(*self.reopening.lock().unwrap(), Some(Reopening::Changed))
    }

    pub(crate) fn cancel_reopen(&self) {
        self.reopening.lock().unwrap().take();
    }

    pub(crate) fn replace_writer<T>(
        &self,
        model: &str,
        cwd: &Path,
        endpoint_name: Option<String>,
        endpoint_id: Option<String>,
        redactor: crate::redact::Redactor,
        replace: impl FnOnce(History, Conversation) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut old = self.state.lock().unwrap();
        old.writer.check()?;
        self.write_costs(&mut old);
        self.write_children(&mut old);
        if !self.write_plan(&mut old) {
            anyhow::bail!("Could not save the plan. Try the model change again.");
        }
        if self.pending_limit.lock().unwrap().is_some() {
            anyhow::bail!("Could not save the subagent limit. Try the model change again.");
        }
        #[cfg(any(test, feature = "fake"))]
        if self.broken.lock().unwrap().as_deref() == Some("reopen") {
            return Err(anyhow::anyhow!("simulated reopen failure"));
        }
        let Writer::Active(writer) = &old.writer else { unreachable!() };
        let expected =
            old.end.as_ref().ok_or_else(moved)?.with_metadata(&mut File::open(&self.path)?)?.ok_or_else(moved)?;
        let replay = match self.reopening.lock().unwrap().take() {
            Some(Reopening::Ready(result)) => Some((*result)?),
            _ => None,
        };
        if let Some(read) = &replay
            && read.end != expected
            && old.end.as_ref() == Some(&expected)
        {
            *self.reopening.lock().unwrap() = Some(Reopening::Changed);
            return Err(moved().into());
        }
        let (history, conversation) = Self::open_replay(
            &self.path,
            &self.session_id,
            cwd,
            model,
            Writer::Active(writer.clone()),
            redactor.clone(),
            false,
            replay,
        )?;
        if history.state.lock().unwrap().end.as_ref() != Some(&expected) {
            return Err(moved().into());
        }
        // The keys used before stay out under the new model, and the one given now from here on.
        self.redactor.held().also(&redactor);
        let history = history.keeping_out(self.redactor.clone()).with_endpoint(endpoint_name, endpoint_id);
        let new = replace(history, conversation)?;
        self.closed(&mut old);
        Ok(new)
    }

    /// `next` took the writer over in [`Self::replace_writer`]. What this instance is told of a cost
    /// after that goes to `next`, and so do the records of subagents that still wait.
    pub(crate) fn replaced_by(&self, next: Arc<History>) {
        let _ = self.successor.set(next.clone());
        // The caller holds this state's lock, so no record is queued here after this.
        let waiting = std::mem::take(&mut *self.unsaved_children.lock().unwrap());
        for record in &waiting {
            next.child(record);
        }
    }

    pub(crate) fn close_writer(&self) {
        let mut state = self.state.lock().unwrap();
        // After a model change what is queued here goes on to the next writer by whoever queued it.
        if self.successor.get().is_none() {
            self.write_costs(&mut state);
            self.write_children(&mut state);
            self.write_plan(&mut state);
        }
        self.closed(&mut state);
    }

    pub(crate) fn set_catalogue(&self, catalogue: &str) {
        let mut slot = self.catalogue.lock().unwrap();
        slot.clear();
        slot.push_str(catalogue);
    }

    /// Appends extra estimated cost (summary writer, goal reviewer, subagent, side question) so
    /// the session's cumulative cost survives model changes and reopens. Never waits for the file:
    /// a worker writes it, or whoever closes or replaces the writer first. `failed` runs on the
    /// worker when some of it could not be written ([`Self::take_lost_cost`]).
    pub(crate) fn queue_cost(self: &Arc<Self>, nanos: u64, failed: impl FnOnce() + Send + 'static) {
        self.queue_model_cost(Some(nanos), failed);
    }

    pub(crate) fn queue_model_cost(self: &Arc<Self>, price: Option<u64>, failed: impl FnOnce() + Send + 'static) {
        let mut costs = self.costs.lock().unwrap();
        costs.nanos = costs.nanos.saturating_add(price.unwrap_or(0));
        costs.incomplete |= price.is_none();
        if (costs.nanos == 0 && !costs.incomplete) || std::mem::replace(&mut costs.writing, true) {
            return;
        }
        drop(costs);
        let history = self.clone();
        crate::runtime::get().spawn_blocking(move || {
            loop {
                history.settle_costs();
                let mut costs = history.costs.lock().unwrap();
                if costs.nanos == 0 && !costs.incomplete {
                    costs.writing = false;
                    let lost = costs.lost;
                    drop(costs);
                    if lost {
                        failed();
                    }
                    return;
                }
            }
        });
    }

    /// Records a cost at once, on the caller's thread, that no window was told of: the one that
    /// shows this session takes it ([`Self::take_unshown_cost`]).
    pub(crate) fn charge(&self, nanos: u64) {
        {
            // Queued first: a close that has the file now writes it.
            let mut costs = self.costs.lock().unwrap();
            costs.nanos = costs.nanos.saturating_add(nanos);
            costs.unshown = costs.unshown.saturating_add(nanos);
        }
        self.settle_costs();
    }

    /// Writes what is queued, here or where the writer went.
    fn settle_costs(&self) {
        let mut state = self.state.lock().unwrap();
        if let (Writer::Closed, Some(next)) = (&state.writer, self.successor.get()) {
            drop(state);
            let (nanos, unshown, incomplete) = self.take_queued();
            {
                let mut costs = next.costs.lock().unwrap();
                costs.incomplete |= incomplete;
                costs.nanos = costs.nanos.saturating_add(nanos);
                costs.unshown = costs.unshown.saturating_add(unshown);
            }
            return next.settle_costs();
        }
        self.write_costs(&mut state);
    }

    fn take_queued(&self) -> (u64, u64, bool) {
        let mut costs = self.costs.lock().unwrap();
        (std::mem::take(&mut costs.nanos), std::mem::take(&mut costs.unshown), std::mem::take(&mut costs.incomplete))
    }

    /// What was recorded without the window and not taken yet.
    pub(crate) fn take_unshown_cost(&self) -> u64 {
        std::mem::take(&mut self.cost.lock().unwrap().unshown)
    }

    fn write_costs(&self, state: &mut State) {
        let (nanos, unshown, incomplete) = self.take_queued();
        if nanos == 0 && !incomplete {
            return;
        }
        let record = json!({"type": COST_TYPE, "nanos": nanos, "incomplete": incomplete,
            "sessionId": self.session_id, "timestamp": now()});
        let written = self.write(state, record, false).is_ok();
        // Under one lock with the total, so that a window that starts now has it once.
        let mut cost = self.cost.lock().unwrap();
        cost.unshown = cost.unshown.saturating_add(unshown);
        if !written {
            self.costs.lock().unwrap().lost = true;
            return;
        }
        cost.note(Some(nanos));
        cost.incomplete |= incomplete;
    }

    /// Whether extra cost was lost since the last call.
    pub(crate) fn take_lost_cost(&self) -> bool {
        std::mem::take(&mut self.costs.lock().unwrap().lost)
    }

    /// Aggregates legacy assistant usage records into `nanos` and `estimated` once (called on
    /// the history-opening worker so UI-thread publication is O(1) even for >1 GB transcripts).
    pub fn materialize_legacy_cost(&self, fallback_catalogue: &str) {
        let mut cost = self.cost.lock().unwrap();
        if cost.legacy.is_empty() {
            return;
        }
        let legacy = std::mem::take(&mut cost.legacy);
        for (model, usage) in legacy {
            cost.note(child_cost::price(fallback_catalogue, &model, &usage));
        }
    }

    /// Cumulative cost persisted in this session's journal. Legacy assistant records written
    /// before `native_cost_tracked` was stored are priced against `fallback_catalogue` (already
    /// materialized off the UI thread during session open).
    pub fn recorded_cost(&self, fallback_catalogue: &str) -> (u64, Option<bool>) {
        self.materialize_legacy_cost(fallback_catalogue);
        self.cost.lock().unwrap().total()
    }

    /// [`Self::recorded_cost`] for a window that starts to show it: all of it is shown then.
    pub(crate) fn opening_cost(&self, fallback_catalogue: &str) -> (u64, Option<bool>) {
        self.materialize_legacy_cost(fallback_catalogue);
        let mut cost = self.cost.lock().unwrap();
        cost.unshown = 0;
        cost.total()
    }

    pub(crate) fn read_child_costs(&self, records: &[ChildRecord], catalogue: &str) -> child_cost::Tally {
        let mut charges = self.cost.lock().unwrap().inherited_children.clone();
        child_cost::collect(self.path(), records, None, &mut charges);
        child_cost::Tally::read(&charges, catalogue)
    }

    /// [`Self::read_child_costs`] for a worker, as the journals can be large: they are read when it
    /// is called, and it holds neither this instance nor its writer. What is spent after this was
    /// made is left out: the session notes that itself.
    pub(crate) fn child_costs_until_now(
        &self,
        records: Vec<ChildRecord>,
        catalogue: String,
    ) -> impl FnOnce() -> child_cost::Tally + Send + use<> {
        let mut charges = self.cost.lock().unwrap().inherited_children.clone();
        let path = self.path().to_path_buf();
        let until = stamp(clock_ms());
        move || {
            child_cost::collect(&path, &records, None, &mut charges);
            charges.retain(|charge| charge.before(Some(&until)));
            child_cost::Tally::read(&charges, &catalogue)
        }
    }

    pub(crate) fn set_cost_run(&self, launch: Option<String>, call: String) {
        *self.child_cost_run.lock().unwrap() = launch.map(|launch| (launch, call));
    }

    /// A child's usage without an assistant row, such as its own summary or a rejected response.
    pub(crate) fn record_child_extra(&self, nanos: Option<u64>) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut record = json!({"type": COST_TYPE, "nanos": nanos, "sessionId": self.session_id,
            "nativeCostAt": stamp(clock_ms())});
        if let Some(run) = self.child_cost_run.lock().unwrap().as_ref() {
            record["nativeCostRun"] = json!(run);
        }
        self.write(&mut state, record, false)?;
        self.cost.lock().unwrap().note(nanos);
        Ok(())
    }

    pub(crate) fn with_endpoint(mut self, name: Option<String>, id: Option<String>) -> Self {
        self.endpoint_name = name;
        self.endpoint_id = id;
        self
    }

    /// Persists an explicit service/model selection independently of whether the next turn
    /// succeeds, fails with an API error, or is undone (Section 5).
    pub(crate) fn record_endpoint_selection(&self) -> io::Result<()> {
        if self.writer_status().is_err() {
            return Ok(());
        }
        let mut record = json!({
            "type": OWN_TYPE,
            "op": "endpoint-selected",
            "sessionId": self.session_id,
            "model": self.model,
        });
        if let Some(name) = &self.endpoint_name {
            record["nativeEndpoint"] = json!(name);
        }
        if let Some(id) = &self.endpoint_id {
            record["nativeEndpointId"] = json!(id);
        }
        self.write(&mut self.state.lock().unwrap(), record, false)
    }

    /// Whether the notice `key` was shown in this session before.
    pub(crate) fn remember_environment(&self, env: &mut crate::prompt::Environment) -> io::Result<()> {
        if let Some((date, branch)) = &self.environment {
            env.date.clone_from(date);
            env.branch.clone_from(branch);
            return Ok(());
        }
        let mut branch = json!(env.branch);
        self.redactor.held().json(&mut branch);
        env.branch = branch.as_str().map(str::to_owned);
        if self.writer_status().is_err() {
            return Ok(());
        }
        let mut record = json!({
            "type": OWN_TYPE, "op": "initial-environment", "date": env.date,
            "branch": branch, "sessionId": self.session_id,
        });
        if let Some(name) = &self.endpoint_name {
            record["nativeEndpoint"] = json!(name);
        }
        if let Some(id) = &self.endpoint_id {
            record["nativeEndpointId"] = json!(id);
        }
        self.write(&mut self.state.lock().unwrap(), record, false)
    }

    pub fn told(&self, key: &str) -> bool {
        self.told.lock().unwrap().iter().any(|k| k == key)
    }

    /// Every notice shown in this session before, by its key.
    pub fn told_keys(&self) -> Vec<String> {
        self.told.lock().unwrap().clone()
    }

    /// Remembers that the notices `keys` were shown.
    pub fn set_told(&self, keys: Vec<String>) -> io::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let record = json!({"type": OWN_TYPE, "op": "told", "timestamp": now(), "sessionId": self.session_id,
                            "keys": keys});
        self.write(&mut self.state.lock().unwrap(), record, false)?;
        self.told.lock().unwrap().extend(keys);
        Ok(())
    }

    /// Forgets that the notices `keys` were shown, so that one that comes again is told again.
    pub fn untold(&self, keys: Vec<String>) -> io::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let record = json!({"type": OWN_TYPE, "op": "untold", "timestamp": now(), "sessionId": self.session_id,
                            "keys": keys});
        self.write(&mut self.state.lock().unwrap(), record, false)?;
        let mut told = self.told.lock().unwrap();
        told.retain(|k| !keys.contains(k));
        Ok(())
    }

    /// Keeps `key` out of every record written from here on, whoever holds the file.
    pub(crate) fn protect(&self, key: &crate::Secret) {
        self.redactor.held().add(key);
    }

    /// What the file keeps out, to add to from a session that shares the file.
    pub(crate) fn shared(&self) -> Arc<std::sync::Mutex<crate::redact::Redactor>> {
        self.redactor.clone()
    }

    /// Writes with `redactor` from here on, shared with whoever holds it.
    pub(crate) fn keeping_out(mut self, redactor: Arc<std::sync::Mutex<crate::redact::Redactor>>) -> History {
        self.redactor = redactor;
        self
    }

    /// Whether the file still holds what this instance read and wrote. Its end and its time say
    /// so at once. A time that moved, and no write of ours explains, needs the whole file compared,
    /// off this thread: `Checking` until that ended, when asking again says [`Current::Same`] or
    /// [`Current::Changed`]. Never waits and never reads the body here.
    pub(crate) fn current(&self) -> Current {
        self.state.lock().unwrap().inspect(&self.path)
    }

    /// [`Self::current`], waiting for a comparison that is under way: automatic work goes on once
    /// the full check says the file is the same, and not before it said anything.
    pub(crate) fn verified(&self) -> bool {
        #[cfg(test)]
        self.verification_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let under_way = {
                let mut state = self.state.lock().unwrap();
                match state.inspect(&self.path) {
                    Current::Same => return true,
                    Current::Changed => return false,
                    Current::Checking => state.verification.as_ref().map(|v| v.done.clone()),
                }
            };
            // Once the comparison ended, look again; a file that could not be compared in time
            // counts as changed.
            if !under_way.is_some_and(|done| crate::runtime::waiting(|| done.wait(deadline)).is_some()) {
                return false;
            }
        }
    }

    /// The call budget (`session::Calls`), as a record of its own: the count goes on after a
    /// restart. `name` is for the call that compares the chat's name with its work.
    pub(crate) fn save_calls(
        &self,
        counts: [u32; 4],
        request_ms: Option<u64>,
        name: Option<&NameCheck>,
    ) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut record = json!({"type": "native-budget", "calls": counts.into_iter().map(u64::from).sum::<u64>(), "counts": counts, "parentUuid": state.parent});
        if let Some(ms) = request_ms {
            record["request_ms"] = json!(ms);
        }
        if let Some(check) = name {
            record["named"] = json!(check);
        }
        self.write(&mut state, record, false)?;
        if let Some(check) = name {
            self.set_name_check(Some(check.clone()));
        }
        Ok(())
    }

    /// When the chat's name was last compared with its work, if this version did that.
    pub(crate) fn name_check(&self) -> Option<NameCheck> {
        self.named.lock().unwrap().clone()
    }

    /// For this instance alone: the file keeps what the last request said.
    pub(crate) fn set_name_check(&self, check: Option<NameCheck>) {
        *self.named.lock().unwrap() = check;
    }

    pub(crate) fn opening_request_ms(&self) -> u64 {
        self.state.lock().unwrap().request_ms
    }

    /// A subagent started, went on or ended. A record that cannot be written waits: it is tried
    /// again with the next record or message, and before the writer closes or moves on. False
    /// while one waits.
    pub(crate) fn child(&self, child: &ChildRecord) -> bool {
        let mut state = self.state.lock().unwrap();
        if let (Writer::Closed, Some(next)) = (&state.writer, self.successor.get()) {
            drop(state);
            return next.child(child);
        }
        {
            let mut waiting = self.unsaved_children.lock().unwrap();
            // The newest record of a call says all: an older one written after it would undo it.
            waiting.retain(|old| !old.same_call(child));
            waiting.push(child.clone());
        }
        self.write_children(&mut state)
    }

    /// Read a closed source without taking its writer or repairing a torn tail.
    pub(crate) fn saved_plan(path: &Path, source_id: &str) -> io::Result<crate::plan::Plan> {
        let mut input = BufReader::new(File::open(path)?);
        let mut line = Vec::new();
        let mut offset = 0;
        let mut plan = crate::plan::Plan::empty();
        loop {
            line.clear();
            let start = offset;
            offset += input.read_until(b'\n', &mut line)? as u64;
            if !line.ends_with(b"\n") {
                break;
            }
            let Ok(record) = serde_json::from_slice::<Value>(&line) else { continue };
            if record["type"] == PLAN_TYPE && claude_switch_core::transcript::native_record_at(&record, start) {
                if record["sessionId"] != source_id {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "The plan belongs to another session."));
                }
                read_plan(&record, &mut plan);
            }
        }
        Ok(plan)
    }

    pub(crate) fn save_inherited_plan(&self, plan: &crate::plan::Plan) -> io::Result<()> {
        self.write(&mut self.state.held(), plan_record(&self.session_id, plan), false)
    }

    pub(crate) fn queue_plan(self: &Arc<Self>, wake: Option<crate::session::Wake>) {
        let file = self.clone();
        crate::runtime::get().spawn_blocking(move || {
            file.write_plan(&mut file.state.held());
            if let Some(wake) = wake {
                wake();
            }
        });
    }

    // The file lock orders saves with each other, model switches and close.
    // An edit during a write leaves a newer, still-unsaved revision for its worker.
    fn write_plan(&self, state: &mut State) -> bool {
        let plan = {
            let current = self.plan.held();
            if current.saved {
                return true;
            }
            current.clone()
        };
        let record = plan_record(&self.session_id, &plan);
        if self.write(state, record, false).is_err() {
            if state.writer.check().is_ok() {
                let _ = state.separate_tail();
            }
            return false;
        }
        let mut current = self.plan.held();
        current.saved = current.revision == plan.revision;
        current.saved
    }

    pub(crate) fn queue_limit(self: &Arc<Self>, limit: usize, failed: impl FnOnce() + Send + 'static) {
        *self.pending_limit.lock().unwrap() = Some(limit);
        let file = self.clone();
        crate::runtime::get().spawn_blocking(move || {
            let saved = file.write_children(&mut file.state.lock().unwrap());
            if !saved {
                failed();
            }
        });
    }

    fn write_children(&self, state: &mut State) -> bool {
        // Close and model switch also come through here, possibly before the worker.
        let pending = self.pending_limit.lock().unwrap().take();
        let mut saved = true;
        if let Some(limit) = pending {
            let record = json!({"type": LIMIT_TYPE, "sessionId": self.session_id, "limit": limit});
            if self.write(state, record, false).is_err() {
                self.pending_limit.lock().unwrap().get_or_insert(limit);
                let _ = state.separate_tail();
                saved = false;
            }
        }
        let mut waiting = self.unsaved_children.lock().unwrap();
        waiting.retain(|child| {
            let record = json!({"type": CHILD_TYPE, "sessionId": self.session_id, "child": child});
            let failed = self.write(state, record, false).is_err();
            if failed {
                // What a write cut short left would read as another program's change, and stop
                // the subagent itself.
                let _ = state.separate_tail();
            }
            failed
        });
        saved &= waiting.is_empty();
        self.children_unsaved.store(!saved, std::sync::atomic::Ordering::Release);
        saved
    }

    pub(crate) fn children_unsaved(&self) -> bool {
        self.children_unsaved.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn work(&self, item: &Record) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.writer.check()?;
        let mut record = json!({"type": OWN_TYPE, "op":"work", "sessionId": self.session_id, "item": item});
        // Masked with every key the session has used: the redactor is the one it shares.
        let redactor = self.redactor.held().clone();
        if let (Some(archive), Some(name)) = (&item.archive, &item.file)
            && !archive.save(&self.path, name)?
        {
            // Keep 'at' so notices and BashOutput report the missing prefix.
            record["item"]["file"] = Value::Null;
        }
        if let Value::String(output) = &mut record["item"]["output"] {
            redactor.output(output);
        }
        self.write(&mut state, record, false)
    }

    fn write(&self, state: &mut State, record: Value, replacing: bool) -> io::Result<()> {
        self.write_prefixed(state, None, record, replacing)
    }
    fn write_prefixed(
        &self,
        state: &mut State,
        mut prefix: Option<Value>,
        mut record: Value,
        replacing: bool,
    ) -> io::Result<()> {
        state.writer.check()?;
        state.separate_tail()?;
        if replacing {
            let end = state.end.as_ref().ok_or_else(moved)?;
            let end = end.with_metadata(&mut File::open(&self.path)?)?.ok_or_else(moved)?;
            if FileEnd::read(&mut state.file)? != end {
                return Err(moved());
            }
            // If another append wins the race after the check, replay skips this replacement.
            record["replacesAt"] = json!(end.len);
            state.end = Some(end);
        }
        #[cfg(any(test, feature = "fake"))]
        let broken = self.broken.lock().unwrap().as_ref().is_some_and(|b| {
            record.to_string().contains(b) || prefix.as_ref().is_some_and(|p| p.to_string().contains(b))
        });
        #[cfg(not(any(test, feature = "fake")))]
        let broken = false;
        let mut line = Vec::new();
        {
            let redactor = self.redactor.held();
            redactor.json(&mut record);
            // A key learned while a plan waited for the writer can expand its text.
            // Never acknowledge a revision that replay would skip.
            if record["type"] == PLAN_TYPE
                && record["plan"]["text"].as_str().is_some_and(|text| text.len() > crate::plan::MAX_BYTES)
            {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Masked plan exceeds 64 KiB"));
            }
            if let Some(first) = &mut prefix {
                redactor.json(first);
                serde_json::to_writer(&mut line, first).map_err(io::Error::other)?;
                line.push(b'\n');
            }
        }
        serde_json::to_writer(&mut line, &record).map_err(io::Error::other)?;
        line.push(b'\n');
        // A model switch checkpoints running shells under the publication gate.
        // Carry precisely those redacted records into the worker's replay. Any
        // other change still invalidates it when the writer is transferred.
        if record["type"] == OWN_TYPE
            && record["op"] == "work"
            && let Some(Reopening::Ready(result)) = self.reopening.lock().unwrap().as_mut()
            && let Ok(replay) = result.as_mut()
            && state.end.as_ref() == Some(&replay.end)
            && state.modified.is_some()
            && state.modified == replay.modified
        {
            state.append(&line, replacing, broken)?;
            replay.end.advance(&line);
            replay.digest.update(&line);
            replay.modified = state.modified;
            replay.work.push(work_record(&record["item"], &self.path));
            return Ok(());
        }
        state.append(&line, replacing, broken)
    }

    /// The session's title: a rename's (`custom-title`) before the model's (`ai-title`).
    pub fn title(&self) -> Option<String> {
        self.title.lock().unwrap().clone()
    }

    /// Saves the model's title as Claude Code does, an `ai-title` record: Switch's session reader
    /// shows it, and a rename still comes first.
    pub fn set_title(&self, title: &str) -> io::Result<()> {
        let record = json!({"type": "ai-title", "aiTitle": title, "sessionId": self.session_id});
        self.write(&mut self.state.lock().unwrap(), record, false)?;
        self.title.lock().unwrap().get_or_insert_with(|| title.to_owned());
        Ok(())
    }

    /// Whether the user named the chat, as far as this instance has read the file.
    pub(crate) fn user_title(&self) -> bool {
        self.user_title.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The same, with what another window or program has added to the file since. A file that
    /// cannot be read counts as named: its name stays.
    pub(crate) fn find_user_title(&self) -> bool {
        let found = self.user_title() || self.titles(0).map_or(true, |(custom, ..)| custom.is_some());
        self.user_title.fetch_or(found, std::sync::atomic::Ordering::AcqRel);
        found
    }

    /// The last rename and the last title of the model's in the file from byte `from` on, and where
    /// its last whole line ends.
    fn titles(&self, from: u64) -> io::Result<(Option<String>, Option<String>, u64)> {
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(from))?;
        let mut reader = BufReader::new(file);
        let (mut custom, mut ai, mut end) = (None, None, from);
        let mut line = Vec::new();
        loop {
            line.clear();
            reader.read_until(b'\n', &mut line)?;
            if !line.ends_with(b"\n") {
                return Ok((custom, ai, end));
            }
            end += line.len() as u64;
            // Only a short line can be a title: the rest is not parsed.
            if line.len() > 64 * 1024 || !line.windows(7).any(|w| w == b"-title\"") {
                continue;
            }
            let Ok(record) = serde_json::from_slice::<Value>(&line) else { continue };
            let title = |key: &str| record[key].as_str().filter(|t| !t.trim().is_empty()).map(str::to_owned);
            match record["type"].as_str() {
                Some("custom-title") => custom = title("customTitle").or(custom),
                Some("ai-title") => ai = title("aiTitle").or(ai),
                _ => {}
            }
        }
    }

    /// Puts the model's `title` in place of its `old` one, unless the user named the chat, the file
    /// is not as this instance left it, or `wanted` no longer holds just before the write.
    pub(crate) fn update_title(&self, old: &str, title: &str, wanted: impl FnOnce() -> bool) -> io::Result<()> {
        // A custom title can have arrived through a different window since open.
        let (custom, ai, read) = self.titles(0)?;
        let mut state = self.state.lock().unwrap();
        // The turn that runs can have written since, and so can another window.
        let (custom_since, ai_since, _) = self.titles(read)?;
        if custom.or(custom_since).is_some() {
            self.user_title.store(true, std::sync::atomic::Ordering::Release);
            return Err(moved());
        }
        let end = FileEnd::read(&mut state.file)?;
        if ai_since.or(ai).as_deref() != Some(old)
            || self.title().as_deref() != Some(old)
            || state.end.as_ref() != Some(&end)
            || !wanted()
        {
            return Err(moved());
        }
        self.write(&mut state, json!({"type":"ai-title","aiTitle":title,"sessionId":self.session_id}), false)?;
        *self.title.lock().unwrap() = Some(title.to_owned());
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether a summary can still apply to this instance's conversation.
    pub fn is_current(&self) -> io::Result<bool> {
        let state = self.state.lock().unwrap();
        if state.writer.check().is_err() {
            return Ok(false);
        }
        let Some(end) = &state.end else { return Ok(false) };
        match File::open(&self.path) {
            Ok(mut file) => Ok(end.with_metadata(&mut file)?.is_some()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Of the current turn's model calls, how many came without a count since the last one that
    /// had a count, as the file had them when it was last read. For a session opened again while
    /// its calls wait for an answer: the turn goes on, and the gateway's sum over it is still
    /// shared out over its calls.
    pub fn uncounted(&self) -> u32 {
        self.state.lock().unwrap().uncounted
    }

    /// One whole message, with the usage of the model call that wrote it, if any.
    pub fn message(&self, message: &Message, usage: Option<&ProviderUsage>) -> io::Result<()> {
        self.prefixed(None, message, usage)
    }

    /// A notice released by a user prompt and that prompt share a single
    /// append and retry boundary. Never publish the notice alone on failure.
    pub(crate) fn prefixed(
        &self,
        notice: Option<&Message>,
        message: &Message,
        usage: Option<&ProviderUsage>,
    ) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let first = notice.map(|_| uuid::Uuid::new_v4().to_string());
        let uuid = uuid::Uuid::new_v4().to_string();
        let prefix = notice.zip(first.as_deref()).map(|(m, id)| {
            let mut record = self.record(m, None, id, state.parent.as_deref());
            record["before"] = json!(uuid);
            record
        });
        let record = self.record(message, usage, &uuid, first.as_deref().or(state.parent.as_deref()));
        let recorded_nanos = record["native_cost_nanos"].as_u64();
        let tracked = record["native_cost_tracked"] == true;
        self.write_prefixed(&mut state, prefix, record, message.is_compaction_summary())?;
        state.parent = Some(uuid);
        if let Some(id) = submission_id(message) {
            state.submissions.insert(id.to_owned());
        }
        if tracked {
            self.cost.lock().unwrap().note(recorded_nanos);
        }
        self.write_children(&mut state);
        self.write_plan(&mut state);
        Ok(())
    }

    /// An undo names the first discarded prompt, whose local id is unique.
    pub(crate) fn cut(&self, id: &str) -> io::Result<()> {
        let record = json!({"type":OWN_TYPE,"timestamp":now(),"sessionId":self.session_id,"op":"cut","before":id});
        self.write(&mut self.state.lock().unwrap(), record, true)
    }

    /// A change to messages already written (notes, patches, visibility, a replaced history).
    pub fn change(&self, effect: &ConversationEffect) -> io::Result<()> {
        let change = match effect {
            ConversationEffect::AppendMessage(m) => return self.message(m, None),
            ConversationEffect::ReplaceConversation(c) => json!({"op": "replace", "conversation": c}),
            ConversationEffect::PatchToolRequestMeta { tool_call_id, patch } => {
                json!({"op": "patch", "tool_call_id": tool_call_id, "patch": patch})
            }
            ConversationEffect::SetMessageOperationNote { message_id, operation, key, value } => {
                json!({"op": "note", "message_id": message_id, "operation": operation, "key": key, "value": value})
            }
            ConversationEffect::SetMessageVisibility { message_id, user_visible, agent_visible } => {
                json!({"op": "visibility", "message_id": message_id, "user_visible": user_visible, "agent_visible": agent_visible})
            }
        };
        let mut state = self.state.lock().unwrap();
        let mut record = json!({"type": OWN_TYPE, "timestamp": now(), "sessionId": self.session_id});
        record.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        let replacing = matches!(effect, ConversationEffect::ReplaceConversation(_));
        self.write(&mut state, record, replacing)
    }

    fn record(&self, message: &Message, usage: Option<&ProviderUsage>, uuid: &str, parent: Option<&str>) -> Value {
        let mut record = format_record(
            &self.session_id,
            &self.cwd,
            &self.model,
            self.endpoint_name.as_deref(),
            self.endpoint_id.as_deref(),
            message,
            usage,
            uuid,
            parent,
        );
        record["nativeCostAt"] = json!(stamp(clock_ms()));
        if message.role == Role::Assistant
            && let Some(u) = usage.filter(|u| crate::event::counted(u))
        {
            if let Some(run) = self.child_cost_run.lock().unwrap().as_ref() {
                record["nativeCostRun"] = json!(run);
            }
            let catalogue = self.catalogue.lock().unwrap().clone();
            if !catalogue.is_empty() {
                record["native_cost_tracked"] = json!(true);
                let calls = message
                    .metadata
                    .operation_note("native", "usage-calls")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(1);
                let u = crate::Usage::from_provider(u, calls);
                if let Some(nanos) = child_cost::price(&catalogue, &self.model, &u) {
                    record["native_cost_nanos"] = json!(nanos);
                }
            }
        }
        record
    }
}

#[allow(clippy::too_many_arguments)]
fn format_record(
    session_id: &str,
    cwd: &str,
    model: &str,
    endpoint_name: Option<&str>,
    endpoint_id: Option<&str>,
    message: &Message,
    usage: Option<&ProviderUsage>,
    uuid: &str,
    parent: Option<&str>,
) -> Value {
    let mut native = serde_json::to_value(message).expect("a message serializes");
    let native_obj = native.as_object_mut().unwrap();
    let timestamp = timestamp(message.created);
    let hidden = !message.metadata.user_visible || !message.metadata.agent_visible;
    let error = message.content.iter().any(|c| matches!(c, MessageContent::Error(_)));
    if hidden {
        return json!({"type": OWN_TYPE, "uuid": uuid, "parentUuid": parent, "timestamp": timestamp,
                      "sessionId": session_id, "native": native});
    }
    let mut blocks = Vec::new();
    let mut kept = Vec::new();
    for content in &message.content {
        match claude_block(content) {
            Some(block) => {
                kept.push(json!({"cc": blocks.len()}));
                blocks.push(block);
            }
            None => kept.push(serde_json::to_value(content).expect("content serializes")),
        }
    }
    native_obj.insert("content".into(), Value::Array(kept));
    let role = if message.role == Role::Assistant { "assistant" } else { "user" };
    let mut body = json!({"role": role, "content": blocks});
    if error {
        // Claude Code's own shape for a failed call, which its readers skip as an answer.
        let text: Vec<String> =
            message.content.iter().filter_map(|c| c.as_error().map(|e| e.message.clone())).collect();
        body["content"] = json!([{"type": "text", "text": format!("API Error: {}", text.join("\n"))}]);
    }
    if role == "assistant" {
        body["model"] = json!(model);
        if let Some(id) = &message.id {
            body["id"] = json!(id);
        }
        if let Some(u) = usage.filter(|u| crate::event::counted(u)) {
            body["usage"] = claude_usage(u);
        }
    }
    let mut record = json!({
        "type": role, "uuid": uuid, "parentUuid": parent, "timestamp": timestamp,
        "sessionId": session_id, "cwd": cwd, "isSidechain": false, "userType": "external",
        "version": "claude-switch-native", "message": body, "native": native,
    });
    if role == "assistant" {
        if let Some(name) = endpoint_name {
            record["nativeEndpoint"] = json!(name);
        }
        if let Some(id) = endpoint_id {
            record["nativeEndpointId"] = json!(id);
        }
    }
    if let Some([block]) = record["message"]["content"].as_array().map(Vec::as_slice)
        && let Some(patch) = block.get("switchStructuredPatch")
    {
        record["toolUseResult"] = json!({"structuredPatch":patch});
    }
    if crate::news::tells_of_work(message) {
        // As Claude Code marks one: Switch's readers do not take it for the user's words.
        record["origin"] = json!({"kind": "task-notification"});
    }
    if error {
        record["isApiErrorMessage"] = json!(true);
    }
    record
}

fn clock_ms() -> u64 {
    SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn stamp(ms: u64) -> String {
    let mut stamp = timestamp((ms / 1000) as i64);
    stamp.truncate(stamp.len() - 4);
    stamp.push_str(&format!("{:03}Z", ms % 1000));
    stamp
}

fn now() -> String {
    timestamp(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0),
    )
}

/// Seconds since 1970 as Claude Code writes its timestamps (`2026-12-19T00:00:00.000Z`).
/// Unix seconds as Claude Code writes a record's time (`2026-12-19T08:33:20.000Z`).
pub fn timestamp(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Claude Code counts input without the cached part; oi-kit counts it all. A cache count the
/// endpoint did not give is left out, not written as none.
fn claude_usage(u: &ProviderUsage) -> Value {
    let n = |v: Option<i64>| v.unwrap_or(0).max(0);
    let (read, write) = (n(u.usage.cache_read_input_tokens), n(u.usage.cache_write_input_tokens));
    let mut out = json!({
        "input_tokens": (n(u.usage.input_tokens) - read - write).max(0),
        "output_tokens": n(u.usage.output_tokens),
    });
    if let Some(reasoning) = u.usage.reasoning_tokens {
        out["reasoning_tokens"] = json!(reasoning);
    }
    if u.usage.cache_read_input_tokens.is_some() {
        out["cache_read_input_tokens"] = json!(read);
    }
    if u.usage.cache_write_input_tokens.is_some() {
        out["cache_creation_input_tokens"] = json!(write);
    }
    out
}

/// The block in Claude Code's shape, when it has one and maps back to the same content.
fn claude_block(content: &MessageContent) -> Option<Value> {
    match content {
        MessageContent::Text(t) if t.annotations.is_none() && t.meta.is_none() => {
            Some(json!({"type": "text", "text": t.text}))
        }
        MessageContent::Thinking(t) => {
            Some(json!({"type": "thinking", "thinking": t.thinking, "signature": t.signature}))
        }
        MessageContent::RedactedThinking(t) => Some(json!({"type": "redacted_thinking", "data": t.data})),
        // A picture the user sent, as Claude Code writes one (M2 P8).
        MessageContent::Image(i) if i.annotations.is_none() && i.meta.is_none() => {
            Some(json!({"type": "image", "source": {"type": "base64", "media_type": i.mime_type, "data": i.data}}))
        }
        MessageContent::ToolRequest(r) if r.metadata.is_none() && r.tool_meta.is_none() => {
            let call = r.tool_call.as_ref().ok()?;
            if call.meta.is_some() || call.input_responses.is_some() {
                return None;
            }
            Some(json!({"type": "tool_use", "id": r.id, "name": call.name,
                        "input": Value::Object(call.arguments.clone().unwrap_or_default())}))
        }
        MessageContent::ToolResponse(r) if r.metadata.is_none() => {
            let result = r.tool_result.as_ref().ok()?;
            // Keep the ordinary tool_result block readable to older versions and to
            // transcript readers. Other metadata still needs the lossless fallback.
            let patch = result.meta.as_ref().and_then(|meta| meta.0.get("switch/structuredPatch"));
            let exit_code = match &result.meta {
                Some(meta) if meta.0.len() == 1 && patch.is_some() => None,
                None => None,
                Some(meta) if meta.0.len() == 1 => Some(meta.0.get(crate::shown::EXIT_CODE)?.as_i64()?),
                _ => return None,
            };
            if result.structured_content.is_some() || result.is_error.is_none() {
                return None;
            }
            let mut parts = Vec::new();
            for c in &result.content {
                let t = c.as_text()?;
                if t.annotations.is_some() || t.meta.is_some() {
                    return None;
                }
                parts.push(json!({"type": "text", "text": t.text}));
            }
            let mut block =
                json!({"type": "tool_result", "tool_use_id": r.id, "content": parts, "is_error": result.is_error});
            if let Some(patch) = patch {
                block["switchStructuredPatch"] = patch.clone();
            }
            if let Some(code) = exit_code {
                block["switchExitCode"] = code.into();
            }
            Some(block)
        }
        _ => None,
    }
}

/// The content block back from Claude Code's shape.
fn from_claude_block(block: &Value) -> Option<MessageContent> {
    let s = |k: &str| block[k].as_str().map(str::to_string);
    Some(match block["type"].as_str()? {
        "text" => MessageContent::text(s("text")?),
        "thinking" => MessageContent::thinking(s("thinking")?, s("signature").unwrap_or_default()),
        "redacted_thinking" => MessageContent::redacted_thinking(s("data")?),
        "image" if block["source"]["type"] == "base64" => {
            let source = &block["source"];
            MessageContent::image(source["data"].as_str()?, source["media_type"].as_str()?)
        }
        "tool_use" => {
            let mut call = CallToolRequestParams::new(s("name")?);
            if let Value::Object(input) = &block["input"] {
                call = call.with_arguments(input.clone());
            }
            MessageContent::tool_request(s("id")?, Ok(call))
        }
        "tool_result" => {
            let parts: Vec<ContentBlock> = block["content"]
                .as_array()?
                .iter()
                .map(|p| p["text"].as_str().map(ContentBlock::text))
                .collect::<Option<_>>()?;
            let mut result =
                if block["is_error"] == true { CallToolResult::error(parts) } else { CallToolResult::success(parts) };
            if let Some(patch) = block.get("switchStructuredPatch") {
                result.meta.get_or_insert_default().0.insert("switch/structuredPatch".into(), patch.clone());
            }
            if let Some(code) = block["switchExitCode"].as_i64() {
                result.meta.get_or_insert_default().0.insert(crate::shown::EXIT_CODE.into(), code.into());
            }
            MessageContent::tool_response(s("tool_use_id")?, Ok(result))
        }
        _ => return None,
    })
}

/// The message a record holds, or the change it makes.
enum Line {
    Cut(String),
    Message(Message),
    Change(ConversationEffect),
    ForkPrefix,
    Other,
}

fn parse(record: &Value) -> Option<Line> {
    if record["type"] == OWN_TYPE {
        if !record["native"].is_null() {
            return serde_json::from_value(record["native"].clone()).ok().map(Line::Message);
        }
        let s = |k: &str| record[k].as_str().map(str::to_string);
        let change = match record["op"].as_str()? {
            // The headless writer records the folder before announcing the session.
            "start" if s("sessionId").is_some() && s("cwd").is_some() => return Some(Line::Other),
            "cut" => return Some(Line::Cut(s("before")?)),
            FORK_PREFIX => return Some(Line::ForkPrefix),
            "replace" => {
                ConversationEffect::ReplaceConversation(serde_json::from_value(record["conversation"].clone()).ok()?)
            }
            "patch" => ConversationEffect::PatchToolRequestMeta {
                tool_call_id: s("tool_call_id")?,
                patch: record["patch"].clone(),
            },
            "note" => ConversationEffect::SetMessageOperationNote {
                message_id: s("message_id")?,
                operation: s("operation")?,
                key: s("key")?,
                value: record["value"].clone(),
            },
            "visibility" => ConversationEffect::SetMessageVisibility {
                message_id: s("message_id")?,
                user_visible: record["user_visible"].as_bool()?,
                agent_visible: record["agent_visible"].as_bool()?,
            },
            // Which instruction notices were shown: no message of the conversation.
            "told" | "untold" if record["keys"].is_array() => return Some(Line::Other),
            _ => return None,
        };
        return Some(Line::Change(change));
    }
    if record["type"] != "user" && record["type"] != "assistant" {
        return Some(Line::Other);
    }
    let mut native = record["native"].as_object()?.clone();
    let blocks = record["message"]["content"].as_array().cloned().unwrap_or_default();
    let error = record["isApiErrorMessage"] == true;
    let content: Vec<Value> = native
        .get("content")?
        .as_array()?
        .iter()
        .map(|c| match c.get("cc").and_then(Value::as_u64) {
            Some(i) if !error => serde_json::to_value(from_claude_block(blocks.get(i as usize)?)?).ok(),
            Some(_) => None,
            None => Some(c.clone()),
        })
        .collect::<Option<_>>()?;
    native.insert("content".into(), Value::Array(content));
    serde_json::from_value(Value::Object(native)).ok().map(Line::Message)
}

/// What [`read`] gives back: the visible conversation, the last record's uuid, the submission
/// ids the file recorded, the title, whether every record was understood, and the current turn's
/// model calls that came without a count.
struct LoadedHistory {
    environment: Option<(String, Option<String>)>,
    conversation: Conversation,
    parent: Option<String>,
    submissions: HashSet<String>,
    title: Option<String>,
    user_title: bool,
    named: Option<NameCheck>,
    complete: bool,
    uncounted: u32,
    request_ms: u64,
    /// The notices about instruction files shown before, by their keys.
    told: Vec<String>,
    cost: RecordedCost,
    children: Vec<ChildRecord>,
    plan: crate::plan::Plan,
    limit: Option<usize>,
}

/// The conversation of a session file nobody writes any more (an ended subagent's), read without
/// taking its writer.
pub(crate) fn conversation(path: &Path) -> io::Result<Conversation> {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    read(&mut File::open(path)?, &mut Vec::new(), &mut 0, &mut [0; 4], &mut digest, path, false).map(|h| h.conversation)
}

pub(crate) fn submission_id(message: &Message) -> Option<&str> {
    // The program's notice of background work is not a submission of the user's.
    if message.role == Role::User && !message.is_tool_response() && !crate::news::is_news(message) {
        message.id.as_deref()
    } else {
        None
    }
}

fn torn(line: &[u8]) -> bool {
    // IgnoredAny validates JSON using serde_json's iterative scanner, with no nested Value
    // to deserialize or drop. Validate UTF-8 separately for strings the scanner skips.
    !std::str::from_utf8(line).is_ok_and(|text| serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok())
}

fn hard_link_unsupported(err: &io::Error) -> bool {
    if matches!(err.kind(), io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied) {
        return true;
    }
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(libc::EXDEV | libc::EOPNOTSUPP | libc::ENOSYS | libc::EPERM | libc::EMLINK)) {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(1 | 17 | 50)) {
        // ERROR_INVALID_FUNCTION (1), ERROR_NOT_SAME_DEVICE (17), ERROR_NOT_SUPPORTED (50)
        return true;
    }
    false
}

/// Publishes `temporary` to `target` without ever overwriting an existing file: prefers
/// `hard_link`, falling back to exclusive creation (`create_new(true)`) + copy + `sync_all` when
/// the filesystem lacks hard-link support (Section 5: copy publication).
fn publish_new_file(
    temporary: &Path,
    target: &Path,
    link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match link(temporary, target) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(err),
        Err(err) if hard_link_unsupported(&err) => {
            let mut dst = OpenOptions::new().write(true).create_new(true).open(target)?;
            let copied = (|| -> io::Result<()> {
                let mut src = File::open(temporary)?;
                io::copy(&mut src, &mut dst)?;
                dst.sync_all()
            })();
            if let Err(copy_err) = copied {
                drop(dst);
                let _ = std::fs::remove_file(target);
                return Err(copy_err);
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn work_record(item: &Value, path: &Path) -> Record {
    let mut item = <Record as serde::Deserialize>::deserialize(item).unwrap_or_else(|_| Record::unreadable(item));
    if let Some(name) = &item.file {
        item.archive = crate::tools::shells::archive::Archive::open(path, name).ok();
    }
    item
}

/// Reads the visible conversation and records whether replay omitted any unreadable work. Sums
/// all it read into `digest` and takes the call budget from the file's newest record of it.
fn read<R: Read + Seek>(
    file: &mut R,
    work: &mut Vec<Record>,
    users: &mut u64,
    calls: &mut [u32; 4],
    digest: &mut ring::digest::Context,
    path: &Path,
    writer: bool,
) -> io::Result<LoadedHistory> {
    file.seek(SeekFrom::Start(0))?;
    let mut environment = None;
    let mut reader = BufReader::new(&mut *file);
    let mut conversation = Conversation::empty();
    let mut parent = None;
    // Replacements (including a committed undo) can remove prompts from the visible history.
    let mut submissions = HashSet::new();
    // A notice of background work written before the message that releases it, to pair on a
    // short write.
    let mut prefix: Option<(String, Message)> = None;
    let (mut custom, mut ai) = (None::<String>, None);
    let mut named = None;
    // Whether each message's answer kept a count, as the conversation grows.
    let mut counted: Vec<bool> = Vec::new();
    let mut request_ms = None;
    let mut line = Vec::new();
    let mut offset = 0;
    let mut understood = true;
    let mut told: Vec<String> = Vec::new();
    let mut cost = RecordedCost::default();
    let mut children: Vec<ChildRecord> = Vec::new();
    let mut limit = None;
    let mut plan = crate::plan::Plan::empty();
    loop {
        line.clear();
        let start = offset;
        offset += reader.read_until(b'\n', &mut line)? as u64;
        if offset == start {
            break;
        }
        digest.update(&line);
        let complete = line.last() == Some(&b'\n');
        if !complete && !writer {
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let record = match serde_json::from_slice::<Value>(&line) {
            Ok(record) if record.is_object() => record,
            Err(_) if torn(&line) => {
                work.extend(Record::torn(&line));
                continue;
            }
            _ => {
                understood = false;
                continue;
            }
        };
        if !claude_switch_core::transcript::native_record_at(&record, start) {
            continue;
        }
        if let Some(uuid) = record["uuid"].as_str() {
            parent = Some(uuid.to_string());
        }
        match (record["type"].as_str(), record["customTitle"].as_str(), record["aiTitle"].as_str()) {
            (Some("custom-title"), Some(t), _) => custom = Some(t.to_owned()),
            (Some("ai-title"), _, Some(t)) => ai = Some(t.to_owned()),
            _ => {}
        }
        if record["type"] == OWN_TYPE && record["op"] == "initial-environment" {
            environment =
                record["date"].as_str().map(|date| (date.to_owned(), record["branch"].as_str().map(str::to_owned)));
            continue;
        }
        if record["type"] == OWN_TYPE && record["op"] == "endpoint-selected" {
            continue;
        }
        if record["type"] == "native-budget"
            && let Some(n) = record["calls"].as_u64()
        {
            if let Some(ms) = record["request_ms"].as_u64() {
                request_ms = Some(ms);
            }
            named = <NameCheck as serde::Deserialize>::deserialize(&record["named"]).ok().or(named);
            *calls =
                serde_json::from_value(record["counts"].clone()).unwrap_or([n.min(u32::MAX as u64) as u32, 0, 0, 0]);
        }
        if record["type"] == OWN_TYPE && record["op"] == "work" {
            // One that cannot be read changes no message, but what became of its work is not known.
            work.push(work_record(&record["item"], path));
            continue;
        }
        if record["type"] == PLAN_TYPE {
            read_plan(&record, &mut plan);
            continue;
        }
        if record["type"] == LIMIT_TYPE {
            if let Some(n) = record["limit"].as_u64()
                && (1..=crate::subagents::MAX_LIMIT as u64).contains(&n)
            {
                limit = Some(n as usize);
            }
            continue;
        }
        if let Some(charge) = child_cost::Charge::from_archive(&record) {
            cost.inherited_children.push(charge);
            continue;
        }
        if record["type"] == CHILD_TYPE {
            children.extend(<ChildRecord as serde::Deserialize>::deserialize(&record["child"]).ok());
            continue;
        }
        // The second form was written for a while before the first.
        if record["type"] == COST_TYPE || (record["type"] == OWN_TYPE && record["op"] == "cost") {
            match child_cost::unpriced(&record) {
                Some(usage) => cost.legacy.push(usage),
                None => cost.note(record["nanos"].as_u64()),
            }
            cost.incomplete |= record["incomplete"] == true;
            continue;
        }
        if record["type"] == OWN_TYPE && record["op"] == "told" {
            told.extend(record["keys"].as_array().into_iter().flatten().filter_map(|k| Some(k.as_str()?.to_owned())));
        }
        if record["type"] == OWN_TYPE && record["op"] == "untold" {
            let passed: Vec<&str> =
                record["keys"].as_array().into_iter().flatten().filter_map(|k| k.as_str()).collect();
            told.retain(|k| !passed.contains(&k.as_str()));
        }
        match parse(&record) {
            Some(Line::Message(mut m)) => {
                // A short write can leave a whole notice and only half of the submission that
                // releases it. Ignore that prefix.
                if let Some((id, notice)) = prefix.take()
                    && record["uuid"].as_str() == Some(&id)
                {
                    conversation.push(notice);
                    counted.push(false);
                }
                if let Some(id) = record["before"].as_str()
                    && crate::news::is_news(&m)
                {
                    prefix = Some((id.to_owned(), m));
                    continue;
                }
                if let Some(id) = submission_id(&m) {
                    submissions.insert(id.to_owned());
                }
                *users += u64::from(crate::news::own(&m));
                let usage = &record["message"]["usage"];
                let has_count = record["type"] == "assistant"
                    && ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                        .iter()
                        .any(|field| usage[field].as_i64().is_some_and(|n| n > 0));
                // An older writer can append to a new file. Mark an unsplit count as
                // unknown so opening cannot fall back to a measurement from before it.
                if has_count && m.metadata.operation_note("native", "context").is_none() {
                    m.metadata.set_operation_note("native", "context", Value::Null);
                }
                crate::session::command::restore_local_call(conversation.messages().last(), &mut m);
                counted.push(has_count);
                conversation.push(m);
                if child_cost::priced(&record) {
                    cost.note(record["native_cost_nanos"].as_u64());
                } else {
                    cost.legacy.extend(child_cost::unpriced(&record));
                }
            }
            // An undo made final: the message it names and what follows are gone for good.
            Some(Line::Cut(id)) => {
                if let Some(at) = conversation.messages().iter().position(|m| m.id.as_ref() == Some(&id)) {
                    conversation = Conversation::new_unvalidated(conversation.messages()[..at].iter().cloned());
                    counted.truncate(at);
                }
            }
            Some(Line::Change(mut effect)) => {
                if let ConversationEffect::ReplaceConversation(replacement) = &mut effect {
                    // Old compaction hid the whole prefix. Recover its original
                    // visibility before projection, recall or an undo can see it.
                    // Deliberately private records and block audiences stay private.
                    let old = conversation.messages();
                    let legacy = |messages: &[Message]| {
                        messages.windows(2).rposition(|pair| {
                            pair[0].is_compaction_summary() && crate::compaction::legacy_continuation(&pair[1])
                        })
                    };
                    if let Some(end) = legacy(replacement.messages()).or_else(|| legacy(old)) {
                        for (i, m) in replacement.messages_mut().iter_mut().take(end).enumerate() {
                            if m.is_user_visible()
                                && !m.is_agent_visible()
                                && old.get(i).is_none_or(|prior| prior.id == m.id && prior.is_agent_visible())
                            {
                                m.metadata.agent_visible = true;
                            }
                        }
                    }
                    counted = replacement
                        .messages()
                        .iter()
                        .map(|m| {
                            m.metadata.usage.as_ref().is_some_and(|u| {
                                [u.input_tokens, u.output_tokens, u.cache_read_tokens, u.cache_write_tokens]
                                    .into_iter()
                                    .flatten()
                                    .any(|n| n > 0)
                            })
                        })
                        .collect();
                }
                crate::store::apply(&mut conversation, &effect);
            }
            Some(Line::ForkPrefix) => {
                // Older forks copied ledger entries before this marker.
                work.clear();
                children.clear();
                *calls = [0; 4];
                mark_fork_prefix(&mut conversation);
            }
            None if matches!(record["type"].as_str(), Some("user" | "assistant" | OWN_TYPE)) => {
                understood = false;
            }
            _ => {}
        }
    }
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest)?;
    digest.update(&rest);
    prefer_saved_results(&mut conversation, &mut counted);
    let uncounted = uncounted_in_turn(&conversation, &counted);
    // An older build stores no request clock, also when it goes on with a chat that has one, and a
    // fork has none of its source's. The newest kept answer then tells of the later request. The
    // newest, not the latest: the clock may have moved back since an earlier one.
    let answered_ms = conversation
        .messages()
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant && !m.is_compaction_summary())
        .map_or(0, |m| (m.created.max(0) as u64).saturating_mul(1000));
    let request_ms = request_ms.unwrap_or(0).max(answered_ms);
    Ok(LoadedHistory {
        request_ms,
        conversation,
        environment,
        parent,
        submissions,
        user_title: custom.as_ref().is_some_and(|t| !t.trim().is_empty()),
        // A chat without a name is asked for one again.
        named: named.filter(|_| custom.is_some() || ai.is_some()),
        title: custom.or(ai),
        complete: understood,
        uncounted,
        told,
        cost,
        children,
        plan,
        limit,
    })
}

fn parse_claude_usage(usage: &Value) -> Option<crate::Usage> {
    if !usage.is_object() {
        return None;
    }
    let u = |k: &str| usage[k].as_i64().map(|v| v.max(0) as u64);
    let uncached = u("input_tokens").unwrap_or(0);
    let output = u("output_tokens").unwrap_or(0);
    let cache_read = u("cache_read_input_tokens");
    let cache_write = u("cache_creation_input_tokens");
    let input = uncached.saturating_add(cache_read.unwrap_or(0)).saturating_add(cache_write.unwrap_or(0));
    (input > 0 || output > 0).then_some(crate::Usage {
        input,
        output,
        reasoning: u("reasoning_tokens"),
        cache_read,
        cache_write,
        calls: 1,
    })
}
/// Of the current turn's model calls, how many came without a count since the last one that had a
/// count; `counted` says of each message whether its answer kept one. The gateway gives zeros for
/// an answer that ends in tool calls and the sum of the turn's calls with its last answer, so a
/// turn that waits for an answer when the session is closed needs this to read that sum.
fn uncounted_in_turn(conversation: &Conversation, counted: &[bool]) -> u32 {
    let messages = conversation.messages();
    // As in oi-kit's kickoff lookup, prefer the user's message over an agent-only prompt,
    // but steering already belongs to the active turn.
    let kickoff = |m: &Message| m.role == Role::User && !m.is_tool_response() && !m.metadata.steer;
    let Some(start) = messages
        .iter()
        .rposition(|m| kickoff(m) && m.is_user_visible())
        .or_else(|| messages.iter().rposition(|m| kickoff(m) && m.is_agent_visible()))
    else {
        return 0;
    };
    let mut n = 0;
    for (i, m) in messages.iter().enumerate().skip(start) {
        if m.role == Role::Assistant && m.is_agent_visible() {
            n = if counted.get(i).copied().unwrap_or(false) { 0 } else { n + 1 };
        }
    }
    n
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    fn reopen(messages: &[Message], usage: &[Value]) -> u32 {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let path = dir.join("history.jsonl");
        let (history, _) = History::open(&path, "session", &dir, "model", Default::default()).unwrap();
        for (i, m) in messages.iter().enumerate() {
            let mut record = history.record(m, None, &i.to_string(), None);
            if let Some(u) = usage.get(i).filter(|u| u.is_object()) {
                record["message"]["usage"] = u.clone();
            }
            history.write(&mut history.state.lock().unwrap(), record, false).unwrap();
        }
        drop(history);
        let (history, _) = History::open(&path, "session", &dir, "model", Default::default()).unwrap();
        let n = history.uncounted();
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
        n
    }

    #[test]
    fn all_zero_legacy_usage_does_not_end_the_uncounted_run() {
        let messages = [Message::user().with_text("Start."), Message::assistant().with_text("Working.")];
        let usage = |n| {
            [
                Value::Null,
                json!({"input_tokens": 0, "output_tokens": 0, "cache_creation_input_tokens": 0, "cache_read_input_tokens": n}),
            ]
        };
        assert_eq!(reopen(&messages, &usage(0)), 1);
        assert_eq!(reopen(&messages, &usage(10)), 0);
    }

    #[test]
    fn reopening_counts_from_the_turn_start_before_steering() {
        let messages = [
            Message::user().with_text("Previous turn."),
            Message::assistant().with_text("Finished."),
            Message::user().with_text("Start."),
            Message::assistant().with_text("Working."),
            Message::user().with_text("Continue.").with_steer(),
            Message::assistant().with_text("Still working."),
        ];
        assert_eq!(reopen(&messages, &[]), 2);
    }
}

#[cfg(test)]
mod fork_tests {
    use super::*;

    #[test]
    fn branching_at_an_answer_includes_it_but_no_later_prompt() {
        let dir = std::env::temp_dir().join(format!("cs-answer-{}", uuid::Uuid::new_v4()));
        let path = dir.join("original.jsonl");
        let target = dir.join("branch.jsonl");
        let (source, _) = History::open(&path, "original", &dir, "test", Default::default()).unwrap();
        let mut reply = Message::assistant().with_text("First answer");
        reply.id = Some("answer".into());
        for message in [Message::user().with_text("First question"), reply, Message::user().with_text("Later")] {
            source.message(&message, None).unwrap();
        }
        History::branch_at(&path, &target, "branch", "answer", true).unwrap();
        let (fork, prefix) = History::open(&target, "branch", &dir, "test", Default::default()).unwrap();
        assert_eq!(prefix.messages().len(), 2);
        assert_eq!(prefix.messages()[1].id.as_deref(), Some("answer"));
        let mut duplicate = Message::user().with_text("Reused ID");
        duplicate.id = Some("answer".into());
        source.message(&duplicate, None).unwrap();
        let ambiguous = dir.join("ambiguous.jsonl");
        assert!(History::branch_at(&path, &ambiguous, "second", "answer", true).is_err());
        assert!(!ambiguous.exists());
        drop((source, fork));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_torn_line_after_an_answer_does_not_hide_later_message_ids() {
        let dir = std::env::temp_dir().join(format!("cs-torn-{}", uuid::Uuid::new_v4()));
        let path = dir.join("original.jsonl");
        let target = dir.join("branch.jsonl");
        let (source, _) = History::open(&path, "original", &dir, "test", Default::default()).unwrap();
        let mut reply = Message::assistant().with_text("First answer");
        reply.id = Some("answer".into());
        source.message(&Message::user().with_text("Question"), None).unwrap();
        source.message(&reply, None).unwrap();
        let before = std::fs::read(&path).unwrap();
        source.message(&Message::user().with_text("Later 🦀"), None).unwrap();
        let records = std::fs::read(&path).unwrap();
        source.message(&reply, None).unwrap();
        drop(source);
        let all = std::fs::read(&path).unwrap();
        let cut = records.iter().position(|&b| b == 0xf0).unwrap() + 1;
        let mut damaged = records[..cut].to_vec();
        damaged.push(b'\n');
        damaged.extend_from_slice(&records[before.len()..]);
        std::fs::write(&path, &damaged).unwrap();
        History::branch_at(&path, &target, "branch", "answer", true).unwrap();
        let (fork, prefix) = History::open(&target, "branch", &dir, "test", Default::default()).unwrap();
        assert_eq!(prefix.messages().len(), 2);
        assert_eq!(prefix.messages()[1].id.as_deref(), Some("answer"));
        drop(fork);
        damaged.extend_from_slice(&all[records.len()..]);
        std::fs::write(&path, &damaged).unwrap();
        let ambiguous = dir.join("ambiguous.jsonl");
        let err = History::branch_at(&path, &ambiguous, "second", "answer", true).unwrap_err();
        assert!(err.to_string().contains("more than once"));
        assert!(!ambiguous.exists());
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_fork_restores_the_context_at_the_prompt_even_after_compaction() {
        let dir = std::env::temp_dir().join(format!("cs-fork-{}", uuid::Uuid::new_v4()));
        let original = dir.join("original.jsonl");
        let before = dir.join("before.jsonl");
        let after = dir.join("after.jsonl");
        let (source, _) = History::open(&original, "original", &dir, "test", Default::default()).unwrap();
        let mut first = Message::user().with_text("First question");
        first.id = Some("one".into());
        let mut reply = Message::assistant().with_text("First answer");
        reply.metadata.inference = Some(oi_kit_provider_types::conversation::message::InferenceMetadata {
            provider: "fixture".into(),
            requested_model: "test".into(),
            resolved_model: None,
            provider_session_id: Some("original-provider-process".into()),
        });
        let mut second = Message::user().with_text("Second question");
        second.id = Some("two".into());
        for message in [&first, &reply, &second] {
            source.message(message, None).unwrap();
        }
        let compacted = crate::compaction::compacted(&[first, reply, second], "Earlier summary");
        source.change(&ConversationEffect::ReplaceConversation(compacted)).unwrap();
        let mut third = Message::user().with_text("Third question");
        third.id = Some("three".into());
        source.message(&third, None).unwrap();

        let original_bytes = std::fs::read(&original).unwrap();
        History::fork_before(&original, &before, "before", "two").unwrap();
        History::fork_before(&original, &after, "after", "three").unwrap();
        assert!(std::fs::read_to_string(&before).unwrap().contains("\"sessionId\":\"before\""));
        let (fork, prefix) = History::open(&before, "before", &dir, "test", Default::default()).unwrap();
        assert_eq!(prefix.messages().len(), 2);
        assert_eq!(prefix.messages()[1].as_concat_text(), "First answer");
        assert!(prefix.messages().iter().all(|m| m.metadata.agent_visible));
        assert!(prefix.messages().iter().all(inherited));
        assert!(prefix.messages()[1].metadata.inference.as_ref().unwrap().provider_session_id.is_none());
        let (after_fork, prefix) = History::open(&after, "after", &dir, "test", Default::default()).unwrap();
        assert!(prefix.messages().iter().any(|m| m.is_compaction_summary()));
        assert!(prefix.messages().iter().all(|m| m.id.as_deref() != Some("three")));
        assert!(History::fork_before(&original, &before, "ignored", "one").is_err());
        assert!(std::fs::read(&original).unwrap() == original_bytes);
        drop((source, fork, after_fork));
        // Each file's writer lock is a sidecar next to it.
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A replacement counts only at the byte it was written for: one that another writer's record
    /// moved, which its own file no longer reads, is left out of a fork too.
    #[test]
    fn a_fork_inherits_messages_without_the_goal_budget() {
        let dir = std::env::temp_dir().join(format!("cs-fork-budget-{}", uuid::Uuid::new_v4()));
        let original = dir.join("original.jsonl");
        let fork = dir.join("fork.jsonl");
        let (source, _) = History::open(&original, "source", &dir, "test", Default::default()).unwrap();
        for id in ["one", "two"] {
            let mut message = Message::user().with_text(id);
            message.id = Some(id.into());
            source.message(&message, None).unwrap();
            source.save_calls([1, 2, 3, 4], None, None).unwrap();
        }
        drop(source);
        History::fork_before(&original, &fork, "fork", "two").unwrap();
        assert!(std::fs::read_to_string(&original).unwrap().contains("native-budget"));
        assert!(!std::fs::read_to_string(&fork).unwrap().contains("native-budget"));
        let (file, prefix) = History::open(&fork, "fork", &dir, "test", Default::default()).unwrap();
        assert_eq!(prefix.messages().len(), 1);
        drop(file);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_fork_leaves_out_a_replacement_that_no_longer_counts() {
        let dir = std::env::temp_dir().join(format!("cs-fork-moved-{}", uuid::Uuid::new_v4()));
        let original = dir.join("original.jsonl");
        let fork = dir.join("fork.jsonl");
        let (source, _) = History::open(&original, "moved", &dir, "test", Default::default()).unwrap();
        let mut first = Message::user().with_text("First question");
        first.id = Some("one".into());
        source.message(&first, None).unwrap();
        let whole = std::fs::read(&original).unwrap();
        let compacted = crate::compaction::compacted(&[first.clone()], "Earlier summary");
        source.change(&ConversationEffect::ReplaceConversation(compacted)).unwrap();
        drop(source);
        // Another writer's record landed between the replacement's check and its write.
        let with_it = std::fs::read(&original).unwrap();
        let mut moved = whole.clone();
        moved.extend_from_slice(b"{\"type\":\"ai-title\",\"aiTitle\":\"Late title\",\"sessionId\":\"moved\"}\n");
        moved.extend_from_slice(&with_it[whole.len()..]);
        std::fs::write(&original, moved).unwrap();
        let (source, read) = History::open(&original, "moved", &dir, "test", Default::default()).unwrap();
        assert!(read.messages().iter().all(|m| !m.is_compaction_summary()), "no longer read as a replacement");
        let mut second = Message::user().with_text("Second question");
        second.id = Some("two".into());
        source.message(&second, None).unwrap();
        drop(source);

        History::fork_before(&original, &fork, "fork", "two").unwrap();
        assert!(!std::fs::read_to_string(&fork).unwrap().contains("Earlier summary"));
        let (fork, prefix) = History::open(&fork, "fork", &dir, "test", Default::default()).unwrap();
        assert_eq!(prefix.messages().len(), 1);
        assert_eq!(prefix.messages()[0].as_concat_text(), "First question");
        drop(fork);
        let _ = std::fs::remove_dir_all(dir);
    }
}

pub(crate) const UNKNOWN_OUTCOME: &str =
    "This tool call's outcome is unknown. Its result was not saved. Check what happened before trying it again.";

// Older versions could write a recovery result while the original writer was still alive.
// Only remove the recovery result if an actual result belongs to that occurrence of the call.
// `counted` says of each message whether its answer kept a count, and follows the messages.
fn prefer_saved_results(conversation: &mut Conversation, counted: &mut Vec<bool>) {
    use std::collections::{HashMap, HashSet};

    let mut requests = HashMap::new();
    let mut actual = HashSet::new();
    let mut unknown = Vec::new();
    for (message, m) in conversation.messages().iter().enumerate() {
        for (block, content) in m.content.iter().enumerate() {
            match content {
                MessageContent::ToolRequest(r) => {
                    requests.insert(r.id.as_str(), message);
                }
                MessageContent::ToolResponse(r) => {
                    let Some(&request) = requests.get(r.id.as_str()) else { continue };
                    let key = (request, r.id.as_str());
                    if r.tool_result.as_ref().is_ok_and(|result| {
                        result.is_error == Some(true)
                            && matches!(&result.content[..], [part] if part.as_text().is_some_and(|text| text.text == UNKNOWN_OUTCOME))
                    }) {
                        unknown.push((key, message, block));
                    } else {
                        actual.insert(key);
                    }
                }
                _ => {}
            }
        }
    }
    let discard: Vec<_> = unknown
        .into_iter()
        .filter_map(|(key, message, block)| actual.contains(&key).then_some((message, block)))
        .collect();
    let messages = conversation.messages_mut();
    for (message, block) in discard.into_iter().rev() {
        messages[message].content.remove(block);
        if messages[message].content.is_empty() {
            messages.remove(message);
            counted.remove(message);
        }
    }
}

#[cfg(test)]
mod writer_tests {
    use super::*;

    fn path() -> PathBuf {
        std::env::temp_dir().join(format!("cs-history-writer-{}", uuid::Uuid::new_v4())).join("session.jsonl")
    }

    #[test]
    fn an_answer_of_an_older_build_is_newer_than_the_saved_request_clock() {
        let path = path();
        let open = || History::open(&path, "s", Path::new("."), "test", Default::default()).unwrap().0;
        // `clock`: what the build saves with the call; none in an older one.
        let turn = |clock: Option<u64>, answered: i64| {
            let file = open();
            file.save_calls([1, 0, 0, 0], clock, None).unwrap();
            let mut answer = Message::assistant().with_text("Done.");
            answer.created = answered;
            file.message(&answer, None).unwrap();
            drop(file);
            open().opening_request_ms()
        };
        assert_eq!(turn(Some(1_000_500), 1_000), 1_000_500);
        assert_eq!(turn(None, 9_000), 9_000_000, "the older build used the cache last");
        assert_eq!(turn(Some(5_000_500), 5_000), 5_000_500, "the clock moved back since");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_replacement_does_not_erase_recorded_submission_ids() {
        let path = path();
        let open = || History::open(&path, "s", Path::new("."), "test", Default::default());
        let (owner, _) = open().unwrap();
        let mut prompt = Message::user().with_text("Saved.");
        prompt.id = Some("submission".into());
        owner.message(&prompt, None).unwrap();
        owner.change(&ConversationEffect::ReplaceConversation(Conversation::empty())).unwrap();
        drop(owner);
        let (reopened, conversation) = open().unwrap();
        assert_eq!(conversation.len(), 0);
        assert!(reopened.has_submission("submission"));
    }

    #[test]
    fn a_transcript_can_be_read_and_retried_when_its_sidecar_cannot_open() {
        let path = path();
        let open = || History::open(&path, "s", Path::new("."), "test", Default::default());
        let (owner, _) = open().unwrap();
        owner.message(&Message::user().with_text("saved"), None).unwrap();
        drop(owner);
        let sidecar = path.with_extension("lock");
        std::fs::remove_file(&sidecar).unwrap();
        std::fs::create_dir(&sidecar).unwrap();
        let (reader, conversation) = open().unwrap();
        assert_eq!(conversation.len(), 1);
        assert!(reader.writer_status().unwrap_err().to_string().contains("session lock"));
        assert!(reader.take_writer(|_, _| Ok(())).is_err());
        std::fs::remove_dir(&sidecar).unwrap();
        assert!(reader.take_writer(|_, _| Ok(())).unwrap().is_some());
        reader.set_title("Available again").unwrap();
        drop(reader);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn closing_the_writer_unlocks_even_with_an_inherited_descriptor() {
        let path = path();
        let writer = LockedWriter::acquire(&path).unwrap();
        let duplicate = writer._lock.as_ref().unwrap()._file.try_clone().unwrap();
        assert_eq!(LockedWriter::acquire(&path).err().unwrap().kind(), io::ErrorKind::WouldBlock);
        drop(writer);
        let next = LockedWriter::acquire(&path).unwrap();
        drop((next, duplicate));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn unsupported_locking_keeps_append_and_file_end_checks_without_truncating() {
        let path = path();
        let writer = LockedWriter::acquire_with(&path, |_| Err(io::ErrorKind::Unsupported.into())).unwrap();
        let (history, _) =
            History::with_writer(&path, "s", Path::new("."), "test", writer, Default::default()).unwrap();
        history.message(&Message::user().with_text("first"), None).unwrap();
        *history.broken.lock().unwrap() = Some("tool result".into());
        let result = Message::user().with_text("tool result");
        assert!(history.message(&result, None).is_err());
        let partial = std::fs::read(&path).unwrap();
        *history.broken.lock().unwrap() = None;
        history.message(&result, None).unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(&partial));
        assert!(history.is_current().unwrap());
        let mut foreign = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(foreign, "{}", json!({"type": "user", "message": {"role": "user", "content": "another"}})).unwrap();
        assert!(!history.is_current().unwrap());
        assert!(history.change(&ConversationEffect::ReplaceConversation(Conversation::empty())).is_err());
        drop((history, foreign));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn appends_at_the_actual_end_after_an_unlocked_writer_moves_it() {
        let path = path();
        let (history, _) = History::open(&path, "s", Path::new("."), "test", Default::default()).unwrap();
        history.message(&Message::user().with_text("first"), None).unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(history.is_current().unwrap(), "a separate transcript reader can read under the sidecar lock");

        let mut state = history.state.lock().unwrap();
        state.file.seek(SeekFrom::End(0)).unwrap();
        let mut foreign = OpenOptions::new().append(true).open(&path).unwrap();
        foreign.write_all(b"{\"type\":\"foreign\"}\n").unwrap();
        // The earlier seek is now stale. The OS append handle must still append.
        state.file.write_all(b"{\"type\":\"native\"}\n").unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            [original.as_slice(), b"{\"type\":\"foreign\"}\n", b"{\"type\":\"native\"}\n"].concat()
        );
        drop(state);
        drop((foreign, history));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn only_invalid_json_is_a_torn_line() {
        assert!(torn(b"{\"type\":\"native-agent\",\"native\":{\"content\":\"part"));
        assert!(torn(b"\"\xff\""));
        let deep = format!("{}0{}", "[".repeat(4096), "]".repeat(4096));
        assert!(!torn(deep.as_bytes()));
        assert!(torn(&deep.as_bytes()[..deep.len() - 1]));
        assert!(!torn(b"1e10000"));
    }

    #[test]
    fn an_unreadable_complete_record_blocks_replacing_history_even_after_reopen() {
        let path = path();
        let (history, _) = History::open(&path, "s", Path::new("."), "test", Default::default()).unwrap();
        history.message(&Message::user().with_text("known"), None).unwrap();
        let deep = format!("{{\"type\":\"assistant\",\"data\":{}0{}}}\n", "[".repeat(512), "]".repeat(512));
        let mut foreign = OpenOptions::new().append(true).open(&path).unwrap();
        foreign.write_all(deep.as_bytes()).unwrap();
        drop(foreign);
        let before = std::fs::read(&path).unwrap();
        let replace = ConversationEffect::ReplaceConversation(Conversation::empty());
        assert!(history.change(&replace).is_err());
        drop(history);
        let (reopened, visible) = History::open(&path, "s", Path::new("."), "test", Default::default()).unwrap();
        assert_eq!(visible.len(), 1);
        assert!(reopened.change(&replace).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(reopened);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn replay_prefers_the_saved_result_only_for_its_own_request() {
        let path = path();
        let (history, _) = History::open(&path, "s", Path::new("."), "test", Default::default()).unwrap();
        let call = || {
            Message::assistant()
                .with_tool_request("reused", Ok(CallToolRequestParams::new("Read")))
                .with_generated_id_if_missing()
        };
        let result = |text, error| {
            let mut message = Message::user().with_generated_id_if_missing();
            let result = if error {
                CallToolResult::error(vec![ContentBlock::text(text)])
            } else {
                CallToolResult::success(vec![ContentBlock::text(text)])
            };
            message.add_tool_response_with_metadata("reused", Ok(result), None);
            message
        };
        for message in [
            call(),
            result(UNKNOWN_OUTCOME, true),
            result("actual result", false),
            Message::user().with_text("next turn"),
            call(),
            result(UNKNOWN_OUTCOME, true),
        ] {
            history.message(&message, None).unwrap();
        }
        let (_, replay) = History::open(&path, "s", Path::new("."), "test", Default::default()).unwrap();
        assert!(replay.messages()[1].is_tool_response());
        assert!(serde_json::to_string(&replay.messages()[1]).unwrap().contains("actual result"));
        assert_eq!(replay.messages().len(), 5);
        assert!(serde_json::to_string(&replay.messages()[4]).unwrap().contains(UNKNOWN_OUTCOME));
        drop(history);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn a_failed_notice_append_is_retried_and_survives_reopening() {
        let path = std::env::temp_dir().join(format!("cs-history-told-{}.jsonl", uuid::Uuid::new_v4()));
        let cwd = path.parent().unwrap();
        let key = "cut AGENTS.md";
        let (history, _) = History::open(&path, "notice", cwd, "model", Default::default()).unwrap();
        *history.broken.lock().unwrap() = Some(key.into());
        assert!(history.set_told(vec![key.into()]).is_err());
        assert!(!history.told(key));
        *history.broken.lock().unwrap() = None;
        history.set_told(vec![key.into()]).unwrap();
        drop(history);
        let (history, _) = History::open(&path, "notice", cwd, "model", Default::default()).unwrap();
        assert!(history.told(key));
        drop(history);
        std::fs::remove_file(path).unwrap();
    }

    /// A notice whose state passed is forgotten for good, also in the file: told again when it
    /// comes back.
    #[test]
    fn a_notice_that_passed_is_not_told_after_reopening() {
        let path = std::env::temp_dir().join(format!("cs-history-untold-{}.jsonl", uuid::Uuid::new_v4()));
        let cwd = path.parent().unwrap();
        let (passed, kept) = ("left-out AGENTS.md", "unreadable CLAUDE.md");
        let (history, _) = History::open(&path, "notice", cwd, "model", Default::default()).unwrap();
        history.set_told(vec![passed.into(), kept.into()]).unwrap();
        assert_eq!(history.told_keys(), [passed, kept]);
        history.untold(vec![passed.into()]).unwrap();
        assert!(!history.told(passed) && history.told(kept));
        drop(history);
        let (history, _) = History::open(&path, "notice", cwd, "model", Default::default()).unwrap();
        assert!(!history.told(passed) && history.told(kept), "the file remembers what was forgotten");
        drop(history);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    /// The quick check trusts an unchanged time without reading the body; a time that moved is
    /// compared whole, off the thread, and finds a rewrite of an earlier record.
    #[test]
    fn unchanged_checks_skip_the_body_and_a_rewrite_before_the_tail_is_verified_off_thread() {
        let dir = std::env::temp_dir().join(format!("cs-history-admission-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let mut data = vec![b' '; 1024 * 128];
        data.push(b'\n');
        std::fs::write(&path, &data).unwrap();
        let (h, _) = History::open(&path, "s", &dir, "m", Default::default()).unwrap();
        for _ in 0..10 {
            assert_eq!(h.current(), Current::Same);
        }
        assert!(h.state.lock().unwrap().verification.is_none());
        for changed in [false, true] {
            if changed {
                data[0] = b'x';
            }
            std::fs::write(&path, &data).unwrap();
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(
                    std::time::UNIX_EPOCH
                        + std::time::Duration::from_secs(if changed { 1700000001 } else { 1700000000 }),
                )
                .unwrap();
            assert_eq!(h.current(), Current::Checking, "only the time moved: nothing is known yet");
            let result = h.state.lock().unwrap().verification.as_ref().unwrap().done.clone();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while result.get().is_none() {
                assert!(std::time::Instant::now() < deadline, "the comparison did not end");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(h.current(), if changed { Current::Changed } else { Current::Same });
        }
        drop(h);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Another program rewrites an earlier record with the same length while a request runs, then
    /// Switch appends: the file's new time is not Switch's own, and the change is still found.
    #[test]
    fn an_append_does_not_adopt_the_time_a_foreign_rewrite_left() {
        let dir = std::env::temp_dir().join(format!("cs-history-rewrite-{}", uuid::Uuid::new_v4()));
        let (history, _) = History::open(&dir.join("s.jsonl"), "s", &dir, "m", Default::default()).unwrap();
        history.message(&Message::user().with_text("first words"), None).unwrap();
        history.message(&Message::user().with_text("later words"), None).unwrap();
        assert_eq!(history.current(), Current::Same, "our own file");
        let path = dir.join("s.jsonl");
        let mut bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(5).position(|w| w == b"first").unwrap();
        assert!(at + 5 + 128 < bytes.len(), "the rewrite is outside the tail, which is compared at once");
        bytes[at..at + 5].copy_from_slice(b"other");
        std::fs::write(&path, &bytes).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_001))
            .unwrap();
        history.message(&Message::user().with_text("ours after it"), None).unwrap();
        assert!(
            history.state.lock().unwrap().modified.is_none(),
            "the append kept the need to compare: the time was not ours"
        );
        assert!(!history.verified(), "the rewrite is found after our append");
        assert_eq!(history.current(), Current::Changed);
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The file did not change, only its time did (a backup, a sync tool). That is not a change:
    /// the check says so once the whole file was compared, and the confirmed time is ours.
    #[test]
    fn an_unchanged_file_whose_time_moved_is_the_same_once_compared() {
        let dir = std::env::temp_dir().join(format!("cs-history-touch-{}", uuid::Uuid::new_v4()));
        let (history, _) = History::open(&dir.join("s.jsonl"), "s", &dir, "m", Default::default()).unwrap();
        history.message(&Message::user().with_text("first words"), None).unwrap();
        assert!(history.verified(), "our own file");
        File::options()
            .write(true)
            .open(dir.join("s.jsonl"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_002))
            .unwrap();
        assert_eq!(history.current(), Current::Checking, "nothing is known until the whole file was compared");
        assert!(history.verified(), "the full check says it is the same");
        assert_eq!(history.current(), Current::Same);
        // Our next write makes the confirmed time ours: nothing is compared a second time.
        history.message(&Message::user().with_text("second words"), None).unwrap();
        assert!(history.state.lock().unwrap().verification.is_none());
        assert!(history.verified());
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Another program renames the session while it is open: a `custom-title` record does not
    /// change the conversation. Once our next record follows it, the file is ours, title included.
    #[test]
    fn a_title_another_program_added_is_not_a_change_after_our_next_record() {
        let dir = std::env::temp_dir().join(format!("cs-history-title-{}", uuid::Uuid::new_v4()));
        let path = dir.join("s.jsonl");
        let (history, _) = History::open(&path, "s", &dir, "m", Default::default()).unwrap();
        history.message(&Message::user().with_text("first words"), None).unwrap();
        history.set_title("Original").unwrap();
        assert_eq!(history.current(), Current::Same, "our own file");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"type\":\"custom-title\",\"customTitle\":\"Renamed\",\"sessionId\":\"s\"}\n")
            .unwrap();
        assert_eq!(history.current(), Current::Changed, "another program wrote, and nothing of ours explains it yet");
        history.message(&Message::user().with_text("second words"), None).unwrap();
        assert!(history.is_current().unwrap(), "the end is ours again, the title included");
        assert_eq!(history.current(), Current::Checking, "the time is not ours yet: the file is compared once");
        assert!(history.verified(), "our record follows the title: the file is ours, title included");
        let before = std::fs::read(&path).unwrap();
        assert!(history.update_title("Original", "New subject", || true).is_err());
        assert_eq!(before, std::fs::read(&path).unwrap());
        history.message(&Message::user().with_text("third words"), None).unwrap();
        assert_eq!(history.current(), Current::Same, "the confirmed time is ours: nothing is compared again");
        assert!(history.state.lock().unwrap().verification.is_none());
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// L4: `History::copy_effective` copies only effective conversation history (excluding undone
    /// `cut` turns and live `work` ledgers), preserves `initial-environment` and endpoint identity,
    /// writes under a fresh session ID and its own lock, and refuses to overwrite an existing file.
    #[test]
    fn l4_copy_effective_excludes_undone_turns_preserves_metadata_and_refuses_existing() {
        let dir = std::env::temp_dir().join(format!("cs-history-copy-{}", uuid::Uuid::new_v4()));
        let src = dir.join("ses_orig.jsonl");
        let dst = dir.join("ses_copy.jsonl");
        let (history, _) = History::open(&src, "ses_orig", &dir, "claude-sonnet-4-6", Default::default()).unwrap();
        let history = history.with_endpoint(Some("MyGateway".into()), Some("ep_fp_123".into()));
        let mut env = crate::prompt::Environment {
            date: "2026-12-21".into(),
            branch: Some("feat/copy-test".into()),
            ..crate::prompt::Environment::here(&dir)
        };
        history.remember_environment(&mut env).unwrap();

        let kept_u = Message::user().with_id("u_keep").with_text("Keep this prompt");
        let kept_a = Message::assistant().with_id("a_keep").with_text("Keep this reply");
        let undone_u = Message::user().with_id("u_drop").with_text("Secret undone prompt");
        let undone_a = Message::assistant().with_id("a_drop").with_text("Secret undone reply");
        history.message(&kept_u, None).unwrap();
        history.message(&kept_a, None).unwrap();
        history.message(&undone_u, None).unwrap();
        history.message(&undone_a, None).unwrap();
        history.cut("u_drop").unwrap();
        let plan = crate::plan::Plan { revision: 3, text: "Check the parser".into(), saved: true };
        history.save_inherited_plan(&plan).unwrap();
        drop(history);

        History::copy_effective(&src, &dst, "ses_copy", "ses_orig", &dir, Some("claude-sonnet-4-6")).unwrap();
        // Refuses overwriting an existing destination.
        assert!(History::copy_effective(&src, &dst, "ses_copy", "ses_orig", &dir, Some("claude-sonnet-4-6")).is_err());

        let copied = History::saved_plan(&dst, "ses_copy").unwrap();
        assert_eq!((copied.revision, &*copied.text), (3, "Check the parser"), "a copy keeps the plan");
        let raw = std::fs::read_to_string(&dst).unwrap();
        assert!(raw.contains("Keep this prompt"));
        assert!(raw.contains("Keep this reply"));
        assert!(!raw.contains("Secret undone prompt"), "undone turns must not be copied");
        assert!(!raw.contains("Secret undone reply"), "undone replies must not be copied");
        assert!(raw.contains("feat/copy-test"), "branch metadata must survive copy");
        assert!(raw.contains("MyGateway"), "endpoint name must survive copy");
        assert!(raw.contains("ep_fp_123"), "endpoint id must survive copy");
        assert!(raw.contains("\"parentSessionId\":\"ses_orig\""), "parent link must be recorded");

        // The copy opens cleanly with its own independent writer lock and exact effective turns.
        let (copy_hist, conv) = History::open(&dst, "ses_copy", &dir, "claude-sonnet-4-6", Default::default()).unwrap();
        assert_eq!(conv.messages().len(), 2);
        drop(copy_hist);
        // L4: strict lock acquisition refuses unsupported locking instead of falling back.
        let err = LockedWriter::acquire_mode(&dst, |_| Err(io::ErrorKind::Unsupported.into()), false);
        assert!(err.is_err(), "strict lock acquisition must refuse unsupported locking");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn step5_publish_new_file_falls_back_safely_when_hard_links_unsupported() {
        let dir = std::env::temp_dir().join(format!("cs-publish-fallback-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join(".copy.tmp");
        let target = dir.join("copy.jsonl");
        std::fs::write(&tmp, "{\"ok\":true}\n").unwrap();

        // Simulate filesystem where `hard_link` returns `Unsupported`: exclusive-create fallback succeeds!
        publish_new_file(&tmp, &target, |_, _| Err(io::Error::new(io::ErrorKind::Unsupported, "no hard links")))
            .expect("exclusive-create fallback should succeed when hard links are missing");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"ok\":true}\n");

        // Refuses to overwrite an existing destination even on the fallback path!
        let err =
            publish_new_file(&tmp, &target, |_, _| Err(io::Error::new(io::ErrorKind::Unsupported, "no hard links")))
                .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Versions before this one take a record of the agent's own type with an operation they do not
    /// know for damage, and then refuse a model change and a compaction. Any other type they skip.
    #[test]
    fn an_extra_cost_is_a_record_older_versions_skip() {
        let dir = std::env::temp_dir().join(format!("cs-cost-record-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ses_cost.jsonl");
        let open = || History::open(&path, "ses_cost", &dir, "model-1", Default::default()).unwrap().0;
        let history = open();
        history.message(&Message::user().with_id("u1").with_text("First"), None).unwrap();
        let history = Arc::new(history);
        history.queue_cost(500, || panic!("the cost was lost"));
        history.close_writer();
        drop(history);
        let text = std::fs::read_to_string(&path).unwrap();
        let record =
            text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|r| r["nanos"] == 500).unwrap();
        let kind = record["type"].as_str().unwrap();
        assert!(![OWN_TYPE, "user", "assistant"].contains(&kind), "{record}");
        let same = crate::Secret::new(kind);
        assert!(!crate::redact::Redactor::can_hide(&same), "a key equal to the type would blank it");

        // The form that was written for a while still counts, and changes no message.
        let old = json!({"type": OWN_TYPE, "op": "cost", "nanos": 70, "sessionId": "ses_cost"});
        OpenOptions::new().append(true).open(&path).unwrap().write_all(format!("{old}\n").as_bytes()).unwrap();
        let history = open();
        assert_eq!(history.recorded_cost(""), (570, Some(true)));
        for record in [old, record] {
            let line = format!("{record}\n");
            OpenOptions::new().append(true).open(&path).unwrap().write_all(line.as_bytes()).unwrap();
            assert!(history.is_current().unwrap(), "{line}");
        }
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Who reports a cost never waits for the file, and a model change or a close that comes before
    /// the worker writes it first.
    #[test]
    fn queued_cost_is_written_before_the_writer_is_replaced_or_closed() {
        let dir = std::env::temp_dir().join(format!("cs-cost-queue-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ses_cost.jsonl");
        let first = Arc::new(History::open(&path, "ses_cost", &dir, "model-1", Default::default()).unwrap().0);
        // The file is in use, so no worker can write yet.
        let busy = first.state.lock().unwrap();
        first.queue_cost(500, || {});
        first.queue_cost(20, || {});
        assert!(!std::fs::read_to_string(&path).unwrap().contains(COST_TYPE));
        drop(busy);
        let second = first.replace_writer("model-2", &dir, None, None, Default::default(), |h, _| Ok(h)).unwrap();
        assert_eq!(second.recorded_cost(""), (520, Some(true)));
        let second = Arc::new(second);
        second.queue_cost(3, || {});
        second.close_writer();
        assert!(!second.take_lost_cost());
        let third = History::open(&path, "ses_cost", &dir, "model-2", Default::default()).unwrap().0;
        assert_eq!(third.recorded_cost(""), (523, Some(true)));

        // A closed writer takes no more: whoever asked is told. The worker of the cost before must be
        // through, or it takes this one along and tells its own caller.
        let deadline = Instant::now() + Duration::from_secs(20);
        while second.costs.lock().unwrap().writing {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let (told, lost) = std::sync::mpsc::channel();
        second.queue_cost(9, move || told.send(()).unwrap());
        lost.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(second.take_lost_cost() && !second.take_lost_cost());
        drop(third);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn step5_endpoint_survives_api_error_and_recomputes_or_persists_across_undo() {
        let dir = std::env::temp_dir().join(format!("cs-ep-undo-err-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ses_ep.jsonl");

        // 1. Turn 1 on EP1 (`model-1`), then explicit switch to EP2 (`model-2`) + API error ->
        //    reopening MUST select EP2, NOT old EP1!
        let (h1, _) = History::open(&path, "ses_ep", &dir, "model-1", Default::default()).unwrap();
        let h1 = h1.with_endpoint(Some("EP1".into()), Some("fp-1".into()));
        h1.message(&Message::user().with_id("u1").with_text("First"), None).unwrap();
        h1.message(&Message::assistant().with_id("a1").with_text("Reply 1"), None).unwrap();
        let h2 = h1
            .replace_writer("model-2", &dir, Some("EP2".into()), Some("fp-2".into()), Default::default(), |h, _| Ok(h))
            .unwrap();
        h2.record_endpoint_selection().unwrap();
        h2.message(&Message::user().with_id("u2").with_text("Second"), None).unwrap();
        // Simulate an API error record on EP2:
        let err_msg = Message::assistant().with_id("a2").with_text("Service unavailable");
        h2.message(&err_msg, None).unwrap();
        // Also verify undo of u2 keeps explicit selected EP2!
        h2.cut("u2").unwrap();
        drop(h2);

        let eff = claude_switch_core::native_history::read_file(&path).unwrap();
        assert_eq!(eff.latest_endpoint.endpoint.as_deref(), Some("EP2"));
        assert_eq!(eff.latest_endpoint.endpoint_id.as_deref(), Some("fp-2"));
        assert_eq!(eff.latest_endpoint.model.as_deref(), Some("model-2"));

        // 2. Without an explicit `endpoint-selected` op (e.g. older file with EP1 then EP2, then
        //    EP2 undone via `cut`), `latest_endpoint` recomputes back to surviving EP1!
        let path2 = dir.join("ses_ep_legacy_cut.jsonl");
        let (hl1, _) = History::open(&path2, "ses_ep2", &dir, "model-1", Default::default()).unwrap();
        let hl1 = hl1.with_endpoint(Some("EP1".into()), Some("fp-1".into()));
        hl1.message(&Message::user().with_id("u1").with_text("First"), None).unwrap();
        hl1.message(&Message::assistant().with_id("a1").with_text("Reply 1"), None).unwrap();
        let hl2 = hl1
            .replace_writer("model-2", &dir, Some("EP2".into()), Some("fp-2".into()), Default::default(), |h, _| Ok(h))
            .unwrap();
        // Deliberately do NOT call record_endpoint_selection: simulate pre-Step-5 file where EP2 turn is undone.
        hl2.message(&Message::user().with_id("u2").with_text("Second"), None).unwrap();
        hl2.message(&Message::assistant().with_id("a2").with_text("Reply 2"), None).unwrap();
        hl2.cut("u2").unwrap();
        drop(hl2);

        let eff2 = claude_switch_core::native_history::read_file(&path2).unwrap();
        assert_eq!(
            eff2.latest_endpoint.endpoint.as_deref(),
            Some("EP1"),
            "cut without explicit switch rolls back to surviving EP1"
        );
        assert_eq!(eff2.latest_endpoint.endpoint_id.as_deref(), Some("fp-1"));
        assert_eq!(eff2.latest_endpoint.model.as_deref(), Some("model-1"));

        // 3. Even an `isApiErrorMessage: true` assistant record updates `latest_endpoint` on read!
        let path3 = dir.join("ses_ep_err_only.jsonl");
        let (he1, _) = History::open(&path3, "ses_ep3", &dir, "model-1", Default::default()).unwrap();
        let he1 = he1.with_endpoint(Some("EP1".into()), Some("fp-1".into()));
        he1.message(&Message::user().with_id("u1").with_text("First"), None).unwrap();
        he1.message(&Message::assistant().with_id("a1").with_text("Reply 1"), None).unwrap();
        drop(he1);
        // Append an API error assistant record for EP2 (matching production error record shape):
        let mut f = OpenOptions::new().append(true).open(&path3).unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "type": "assistant",
                "sessionId": "ses_ep3",
                "isApiErrorMessage": true,
                "nativeEndpoint": "EP2",
                "nativeEndpointId": "fp-2",
                "message": {"role": "assistant", "model": "model-2", "content": [{"type": "text", "text": "429"}]}
            })
        )
        .unwrap();
        drop(f);
        let eff3 = claude_switch_core::native_history::read_file(&path3).unwrap();
        assert_eq!(eff3.latest_endpoint.endpoint.as_deref(), Some("EP2"));
        assert_eq!(eff3.latest_endpoint.endpoint_id.as_deref(), Some("fp-2"));
        assert_eq!(eff3.latest_endpoint.model.as_deref(), Some("model-2"));

        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn native_display_metadata_round_trips_without_hiding_the_edit_result() {
    let dir = std::env::temp_dir().join(format!("cs-history-decoder-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("s.jsonl");
    let (writer, _) = History::open(&path, "s", &dir, "model", Default::default()).unwrap();
    let patch = json!([{"oldStart":2,"newStart":2,"lines":["-  x","+y"]}]);
    let mut result = CallToolResult::success(vec![ContentBlock::text("Edited a.txt.")]);
    result.meta.get_or_insert_default().0.insert("switch/structuredPatch".into(), patch.clone());
    let mut marker = Message::assistant().with_generated_id_if_missing();
    marker.metadata.agent_visible = false;
    marker.metadata.set_operation_note("native", "interrupted", true.into());
    let mut queued = Message::user().with_text("continue");
    queued.metadata.set_operation_note("native", "queued", true.into());
    let call = CallToolRequestParams::new("Edit")
        .with_arguments(json!({"file_path":"a.txt","old_string":"x","new_string":"y"}).as_object().unwrap().clone());
    for message in [
        Message::user().with_text("edit"),
        Message::assistant().with_tool_request("e", Ok(call)),
        Message::user().with_tool_response("e", Ok(result)),
        Message::assistant().with_tool_request("p", Ok(CallToolRequestParams::new("Read"))),
        Message::user()
            .with_tool_response("p", Ok(CallToolResult::success(vec![ContentBlock::image("YQ==", "image/png")]))),
        marker,
        queued,
    ] {
        writer.message(&message.with_generated_id_if_missing(), None).unwrap();
    }
    drop(writer);
    let records = std::fs::read_to_string(&path).unwrap();
    let edit = records
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|record| record["message"]["content"][0]["tool_use_id"] == "e")
        .unwrap();
    assert_eq!(edit["toolUseResult"]["structuredPatch"], patch);
    // Claude reads the same successful Edit and its applied line numbers.
    use claude_switch_core::transcript::{ItemKind, Reader, ToolState};
    let transcript = Reader::open(&path, 1024 * 1024).unwrap();
    assert!(transcript.items().any(|(_, item)| matches!(&item.kind,
        ItemKind::Tool {id, state:ToolState::Ok, card:Some(card), ..}
        if id=="e" && card.hunks().first().is_some_and(|h|h.old_start==2))));
    drop(transcript);
    let mut legacy = edit["message"]["content"][0].clone();
    legacy.as_object_mut().unwrap().remove("switchStructuredPatch");
    assert_eq!(legacy["content"][0]["text"], "Edited a.txt.");
    assert!(from_claude_block(&legacy).is_some());
    let (reader, history) = History::open_existing(&path, "s", &dir, "model", Default::default()).unwrap();
    let rows = crate::shown::shown(&history);
    assert!(rows.iter().any(|s| s.trace.interrupted));
    assert!(rows.iter().any(|s| s.trace.queued));
    assert!(rows.iter().any(|s| s.trace.patch == patch));
    assert!(rows.iter().any(|s| s.pictures == [("image/png".to_owned(), "YQ==".to_owned())]));
    drop(reader);
    let _ = std::fs::remove_dir_all(dir);
}
