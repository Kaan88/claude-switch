//! A session's history on disk: one append-only JSONL file in Claude Code's record shape
//! (docs/NATIVE-AGENT-PLAN.md, D3), so Switch's transcript reader and handover read it with no
//! second parser. Each record also carries what oi-kit needs to rebuild the conversation exactly
//! (`native`): the message's id, time and metadata, and any content block Claude Code has no shape
//! for. Messages the user never sees, and changes to earlier messages, are records of a type of our
//! own (`native-agent`) that the transcript reader skips.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use oi_kit_agent::operation::ConversationEffect;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, Role};
use serde_json::{Value, json};

/// Our own record type: hidden messages and changes to earlier messages.
pub const OWN_TYPE: &str = "native-agent";

use crate::tools::shells::Record;

pub struct History {
    pub(crate) work: Mutex<Vec<Record>>,
    pub(crate) users: std::sync::atomic::AtomicU64,
    /// The model calls by kind since the user's last message (`session::Calls`), as the file's
    /// newest `native-budget` record has them.
    pub(crate) calls: [u32; 4],
    path: PathBuf,
    session_id: String,
    cwd: String,
    model: String,
    state: Mutex<State>,
    title: Mutex<Option<String>>,
    /// Takes the endpoint's key out of whatever is written (an error text may repeat it).
    redactor: crate::redact::Redactor,
    /// Writing a record that holds this fails, for tests.
    #[cfg(any(test, feature = "fake"))]
    pub(crate) broken: Mutex<Option<String>>,
}

struct State {
    writer: Writer,
    file: File,
    parent: Option<String>,
    end: Option<FileEnd>,
    /// The expected end after our own failed append and its separating newline.
    separated: Option<FileEnd>,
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
    /// Acquires ownership before the transcript is opened or modified.
    pub fn acquire(path: &Path) -> io::Result<Self> {
        Self::acquire_with(path, lock_writer)
    }

