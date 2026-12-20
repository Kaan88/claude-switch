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

use oi_kit_agent::operation::ConversationEffect;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, Role};
use serde_json::{Value, json};

/// Our own record type: hidden messages and changes to earlier messages.
pub const OWN_TYPE: &str = "native-agent";
const FORK_PREFIX: &str = "fork-prefix";

pub(crate) fn mark_fork_prefix(conversation: &mut Conversation) {
    for message in conversation.messages_mut() {
        if let Some(inference) = &mut message.metadata.inference {
            inference.provider_session_id = None;
        }
        message.metadata.set_operation_note(FORK_PREFIX, "inherited", json!(true));
    }
}

pub(crate) fn inherited(message: &Message) -> bool {
    message.metadata.operation_note(FORK_PREFIX, "inherited").and_then(Value::as_bool) == Some(true)
}

pub struct History {
    path: PathBuf,
    session_id: String,
    cwd: String,
    model: String,
    state: Mutex<State>,
    title: Mutex<Option<String>>,
    /// Takes the endpoint's keys out of whatever is written (an error text may repeat one).
    /// Shared with the session, which adds each key it takes; the same one stays through a
    /// writer taken over or replaced, so a key used before stays out.
    redactor: Arc<Mutex<crate::redact::Redactor>>,
    /// Writing a record that holds this fails, for tests.
    #[cfg(any(test, feature = "fake"))]
    pub(crate) broken: Mutex<Option<String>>,
}

struct State {
    writer: Writer,
    file: File,
    parent: Option<String>,
    /// The start and expected end of our failed append.
    partial_at: Option<(u64, FileEnd)>,
    end: Option<FileEnd>,
    /// The current turn's model calls that came without a count, since the last one that had a
    /// count, as the file has them when it was read ([`History::uncounted`]).
    uncounted: u32,
}

// Use the same OS lock and writer transfer as #173, on the sidecar shared with headless.
#[derive(Clone)]
pub struct LockedWriter {
    path: PathBuf,
    lock: Option<Arc<WriterFile>>,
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
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(sidecar)?;
        match lock(&file) {
            Ok(()) => {
                let host = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
                let mut owner = format!("process {}", std::process::id());
                if !host.is_empty() {
                    owner.push_str(&format!(" on {host}"));
                }
                let _ = file.set_len(0).and_then(|()| file.write_all(owner.as_bytes()));
                Ok(Self { path: path.into(), lock: Some(Arc::new(WriterFile { _file: file })) })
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
            Err(e) if locking_unsupported(&e) => Ok(Self { path: path.into(), lock: None }),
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
            if reader.by_ref().take(1024 * 1024).read_until(b'\n', &mut line)? == 0 || !line.ends_with(b"\n") {
                return Ok(None);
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
    fn append(&mut self, bytes: &[u8], replacing: bool, broken: bool) -> io::Result<()> {
        if !replacing && let Some(end) = &self.end {
            self.end = end.with_metadata(&mut self.file)?;
        }
        if replacing && self.end.is_none() {
            return Err(moved());
        }
        let mut start = match &self.end {
            Some(end) => end.clone(),
            None => FileEnd::read(&mut self.file)?,
        };
        if !replacing && bytes != b"\n" && start.tail.last().is_some_and(|b| *b != b'\n') {
            // Another writer's torn line must not absorb this record.
            self.file.write_all(b"\n")?;
            start.advance(b"\n");
            if let Some(end) = &mut self.end {
                end.advance(b"\n");
            }
        }
        let mut remaining = if broken { &bytes[..bytes.len() / 2] } else { bytes };
        let len = remaining.len();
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
            let written = len - remaining.len();
            if written > 0 {
                let at = start.len;
                start.advance(&bytes[..written]);
                self.partial_at = Some((at, start));
            }
            return Err(error);
        }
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
}

impl History {
    /// Copies the journal up to the selected prompt, using the history as it was when that
    /// prompt arrived. A later compaction or undo must not rewrite the new session's prefix.
    pub fn fork_before(source: &Path, target: &Path, session: &str, prompt: &str) -> io::Result<()> {
        let mut input = BufReader::new(File::open(source)?);
        let dir = target.parent().ok_or_else(|| io::Error::other("The fork has no history folder."))?;
        std::fs::create_dir_all(dir)?;
        let temporary = dir.join(format!(".fork-{}.tmp", uuid::Uuid::new_v4()));
        let mut output = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        let result = (|| {
            let mut line = Vec::new();
            let mut offset = 0;
            loop {
                line.clear();
                let read = input.read_until(b'\n', &mut line)? as u64;
                if read == 0 {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "The prompt is no longer in the journal."));
                }
                let at = offset;
                offset += read;
                let Ok(mut record) = serde_json::from_slice::<Value>(&line) else { continue };
                let kind = record["type"].as_str();
                if kind == Some("user") && record["native"]["id"].as_str() == Some(prompt) {
                    break;
                }
                if !matches!(kind, Some("user" | "assistant" | OWN_TYPE)) {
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

    /// Reads the conversation, opening read-only if another writer owns the file. Only the
    /// writer may create the file or separate a line cut short by a crash from the next record.
    pub fn open(path: &Path, session_id: &str, cwd: &Path, model: &str) -> io::Result<(History, Conversation)> {
        match LockedWriter::acquire(path) {
            Ok(writer) => Self::with_writer(path, session_id, cwd, model, writer),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                Self::open_locked(path, session_id, cwd, model, Writer::Busy(error.to_string()))
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn with_writer(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        writer: LockedWriter,
    ) -> io::Result<(History, Conversation)> {
        if path != writer.path {
            return Err(io::Error::other("The writer belongs to a different session file."));
        }
        Self::open_locked(path, session_id, cwd, model, Writer::Active(writer))
    }

    fn open_locked(
        path: &Path,
        session_id: &str,
        cwd: &Path,
        model: &str,
        writer: Writer,
    ) -> io::Result<(History, Conversation)> {
        let active = matches!(writer, Writer::Active(_));
        let mut file = if active {
            // Older writers can still append without the lock. The OS must choose EOF at write time.
            OpenOptions::new().read(true).append(true).create(true).open(path)?
        } else {
            File::open(path)?
        };
        let end = FileEnd::read(&mut file)?;
        let (conversation, parent, torn, title, uncounted) = read(&mut file, active)?;
        let mut state = State { writer, file, parent, end: Some(end), partial_at: None, uncounted };
        if torn && active {
            state.append(b"\n", false, false)?;
        }
        let history = History {
            path: path.to_path_buf(),
            session_id: session_id.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            model: model.into(),
            state: Mutex::new(state),
            title: Mutex::new(title),
            redactor: Arc::default(),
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
        let (history, mut conversation) =
            Self::with_writer(&self.path, &self.session_id, Path::new(&self.cwd), &self.model, writer)?;
        let history = history.keeping_out(self.redactor.clone());
        recover(&history, &mut conversation)?;
        *old = history.state.into_inner().unwrap();
        *self.title.lock().unwrap() = history.title.into_inner().unwrap();
        Ok(Some(conversation))
    }

    pub(crate) fn replace_writer<T>(
        &self,
        model: &str,
        cwd: &Path,
        replace: impl FnOnce(History, Conversation) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut old = self.state.lock().unwrap();
        old.writer.check()?;
        let Writer::Active(writer) = &old.writer else { unreachable!() };
        let (history, conversation) = Self::with_writer(&self.path, &self.session_id, cwd, model, writer.clone())?;
        // The keys used before stay out under the new model.
        let history = history.keeping_out(self.redactor.clone());
        let new = replace(history, conversation)?;
        old.writer = Writer::Closed;
        Ok(new)
    }

    pub(crate) fn close_writer(&self) {
        self.state.lock().unwrap().writer = Writer::Closed;
    }

    /// Keeps `key` out of every record written from here on, whoever holds the file.
    pub(crate) fn protect(&self, key: &crate::Secret) {
        self.redactor.lock().unwrap().add(key);
    }

    /// What the file keeps out, to add to from a session that shares the file.
    pub(crate) fn shared(&self) -> Arc<Mutex<crate::redact::Redactor>> {
        self.redactor.clone()
    }

    /// Writes with `redactor` from here on, shared with whoever holds it.
    pub(crate) fn keeping_out(mut self, redactor: Arc<Mutex<crate::redact::Redactor>>) -> History {
        self.redactor = redactor;
        self
    }

    fn write(&self, state: &mut State, mut record: Value, replacing: bool) -> io::Result<()> {
        state.writer.check()?;
        if let Some((at, written)) = &state.partial_at {
            // The append handle cannot truncate on Windows. Only remove a tail that is still ours.
            let mut file = OpenOptions::new().read(true).write(true).open(&self.path)?;
            let current = FileEnd::read(&mut file)?;
            if current != FileEnd::read(&mut state.file)? {
                return Err(moved());
            }
            if current == *written {
                if matches!(&state.writer, Writer::Active(writer) if writer.lock.is_some()) {
                    file.set_len(*at)?;
                } else if let Some(end) = &mut state.end {
                    // A different writer could append at any time without a working lock.
                    // Leave this fragment in place and start the retry on its own line.
                    *end = written.clone();
                }
            } else if let Some(end) = &state.end {
                // An opener can finish the torn line before adding metadata or a new message.
                // Account for our own fragment and its newline, then check everything after it.
                let mut separated = written.clone();
                separated.advance(b"\n");
                state.end =
                    if current.len >= separated.len && end.len == *at && FileEnd::read_at(&mut file, *at)? == *end {
                        separated.with_metadata(&mut file)?
                    } else {
                        None
                    };
            }
            state.partial_at = None;
        }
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
        let broken = self.broken.lock().unwrap().as_ref().is_some_and(|b| record.to_string().contains(b));
        #[cfg(not(any(test, feature = "fake")))]
        let broken = false;
        self.redactor.lock().unwrap().json(&mut record);
        let mut line = serde_json::to_vec(&record).map_err(io::Error::other)?;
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

    /// Of the current turn's model calls, how many came without a count since the last one that
    /// had a count, as the file had them when it was last read. For a session opened again while
    /// its calls wait for an answer: the turn goes on, and the gateway's sum over it is still
    /// shared out over its calls.
    pub fn uncounted(&self) -> u32 {
        self.state.lock().unwrap().uncounted
    }

    /// One whole message, with the usage of the model call that wrote it, if any.
    pub fn message(&self, message: &Message, usage: Option<&ProviderUsage>) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let uuid = uuid::Uuid::new_v4().to_string();
        let record = self.record(message, usage, &uuid, state.parent.as_deref());
        self.write(&mut state, record, false)?;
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
            if let Some(u) = usage.filter(|u| crate::event::counted(u)) {
                body["usage"] = claude_usage(u);
            }
        }
        let mut record = json!({
            "type": role, "uuid": uuid, "parentUuid": parent, "timestamp": timestamp,
            "sessionId": self.session_id, "cwd": self.cwd, "isSidechain": false, "userType": "external",
            "version": "claude-switch-native", "message": body, "native": native,
        });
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

/// Claude Code counts input without the cached part; oi-kit counts it all. A cache count the
/// endpoint did not give is left out, not written as none.
fn claude_usage(u: &ProviderUsage) -> Value {
    let n = |v: Option<i64>| v.unwrap_or(0).max(0);
    let (read, write) = (n(u.usage.cache_read_input_tokens), n(u.usage.cache_write_input_tokens));
    let mut out = json!({
        "input_tokens": (n(u.usage.input_tokens) - read - write).max(0),
        "output_tokens": n(u.usage.output_tokens),
    });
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

/// What [`read`] gives back: the conversation, the last record's uuid, whether the file ends in a
/// line cut short, the title, and the current turn's uncounted calls.
type ReadBack = (Conversation, Option<String>, bool, Option<String>, u32);

/// Reads every whole record. Returns the conversation, the last record's uuid, and whether the
/// file ends in a line cut short.
fn read(file: &mut File, writer: bool) -> io::Result<ReadBack> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(&mut *file);
    let mut conversation = Conversation::empty();
    let mut parent = None;
    let mut torn = false;
    let (mut custom, mut ai) = (None, None);
    // Whether each message's answer kept a count, as the conversation grows.
    let mut counted: Vec<bool> = Vec::new();
    let mut line = Vec::new();
    let mut offset = 0;
    loop {
        line.clear();
        let start = offset;
        offset += reader.read_until(b'\n', &mut line)? as u64;
        if offset == start {
            break;
        }
        let complete = line.last() == Some(&b'\n');
        if !complete && !writer {
            break;
        }
        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            if !complete {
                torn = true;
            }
            continue;
        };
        if !complete {
            // Whole JSON but no line end: still a record, the next one needs its own line.
            torn = true;
        }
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
        match parse(&record) {
            Some(Line::Message(m)) => {
                conversation.push(m);
                let usage = &record["message"]["usage"];
                counted.push(
                    record["type"] == "assistant"
                        && ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                            .iter()
                            .any(|field| usage[field].as_i64().is_some_and(|n| n > 0)),
                );
            }
            Some(Line::Change(effect)) => {
                if let ConversationEffect::ReplaceConversation(c) = &effect {
                    counted = c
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
            Some(Line::ForkPrefix) => mark_fork_prefix(&mut conversation),
            _ => {}
        }
    }
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest)?;
    prefer_saved_results(&mut conversation, &mut counted);
    let uncounted = uncounted_in_turn(&conversation, &counted);
    Ok((conversation, parent, torn, custom.or(ai), uncounted))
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
        let (history, _) = History::open(&path, "session", &dir, "model").unwrap();
        for (i, m) in messages.iter().enumerate() {
            let mut record = history.record(m, None, &i.to_string(), None);
            if let Some(u) = usage.get(i).filter(|u| u.is_object()) {
                record["message"]["usage"] = u.clone();
            }
            history.write(&mut history.state.lock().unwrap(), record, false).unwrap();
        }
        drop(history);
        let (history, _) = History::open(&path, "session", &dir, "model").unwrap();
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
    fn a_fork_restores_the_context_at_the_prompt_even_after_compaction() {
        let dir = std::env::temp_dir().join(format!("cs-fork-{}", uuid::Uuid::new_v4()));
        let original = dir.join("original.jsonl");
        let before = dir.join("before.jsonl");
        let after = dir.join("after.jsonl");
        let (source, _) = History::open(&original, "original", &dir, "test").unwrap();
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
        let (fork, prefix) = History::open(&before, "before", &dir, "test").unwrap();
        assert_eq!(prefix.messages().len(), 2);
        assert_eq!(prefix.messages()[1].as_concat_text(), "First answer");
        assert!(prefix.messages().iter().all(|m| m.metadata.agent_visible));
        assert!(prefix.messages().iter().all(inherited));
        assert!(prefix.messages()[1].metadata.inference.as_ref().unwrap().provider_session_id.is_none());
        let (after_fork, prefix) = History::open(&after, "after", &dir, "test").unwrap();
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
    fn a_fork_leaves_out_a_replacement_that_no_longer_counts() {
        let dir = std::env::temp_dir().join(format!("cs-fork-moved-{}", uuid::Uuid::new_v4()));
        let original = dir.join("original.jsonl");
        let fork = dir.join("fork.jsonl");
        let (source, _) = History::open(&original, "moved", &dir, "test").unwrap();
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
        let (source, read) = History::open(&original, "moved", &dir, "test").unwrap();
        assert!(read.messages().iter().all(|m| !m.is_compaction_summary()), "no longer read as a replacement");
        let mut second = Message::user().with_text("Second question");
        second.id = Some("two".into());
        source.message(&second, None).unwrap();
        drop(source);

        History::fork_before(&original, &fork, "fork", "two").unwrap();
        assert!(!std::fs::read_to_string(&fork).unwrap().contains("Earlier summary"));
        let (fork, prefix) = History::open(&fork, "fork", &dir, "test").unwrap();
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

    #[cfg(unix)]
    #[test]
    fn closing_the_writer_unlocks_even_with_an_inherited_descriptor() {
        let path = path();
        let writer = LockedWriter::acquire(&path).unwrap();
        let duplicate = writer.lock.as_ref().unwrap()._file.try_clone().unwrap();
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
        let (history, _) = History::with_writer(&path, "s", Path::new("."), "test", writer).unwrap();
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
        let (history, _) = History::open(&path, "s", Path::new("."), "test").unwrap();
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
    fn replay_prefers_the_saved_result_only_for_its_own_request() {
        let path = path();
        let (history, _) = History::open(&path, "s", Path::new("."), "test").unwrap();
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
        let (_, replay) = History::open(&path, "s", Path::new("."), "test").unwrap();
        assert!(replay.messages()[1].is_tool_response());
        assert!(serde_json::to_string(&replay.messages()[1]).unwrap().contains("actual result"));
        assert_eq!(replay.messages().len(), 5);
        assert!(serde_json::to_string(&replay.messages()[4]).unwrap().contains(UNKNOWN_OUTCOME));
        drop(history);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