    fn acquire_with(path: &Path, lock: impl FnOnce(&File) -> io::Result<()>) -> io::Result<Self> {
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
            Err(e) if locking_unsupported(&e) => Ok(Self { path: path.into(), _lock: None }),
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
            let Ok(record) = serde_json::from_slice::<Value>(&line) else { return Ok(None) };
            let harmless = matches!(record["type"].as_str(), Some("ai-title" | "custom-title"))
                || (record["type"] == OWN_TYPE
                    && (record["op"] == "note" || !claude_switch_core::transcript::native_record_at(&record, end.len)));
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

impl History {
    /// Reads the conversation, opening read-only if another writer owns the file. Only the
    /// writer may create the file or separate a line cut short by a crash from the next record.
    pub fn open(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        redactor: crate::redact::Redactor,
    ) -> io::Result<(History, Conversation)> {
        match LockedWriter::acquire(path) {
            Ok(writer) => Self::with_writer(path, session_id, cwd, model, writer, redactor),
            Err(error) => {
                match Self::open_locked(path, session_id, cwd, model, Writer::Busy(error.to_string()), redactor) {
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
        Self::open_locked(path, session_id, cwd, model, Writer::Active(writer), redactor)
    }

    fn open_locked(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        writer: Writer,
        redactor: crate::redact::Redactor,
    ) -> io::Result<(History, Conversation)> {
        let active = matches!(writer, Writer::Active(_));
        if active {
            crate::tools::shells::archive::prune(path);
        }
        let mut file = if active {
            // Older writers can still append without the lock. The OS must choose EOF at write time.
            OpenOptions::new().read(true).append(true).create(true).open(path)?
        } else {
            File::open(path)?
        };
        let end = FileEnd::read(&mut file)?;
        let before = file.metadata().and_then(|m| m.modified()).ok();
        let mut work = Vec::new();
        let mut users = 0;
        let mut calls = [0; 4];
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let LoadedHistory { conversation, parent, title, complete } =
            read(&mut file, &mut work, &mut users, &mut calls, &mut digest, path, active)?;
        // The time of what was read, only if it did not move while it was read.
        let modified = before.filter(|b| file.metadata().and_then(|m| m.modified()).ok() == Some(*b));
        let mut state = State {
            writer,
            file,
            parent,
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
            work: Mutex::new(work),
            users: users.into(),
            calls,
            path: path.to_path_buf(),
            session_id: session_id.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            model: model.into(),
            state: Mutex::new(state),
            title: Mutex::new(title),
            redactor,
            #[cfg(any(test, feature = "fake"))]
            broken: Default::default(),
        };
        Ok((history, conversation))
    }

    pub(crate) fn writer_status(&self) -> io::Result<()> {
        self.state.lock().unwrap().writer.check()
    }

    pub(crate) fn take_writer(
        &self,
        recover: impl FnOnce(&History, &mut Conversation) -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Conversation>> {
        let mut old = self.state.lock().unwrap();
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
            self.redactor.clone(),
        )?;
        recover(&history, &mut conversation)?;
        self.users.store(history.users.into_inner(), std::sync::atomic::Ordering::Release);
        *self.work.lock().unwrap() = history.work.into_inner().unwrap();
        *old = history.state.into_inner().unwrap();
        *self.title.lock().unwrap() = history.title.into_inner().unwrap();
        Ok(Some(conversation))
    }

    pub(crate) fn replace_writer<T>(
        &self,
        model: &str,
        cwd: &Path,
        redactor: crate::redact::Redactor,
        replace: impl FnOnce(History, Conversation) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut old = self.state.lock().unwrap();
        old.writer.check()?;
        let Writer::Active(writer) = &old.writer else { unreachable!() };
        let expected =
            old.end.as_ref().ok_or_else(moved)?.with_metadata(&mut File::open(&self.path)?)?.ok_or_else(moved)?;
        let (history, conversation) =
            Self::with_writer(&self.path, &self.session_id, cwd, model, writer.clone(), redactor)?;
        if history.state.lock().unwrap().end.as_ref() != Some(&expected) {
            return Err(moved().into());
        }
        let new = replace(history, conversation)?;
        old.writer = Writer::Closed;
        Ok(new)
    }

    pub(crate) fn close_writer(&self) {
        self.state.lock().unwrap().writer = Writer::Closed;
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
            if !under_way.is_some_and(|done| done.wait(deadline).is_some()) {
                return false;
            }
        }
    }

    /// The call budget (`session::Calls`), as a record of its own: the count goes on after a
    /// restart.
    pub(crate) fn save_calls(&self, counts: [u32; 4]) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let record = json!({"type": "native-budget", "calls": counts.into_iter().map(u64::from).sum::<u64>(), "counts": counts, "parentUuid": state.parent});
        self.write(&mut state, record, false)
    }

    pub(crate) fn work(&self, item: &Record) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.writer.check()?;
        let mut record = json!({"type": OWN_TYPE, "op":"work", "sessionId": self.session_id, "item": item});
        if let (Some(archive), Some(name)) = (&item.archive, &item.file)
            && !archive.save(&self.path, name, &self.redactor)
        {
            record["item"]["file"] = Value::Null;
        }
        if let Value::String(output) = &mut record["item"]["output"] {
            self.redactor.output(output);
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
        self.redactor.json(&mut record);
        let mut line = Vec::new();
        if let Some(first) = &mut prefix {
            self.redactor.json(first);
            serde_json::to_writer(&mut line, first).map_err(io::Error::other)?;
            line.push(b'\n');
        }
        serde_json::to_writer(&mut line, &record).map_err(io::Error::other)?;
        line.push(b'\n');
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
        self.write_prefixed(&mut state, prefix, record, false)?;
        state.parent = Some(uuid);
        Ok(())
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
        let mut native = serde_json::to_value(message).expect("a message serializes");
        let native_obj = native.as_object_mut().unwrap();
        let timestamp = timestamp(message.created);
        let hidden = !message.metadata.user_visible || !message.metadata.agent_visible;
        let error = message.content.iter().any(|c| matches!(c, MessageContent::Error(_)));
        if hidden {
            return json!({"type": OWN_TYPE, "uuid": uuid, "parentUuid": parent, "timestamp": timestamp,
                          "sessionId": self.session_id, "native": native});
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
            body["model"] = json!(self.model);
            if let Some(id) = &message.id {
                body["id"] = json!(id);
            }
            if let Some(u) = usage {
                body["usage"] = claude_usage(u);
            }
        }
        let mut record = json!({
            "type": role, "uuid": uuid, "parentUuid": parent, "timestamp": timestamp,
            "sessionId": self.session_id, "cwd": self.cwd, "isSidechain": false, "userType": "external",
            "version": "claude-switch-native", "message": body, "native": native,
        });
        if crate::news::shown(message).is_some() {
            // As Claude Code marks one: Switch's readers do not take it for the user's words.
            record["origin"] = json!({"kind": "task-notification"});
        }
        if error {
            record["isApiErrorMessage"] = json!(true);
        }
        record
    }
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

/// Claude Code counts input without the cached part; oi-kit counts it all.
fn claude_usage(u: &ProviderUsage) -> Value {
    let n = |v: Option<i64>| v.unwrap_or(0).max(0);
    let (read, write) = (n(u.usage.cache_read_input_tokens), n(u.usage.cache_write_input_tokens));
    json!({
        "input_tokens": (n(u.usage.input_tokens) - read - write).max(0),
        "cache_read_input_tokens": read,
        "cache_creation_input_tokens": write,
        "output_tokens": n(u.usage.output_tokens),
    })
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
            if result.structured_content.is_some() || result.meta.is_some() || result.is_error.is_none() {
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
            Some(json!({"type": "tool_result", "tool_use_id": r.id, "content": parts, "is_error": result.is_error}))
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
            let result =
                if block["is_error"] == true { CallToolResult::error(parts) } else { CallToolResult::success(parts) };
            MessageContent::tool_response(s("tool_use_id")?, Ok(result))
        }
        _ => return None,
    })
}

/// The message a record holds, or the change it makes.
enum Line {
    Message(Message),
    Change(ConversationEffect),
    Other,
}

fn parse(record: &Value) -> Option<Line> {
    if record["type"] == OWN_TYPE {
        if !record["native"].is_null() {
            return serde_json::from_value(record["native"].clone()).ok().map(Line::Message);
        }
        let s = |k: &str| record[k].as_str().map(str::to_string);
        let change = match record["op"].as_str()? {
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
            _ => return Some(Line::Other),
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

struct LoadedHistory {
    conversation: Conversation,
    parent: Option<String>,
    title: Option<String>,
    complete: bool,
}

/// Reads the visible conversation and records whether replay omitted any unreadable work. Sums
/// all it read into `digest` and takes the call budget from the file's newest record of it.
fn read(
    file: &mut File,
    work: &mut Vec<Record>,
    users: &mut u64,
    calls: &mut [u32; 4],
    digest: &mut ring::digest::Context,
    path: &Path,
    writer: bool,
) -> io::Result<LoadedHistory> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(&mut *file);
    let mut conversation = Conversation::empty();
    let mut parent = None;
    let mut prefix: Option<(String, Message)> = None;
    let (mut custom, mut ai) = (None, None);
    let mut line = Vec::new();
    let mut offset = 0;
    let mut understood = true;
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
        let mut record = match serde_json::from_slice::<Value>(&line) {
            Ok(record) if record.is_object() => record,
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
        if record["type"] == "native-budget"
            && let Some(n) = record["calls"].as_u64()
        {
            *calls =
                serde_json::from_value(record["counts"].clone()).unwrap_or([n.min(u32::MAX as u64) as u32, 0, 0, 0]);
        }
        if record["type"] == OWN_TYPE && record["op"] == "work" {
            let mut item: Record = serde_json::from_value(record["item"].take()).map_err(io::Error::other)?;
            if let Some(name) = &item.file {
                item.archive = crate::tools::shells::archive::Archive::open(path, name).ok();
            }
            work.push(item);
            continue;
        }
        match parse(&record) {
            Some(Line::Message(m)) => {
                // A short write can leave a whole notice and only half of
                // the submission that releases it. Ignore that prefix.
                if let Some((id, notice)) = prefix.take()
                    && record["uuid"].as_str() == Some(&id)
                {
                    conversation.push(notice);
                }
                if let Some(id) = record["before"].as_str()
                    && crate::news::is_news(&m)
                {
                    prefix = Some((id.to_owned(), m));
                    continue;
                }
                *users += u64::from(crate::news::own(&m));
                conversation.push(m);
            }
            Some(Line::Change(effect)) => crate::store::apply(&mut conversation, &effect),
            None if matches!(record["type"].as_str(), Some("user" | "assistant" | OWN_TYPE)) => {
                understood = false;
            }
            _ => {}
        }
    }
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest)?;
    digest.update(&rest);
    prefer_saved_results(&mut conversation);
    Ok(LoadedHistory { conversation, parent, title: custom.or(ai), complete: understood })
}

pub(crate) const UNKNOWN_OUTCOME: &str =
    "This tool call's outcome is unknown. Its result was not saved. Check what happened before trying it again.";

// Older versions could write a recovery result while the original writer was still alive.
// Only remove the recovery result if an actual result belongs to that occurrence of the call.
fn prefer_saved_results(conversation: &mut Conversation) {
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
        history.message(&Message::user().with_text("third words"), None).unwrap();
        assert_eq!(history.current(), Current::Same, "the confirmed time is ours: nothing is compared again");
        assert!(history.state.lock().unwrap().verification.is_none());
        drop(history);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
