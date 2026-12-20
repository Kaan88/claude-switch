//! Background work (roadmap M3 S5 and M6): commands, and calls of MCP servers that took long.
//! `Bash` with `run_in_background` starts a command here and answers at once; a command that
//! reaches its time limit, or a long MCP call, moves here and goes on. `BashOutput` reads what it
//! wrote since the last read, and `KillShell` ends it. The work is ours, so whether it runs is
//! known, not guessed, and the model hears of its end (`crate::news`). It all ends with its session.
//!
//! Whether the model was told of an end is not kept here: it is read from the conversation
//! (`news::scan`) wherever it matters, so it cannot disagree with what the model has.

pub(crate) mod archive;
use archive::{Archive, PREVIEW};
use std::io::Read as _;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::news::Scan;

use rmcp::model::JsonObject;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::bash::{self, tree};
use super::capture::{Capture, CommandPreview, SavedCapture};
use super::{Context, Handler, Output, string};

/// How much of the output of listed work is kept: the newest part.
const KEEP: usize = 1024 * 1024;
/// How far past [`KEEP`] the kept part may grow before its oldest bytes go.
const SLACK: usize = 256 * 1024;
/// The first bytes of any command's output: the answer of a foreground command starts with them.
const HEAD: usize = 16 * 1024;
/// What one `BashOutput` answer shows of work that ended: the next part each time.
const PART: usize = 28_000;

/// How long work that was moved here may run in all. A command started with `run_in_background`
/// has no limit: it may be a server.
pub const MOVED_LIMIT: Duration = Duration::from_secs(4 * 3600);

/// The same for an MCP call: it may wait for a worker's job, which takes hours.
pub const CALL_MOVED_LIMIT: Duration = Duration::from_secs(12 * 3600);

/// What starts the answer of a Bash call with `run_in_background`, before the ID.
pub(crate) const STARTED: &str = "Command running in the background with ID: ";
/// What stands before the ID in the answer of a call that was moved here.
pub(crate) const MOVED: &str = "was moved to the background with ID: ";
/// What the model reads about work it will hear of (after OpenCode's `shell.ts`, MIT).
pub(crate) const WILL_HEAR: &str = "You will be told when it ends, with its result, also after your turn is over. Do \
     not wait for it, even if you need the result to go on: no sleeping, and no reading its output again and again. Go \
     on with work that does not depend on it, or end your turn.";

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// The session's background work, oldest first.
#[derive(Default)]
pub struct Shells {
    store: OnceLock<crate::store::Store>,
    /// The redactor the session's file shares with its session: every key used there.
    redactor: OnceLock<Arc<Mutex<crate::redact::Redactor>>>,
    // Serializes publication with a model change or transfer to a new session.
    pub(crate) sealed: Mutex<bool>,
    list: Mutex<Vec<Arc<Background>>>,
    next: AtomicU64,
    /// Told when something starts or ends.
    notify: Mutex<Option<Notify>>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Delivery {
    Automatic,
    User,
    Handover,
}

/// What ends the work.
enum Work {
    /// A subagent's run in the background (`crate::subagents`): `Subagents` ends it, and answers it
    /// through [`Shells::answered`].
    Agent,
    Command(tree::Tree),
    /// An MCP call: cancelled through its token. The server, the connection it goes over and the
    /// tool with its input tell whether another call is the same one.
    Call {
        cancel: CancellationToken,
        server: String,
        /// The server's connection, so that a server replaced under the same name is another one.
        connection: u64,
        tool: String,
        input: Value,
    },
    /// It ended with an earlier run of the session.
    Gone {
        call: bool,
        wait: Option<(String, String, Value)>,
    },
}

pub(crate) struct Background {
    /// Given when it is listed; a command that still runs in the foreground has none.
    id: OnceLock<String>,
    title: Mutex<String>,
    /// The tool call that started it.
    call: String,
    launch: OnceLock<String>,
    destination: Mutex<Option<Weak<Shells>>>,
    transferred_read: AtomicUsize,
    /// Number of saved user submissions required to lift Stop for this run.
    resume_at: AtomicU64,
    started_ms: i64,
    work: Work,
    /// What a call waits for, once that is known: the tool and its input. A bridge `run` that
    /// took long becomes the wait for the job it started.
    waiting: Mutex<Option<(String, Value)>>,
    out: Mutex<Buffer>,
    capture: Option<Mutex<Capture>>,
    saved_preview: Mutex<Option<CommandPreview>>,
    restored_log: Option<SavedCapture>,
    /// Bound before the first write, including for foreground commands.
    hide: Mutex<Option<Arc<Mutex<crate::redact::Redactor>>>>,
    killed: AtomicBool,
    expired: AtomicBool,
    end: Mutex<Option<(Ending, i64)>>,
    ended: tokio::sync::Notify,
    published_end: Mutex<bool>,
    published: Condvar,
}

/// The output of one piece of work: its first bytes and its newest ([`KEEP`] at most), so a
/// command that writes without end costs no more memory than one that writes little. Everything
/// that keeps or reads output goes through it.
#[derive(Default)]
struct Buffer {
    mask: crate::redact::OutputMask,
    archive: Option<Archive>,
    head: Vec<u8>,
    tail: Vec<u8>,
    /// Where `tail` starts in all the output.
    at: usize,
    /// All that was written.
    total: usize,
}

/// Keep byte offsets stable for binary output. Each malformed input byte
/// consumes exactly one byte in the saved text too.
fn preview(bytes: &[u8]) -> String {
    let mut bytes = bytes.to_vec();
    let mut pos = 0;
    while let Err(error) = std::str::from_utf8(&bytes[pos..]) {
        pos += error.valid_up_to();
        let n = error.error_len().unwrap_or(bytes.len() - pos);
        bytes[pos..pos + n].fill(b'?');
        pos += n;
    }
    String::from_utf8(bytes).unwrap()
}

impl Buffer {
    fn push(&mut self, bytes: &[u8]) {
        let first = (HEAD - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..first]);
        if let Some(file) = &self.archive
            && file.append(bytes).is_err()
        {
            // Keep draining even on a full disk. Report the gap in the output.
            self.archive = None;
        }
        self.tail.extend_from_slice(bytes);
        self.total += bytes.len();
        if self.tail.len() > KEEP + SLACK {
            if self.at == 0 {
                self.archive = Archive::new(&self.tail).ok();
            }
            let over = self.tail.len() - KEEP;
            self.tail.copy_within(over.., 0);
            self.tail.truncate(self.tail.len() - over);
            self.at += over;
            // A vector keeps the room it grew to: give back what a command that wrote a lot took.
            if self.tail.capacity() > KEEP + SLACK + 8192 {
                self.tail.shrink_to(KEEP + SLACK + 8192);
            }
        }
    }

    /// All the output that is kept, as the answer of a foreground command shows it.
    fn whole(&self) -> String {
        if self.at == 0 {
            // Nothing was cut: the tail is all of it (the head is a copy of its start).
            return String::from_utf8_lossy(&self.tail).into_owned();
        }
        let gap = self.at.saturating_sub(self.head.len());
        format!(
            "{}\n\n[... {gap} bytes written in the middle were not kept ...]\n\n{}",
            String::from_utf8_lossy(&self.head),
            String::from_utf8_lossy(&self.tail)
        )
    }

    /// Where what was not read starts, in all the output, and how many unread bytes were not kept.
    fn start(&self, read: usize) -> (usize, usize) {
        let from = read.max(self.at).min(self.total);
        (from, from.saturating_sub(read))
    }

    /// What was not read yet, and how many bytes of it were not kept.
    fn unread(&self, read: usize) -> (String, usize) {
        let (from, _) = self.start(read);
        let kept = self.archive.as_ref().map_or(0, Archive::kept);
        (String::from_utf8_lossy(&self.tail[from - self.at..]).into_owned(), from.saturating_sub(read.max(kept)))
    }

    /// The next `max` bytes of what was not read, ending at a character's end; they count as
    /// read. Also how many unread bytes were not kept, and how many follow this part.
    fn next_part(&self, read: usize, max: usize) -> (String, usize, usize) {
        let (from, lost) = self.start(read);
        let earlier = if lost > 0 {
            self.archive.as_ref().and_then(|f| f.range(read, (max + 1).min(self.total - read)).ok())
        } else {
            None
        };
        let (bytes, lost, from) = match &earlier {
            Some(block) => (block.as_slice(), 0, read),
            None => (&self.tail[from - self.at..], lost, from),
        };
        let mut n = max.min(bytes.len());
        while n > 0 && n < bytes.len() && (bytes[n] & 0xC0) == 0x80 {
            n -= 1;
        }
        if n == 0 {
            // Invalid UTF-8 (for example binary output) must still advance.
            n = max.min(bytes.len());
        }
        let text = String::from_utf8_lossy(&bytes[..n]).into_owned();
        let more = self.total - from - n;
        (text, lost, more)
    }
}

/// The latest record for an ID wins. A start without an end belongs to a
/// previous process on reopen. Conversation replacement leaves the output intact.
#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    pub id: String,
    pub call: String,
    #[serde(default)]
    pub launch: Option<String>,
    #[serde(default, rename = "resume")]
    pub resume_at: u64,
    pub title: String,
    pub start: i64,
    pub wait: Option<(String, String, Value)>,
    pub end: Option<(Ending, i64)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub killed: bool,
    pub at: usize,
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<SavedCapture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<CommandPreview>,
    pub file: Option<String>,
    #[serde(skip)]
    pub archive: Option<Archive>,
}

/// How background work ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ending {
    /// A command's exit code; for an MCP call 0, or 1 when it answered with an error.
    Exit(i32),
    Killed,
    Failed(String),
    /// Ended after [`MOVED_LIMIT`] or [`CALL_MOVED_LIMIT`].
    Expired,
    /// It ended when an earlier run of the session closed.
    Lost,
}

/// One piece of background work as the Shells panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInfo {
    pub id: String,
    /// The call's description, else the command.
    pub title: String,
    /// It is a call of an MCP server, not a command.
    pub is_call: bool,
    pub started_ms: i64,
    /// How it ended and when (Unix ms); `None` while it runs.
    pub ended: Option<(Ending, i64)>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl Background {
    fn new(title: String, call: &str, work: Work, capture: Option<Capture>) -> Background {
        Background {
            id: OnceLock::new(),
            title: Mutex::new(title),
            call: call.to_owned(),
            launch: OnceLock::new(),
            destination: Mutex::default(),
            transferred_read: AtomicUsize::new(0),
            resume_at: AtomicU64::new(0),
            started_ms: now_ms(),
            work,
            waiting: Mutex::new(None),
            out: Mutex::default(),
            capture: capture.map(Mutex::new),
            saved_preview: Mutex::default(),
            restored_log: None,
            hide: Mutex::new(None),
            killed: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            end: Mutex::default(),
            ended: tokio::sync::Notify::new(),
            published_end: Mutex::default(),
            published: Condvar::new(),
        }
    }

    pub(crate) fn id(&self) -> &str {
        self.id.get().map_or("", String::as_str)
    }

    /// The tool call that started it.
    pub(crate) fn call(&self) -> &str {
        &self.call
    }

    pub(crate) fn title(&self) -> String {
        self.title.lock().unwrap().clone()
    }

    // The same IDs survive restoration, when there is no live child or tree.
    pub(crate) fn is_agent(&self) -> bool {
        self.id().starts_with("agent_")
    }

    pub(crate) fn is_call(&self) -> bool {
        matches!(self.work, Work::Call { .. } | Work::Gone { call: true, .. })
    }

    pub(crate) fn ending(&self) -> Option<Ending> {
        self.end.lock().unwrap().as_ref().map(|(e, _)| e.clone())
    }

    /// How long it ran; `None` while it runs.
    pub(crate) fn lasted(&self) -> Option<Duration> {
        let (_, at) = self.end.lock().unwrap().clone()?;
        Some(Duration::from_millis(u64::try_from(at - self.started_ms).unwrap_or(0)))
    }

    /// A call's server, tool and input: what it waits for, which another call may wait for too.
    pub(crate) fn waits_for(&self) -> Option<(String, String, Value)> {
        if let Work::Gone { wait, .. } = &self.work {
            return wait.clone();
        }
        let Work::Call { server, tool, input, .. } = &self.work else { return None };
        let (tool, input) = self.waiting.lock().unwrap().clone().unwrap_or_else(|| (tool.clone(), input.clone()));
        Some((server.clone(), tool, input))
    }

    /// Names what a call waits for, once that is known, and names the work by it.
    pub(crate) fn set_waiting(&self, shells: &Weak<Shells>, tool: &str, input: Value) {
        let Work::Call { server, .. } = &self.work else { return };
        let previous = shells.upgrade();
        let gate = previous.as_ref().map(|s| s.sealed.lock().unwrap());
        let next = self.destination.lock().unwrap().clone();
        if let Some(next) = next
            && !next.ptr_eq(shells)
        {
            drop(gate);
            return self.set_waiting(&next, tool, input);
        }
        let (Some(shells), Some(sealed)) = (previous.as_ref(), gate) else { return };
        if *sealed {
            return;
        }
        *self.title.lock().unwrap() = crate::news::call_title(server, tool, &input);
        *self.waiting.lock().unwrap() = Some((tool.to_owned(), input));
        shells.save(self);
    }

    pub(crate) fn cancel_token(&self) -> Option<CancellationToken> {
        match &self.work {
            Work::Call { cancel, .. } => Some(cancel.clone()),
            _ => None,
        }
    }

    /// Ends it on purpose: the model is not told.
    pub(crate) fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        self.stop();
    }

    fn stop(&self) {
        match &self.work {
            Work::Command(tree) => tree.end(),
            Work::Call { cancel, .. } => cancel.cancel(),
            Work::Agent | Work::Gone { .. } => {}
        }
    }

    pub(crate) fn collect(&self, bytes: &[u8]) {
        self.release(bytes, false);
    }

    fn release(&self, bytes: &[u8], eof: bool) {
        let hide = self.hide.lock().unwrap().clone();
        let mut out = self.out.lock().unwrap();
        let ready;
        let bytes = if let Some(hide) = hide {
            ready = out.mask.release(&hide.lock().unwrap(), bytes, eof);
            ready.as_slice()
        } else {
            bytes
        };
        if let Some(capture) = &self.capture {
            capture.lock().unwrap().push(bytes);
        } else {
            out.push(bytes);
        }
    }

    fn record(&self, from: usize, checkpoint: bool) -> Record {
        let from = from.max(self.transferred_read.load(Ordering::Acquire));
        let end = self.end.lock().unwrap().clone();
        let capture = self
            .capture
            .as_ref()
            .and_then(|capture| {
                let mut capture = capture.lock().unwrap();
                if end.is_none() && checkpoint {
                    self.update_preview(&mut capture, from);
                }
                (end.is_some() || checkpoint).then(|| capture.saved()).flatten()
            })
            .or_else(|| self.restored_log.clone());
        let command_preview = self.saved_preview.lock().unwrap().clone();
        let mut out = self.out.lock().unwrap();
        // Small answers fit in the end record. Larger ones leave a preview
        // and a reference to the full byte stream.
        if end.is_some() && out.total > PREVIEW && out.at == 0 && out.archive.is_none() {
            out.archive = Archive::new(&out.tail).ok();
        }
        let mut skip = out.tail.len().saturating_sub(PREVIEW);
        // The persisted preview must start on a character boundary. Replacing
        // half a character on reopen would change every later byte offset.
        while skip > 0
            && skip < out.tail.len()
            && skip < out.tail.len().saturating_sub(PREVIEW) + 3
            && (out.tail[skip] & 0xC0) == 0x80
        {
            skip += 1;
        }
        if end.is_some() && skip > 0 {
            out.tail.drain(..skip);
            out.at += skip;
        }
        Record {
            id: self.id().into(),
            call: self.call.clone(),
            launch: self.launch.get().cloned(),
            resume_at: self.resume_at.load(Ordering::Acquire),
            title: self.title(),
            start: self.started_ms,
            wait: self.waits_for().filter(|(_, tool, _)| tool == "result"),
            at: out.at,
            capture,
            preview: command_preview,
            file: out.archive.as_ref().filter(|_| end.is_some()).map(|_| uuid::Uuid::new_v4().to_string()),
            archive: out.archive.clone(),
            output: if end.is_some() { preview(&out.tail) } else { String::new() },
            end,
            killed: self.killed.load(Ordering::Acquire),
        }
    }

    pub(crate) fn finish(&self, ending: Ending, shells: &Weak<Shells>) {
        let owner = shells.upgrade();
        let gate = owner.as_ref().map(|s| s.sealed.lock().unwrap());
        let next = self.destination.lock().unwrap().clone();
        if let Some(next) = next
            && !next.ptr_eq(shells)
        {
            drop(gate);
            return self.finish(ending, &next);
        }
        let mut end = self.end.lock().unwrap();
        if end.is_some() {
            return;
        }
        let ending = match ending {
            _ if self.killed.load(Ordering::SeqCst) => Ending::Killed,
            _ if self.expired.load(Ordering::SeqCst) => Ending::Expired,
            e => e,
        };
        self.release(&[], true);
        let killed = ending == Ending::Killed;
        if let Some(capture) = &self.capture {
            let mut capture = capture.lock().unwrap();
            let from = owner
                .as_ref()
                .and_then(|s| s.store.get())
                .map_or(0, |store| store.answered().offset(self.id()))
                .max(self.transferred_read.load(Ordering::Acquire));
            self.update_preview(&mut capture, from);
            capture.finish();
        }
        *end = Some((ending, now_ms()));
        drop(end);
        let listed = self.id.get().is_some() && gate.as_deref() == Some(&false);
        if listed && let Some(s) = &owner {
            s.save(self);
        }
        if killed {
            self.release_capture();
        }
        *self.published_end.lock().unwrap() = true;
        drop(gate);
        self.ended.notify_waiters();
        self.published.notify_all();
        if listed && let Some(s) = owner {
            s.notify();
        }
    }

    /// Waits, without an async runtime, until the ending is published: the waiter does that once
    /// the process and its output are finished, so a caller that ends the work and at once reads
    /// its state does not find it running still. Gives up after half a minute.
    pub(crate) fn wait_ended(&self) -> bool {
        self.wait_ended_within(Duration::from_secs(30))
    }

    /// As [`Self::wait_ended`], giving up after `limit`.
    pub(crate) fn wait_ended_within(&self, limit: Duration) -> bool {
        let end = self.published_end.lock().unwrap();
        let (end, _) = self.published.wait_timeout_while(end, limit, |end| !*end).unwrap_or_else(|e| e.into_inner());
        *end
    }

    /// Its process ended but its end is not published yet: its output may still be draining.
    pub(crate) fn draining(&self) -> bool {
        matches!(&self.work, Work::Command(tree) if tree.has_exited()) && self.end.lock().unwrap().is_none()
    }

    fn release_capture(&self) {
        if let Some(capture) = &self.capture {
            capture.lock().unwrap().released_summary();
        }
    }

    /// Waits for its end.
    pub(crate) async fn wait(&self) {
        loop {
            let ended = self.ended.notified();
            if self.end.lock().unwrap().is_some() {
                return;
            }
            ended.await;
        }
    }

    /// What was not read yet, and how many bytes of it were not kept.
    pub(crate) fn unread(&self, read: usize) -> (String, usize) {
        self.out.lock().unwrap().unread(read)
    }

    /// Capture the receipt under the same lock as the page. A writer
    /// can add bytes immediately after the lock is dropped.
    fn part(&self, read: usize, max: usize) -> (String, usize, usize, usize) {
        let out = self.out.lock().unwrap();
        let (text, lost, more) = out.next_part(read, max);
        (text, lost, more, out.total - more)
    }

    pub(crate) fn command_preview(&self, read: usize) -> Option<(String, String, usize)> {
        self.read_command(read, None)
    }

    fn update_preview(&self, capture: &mut Capture, from: usize) {
        let mut saved = self.saved_preview.lock().unwrap();
        *saved = Some(CommandPreview::retain(capture.ledger_preview(from), saved.as_ref()));
    }

    fn read_command(&self, read: usize, filter: Option<&regex::Regex>) -> Option<(String, String, usize)> {
        let (mut text, note, to) = self.command_parts(read, filter)?;
        self.keep_out(&mut text);
        Some((text, note, to))
    }
    fn command_parts(&self, read: usize, filter: Option<&regex::Regex>) -> Option<(String, String, usize)> {
        let read = read.max(self.transferred_read.load(Ordering::Acquire));
        let running = self.ending().is_none();
        const NOTE: &str =
            "The full command log is unavailable here or its redaction keys are unknown. Showing the retained preview.";
        let saved = self.saved_preview.lock().unwrap().clone();
        if let Some(capture) = &self.capture {
            let mut capture = capture.lock().unwrap();
            let complete_log = saved.as_ref().is_none_or(|p| p.end() <= capture.total());
            let here = self.destination.lock().unwrap().is_none();
            if complete_log
                && here
                && let Some(text) = capture.try_preview_at(read, filter)
            {
                capture.released_summary();
                return Some((text, String::new(), capture.total()));
            }
            let preview = if running {
                CommandPreview::retain(capture.ledger_preview(read), saved.as_ref())
            } else {
                saved.unwrap_or_else(|| CommandPreview::unavailable(read))
            };
            capture.released_summary();
            return Some(preview.parts(read, filter, NOTE));
        }
        saved.map(|preview| preview.parts(read, filter, NOTE))
    }

    /// All the output that is kept.
    pub(crate) fn output(&self) -> String {
        let mut text = self
            .command_preview(0)
            .map_or_else(|| self.out.lock().unwrap().whole(), |(text, note, _)| output_with_note(text, &note));
        self.keep_out(&mut text);
        text
    }

    /// A guest's output is read masked with the session's redactor: every key used in the
    /// session it came from stays out of what this session is shown and told, as of its file.
    /// Each key as `*` of its own length, so byte offsets hold.
    fn keep_out(&self, text: &mut String) {
        if let Some(redactor) = self.hide.lock().unwrap().as_ref() {
            redactor.lock().unwrap().output(text);
        }
    }

    pub(crate) fn total(&self) -> usize {
        self.out.lock().unwrap().total
    }

    /// For tests: work that ended as `ending` says, listed as `id`.
    #[cfg(test)]
    pub(crate) fn test_ended(id: &str, title: &str, is_call: bool, ending: Ending) -> Arc<Background> {
        let b = Arc::new(Background::new(title.to_owned(), "test", Work::Gone { call: is_call, wait: None }, None));
        let _ = b.id.set(id.to_owned());
        *b.end.lock().unwrap() = Some((ending, b.started_ms));
        b
    }
}

/// Starts `command`, not listed yet. `call` is the tool call's id.
pub(crate) fn spawn(
    cx: &Context,
    call: &str,
    command: &str,
    description: Option<&str>,
    mut cmd: Command,
    sandboxed: bool,
) -> Result<Arc<Background>, String> {
    let capture = Capture::new(cx);
    let (mut reader, writer) = std::io::pipe().map_err(|e| format!("Cannot start the shell: {e}"))?;
    let writer2 = writer.try_clone().map_err(|e| format!("Cannot start the shell: {e}"))?;
    cmd.stdout(writer).stderr(writer2);
    // Takes the command, and with it the pipe's write ends: only the child holds them now.
    let (tree, _) = tree::Tree::spawn(cmd, sandboxed).map_err(|e| format!("Cannot start the shell: {e}"))?;
    let title = description.map(str::trim).filter(|d| !d.is_empty()).unwrap_or(command).to_owned();
    let shell = Arc::new(Background::new(title, call, Work::Command(tree), Some(capture)));
    *shell.hide.lock().unwrap() = cx.shells.keeps_out();
    let collect = {
        let shell = shell.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => shell.collect(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        shell.capture.as_ref().unwrap().lock().unwrap().mark_incomplete();
                        break;
                    }
                }
            }
        })
    };
    let (waiting, shells) = (shell.clone(), Arc::downgrade(&cx.shells));
    std::thread::spawn(move || {
        let Work::Command(tree) = &waiting.work else { return };
        let waited = tree.wait();
        // What it left running ends with it, so the output pipe closes.
        tree.end();
        let _ = collect.join();
        waiting.finish(waited.map_or_else(|e| Ending::Failed(e.to_string()), Ending::Exit), &shells);
    });
    Ok(shell)
}

impl Shells {
    pub fn set_notify(&self, notify: Notify) {
        *self.notify.lock().unwrap() = Some(notify);
    }

    fn notify(&self) {
        let notify = self.notify.lock().unwrap().clone();
        if let Some(n) = notify {
            n();
        }
    }

    pub fn list(&self) -> Vec<ShellInfo> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .filter(|b| !b.is_agent())
            .map(|b| ShellInfo {
                id: b.id().to_owned(),
                title: b.title(),
                is_call: b.is_call(),
                started_ms: b.started_ms,
                ended: b.end.lock().unwrap().clone(),
            })
            .collect()
    }

    pub(crate) fn find(&self, id: &str) -> Option<Arc<Background>> {
        self.list.lock().unwrap().iter().find(|b| b.id() == id).cloned()
    }

    pub(super) fn saved_log_preview(&self, path: &std::path::Path) -> String {
        let path = super::shown(path);
        let note = "Redaction keys for this log are unknown. Showing the retained preview.";
        self.list
            .lock()
            .unwrap()
            .iter()
            .find_map(|item| {
                let saved = item.saved_preview.lock().unwrap();
                let preview = saved.as_ref().filter(|preview| preview.log.as_deref() == Some(path.as_str()))?;
                let mut text = preview.show(0, None, note).0;
                item.keep_out(&mut text);
                Some(text)
            })
            .unwrap_or_else(|| format!("[{note} Full command log location: {path}]"))
    }

    /// Ends everything that still runs.
    pub fn end_all(&self) {
        let running: Vec<_> =
            self.list.lock().unwrap().iter().filter(|b| b.end.lock().unwrap().is_none()).cloned().collect();
        for shell in running {
            shell.kill();
        }
    }

    #[cfg(test)]
    pub(crate) fn fixture(self: &Arc<Self>, job: bool) -> Arc<Background> {
        let work = if job {
            Work::Call {
                cancel: CancellationToken::new(),
                server: "w".into(),
                connection: 0,
                tool: "result".into(),
                input: json!({"job":"job_1"}),
            }
        } else {
            Work::Gone { call: false, wait: None }
        };
        let b = Arc::new(Background::new("work".into(), "launch", work, None));
        *b.hide.lock().unwrap() = self.keeps_out();
        self.add(&b, None);
        b
    }

    #[cfg(test)]
    pub(crate) fn fixture_command(
        cx: &Context,
        root: &std::path::Path,
        memory_only: bool,
    ) -> (Arc<Background>, std::path::PathBuf) {
        let (capture, path) = if memory_only {
            let blocked = root.join("blocked-cache");
            std::fs::write(&blocked, []).unwrap();
            (Capture::with_locations(cx, &blocked, || Ok(blocked.clone())), std::path::PathBuf::new())
        } else {
            Capture::fixture(cx, root)
        };
        let b =
            Arc::new(Background::new("work".into(), "launch", Work::Gone { call: false, wait: None }, Some(capture)));
        cx.shells.add(&b, None);
        (b, path)
    }

    fn save(&self, item: &Background) {
        self.save_work(item, false);
    }

    #[cfg(test)]
    pub(crate) fn fixture_cached_command(cx: &Context) -> (Arc<Background>, std::path::PathBuf) {
        let capture = Capture::new(cx);
        let path = capture.path_for_test();
        assert!(path.is_file());
        let b =
            Arc::new(Background::new("work".into(), "launch", Work::Gone { call: false, wait: None }, Some(capture)));
        cx.shells.add(&b, None);
        (b, path)
    }

    /// A listed command whose process is `tree`, with nobody waiting for it.
    #[cfg(test)]
    pub(crate) fn fixture_process(
        cx: &Context,
        root: &std::path::Path,
        tree: tree::Tree,
    ) -> (Arc<Background>, std::path::PathBuf) {
        let (capture, path) = Capture::fixture(cx, root);
        let b = Arc::new(Background::new("work".into(), "launch", Work::Command(tree), Some(capture)));
        cx.shells.add(&b, None);
        (b, path)
    }

    /// Whether something holds the publication gate.
    #[cfg(test)]
    pub(crate) fn gate_held(&self) -> bool {
        self.sealed.try_lock().is_err()
    }

    /// Holds the list, which closing takes under the gate to look for work that ended.
    #[cfg(test)]
    pub(crate) fn hold_list(&self) -> MutexGuard<'_, Vec<Arc<Background>>> {
        self.list.lock().unwrap()
    }

    fn save_work(&self, item: &Background, checkpoint: bool) {
        if let Some(store) = self.store.get() {
            let mut record = item.record(store.answered().offset(item.id()), checkpoint);
            if item.destination.lock().unwrap().is_some() {
                record.call.clear();
                record.launch = None;
                record.capture = None;
            }
            store.record(record);
        }
    }

    fn users(&self) -> u64 {
        self.store.get().map_or(0, crate::store::Store::users)
    }

    fn paused(&self, work: &Background) -> bool {
        work.resume_at.load(Ordering::Acquire) > self.users()
    }

    /// A new automatic round may start new work. Only an actual, saved
    /// submission releases the executions in this snapshot.
    pub(crate) fn pause_running(&self) {
        let gate = self.sealed.lock().unwrap();
        if *gate {
            return;
        }
        let resume_at = self.users() + 1;
        let running: Vec<_> = self.list.lock().unwrap().iter().filter(|b| b.ending().is_none()).cloned().collect();
        for b in running {
            if b.resume_at.swap(resume_at, Ordering::AcqRel) != resume_at || b.capture.is_some() {
                self.save_work(&b, true);
            }
        }
    }

    /// The caller holds the publication gate through the final flush or writer release.
    pub(crate) fn checkpoint_commands(&self) {
        let Some(store) = self.store.get() else { return };
        let scan = store.answered();
        let work = self.list.lock().unwrap().clone();
        for item in work {
            if item.capture.is_some() && item.ending().is_none() && !scan.told.contains(item.id()) {
                self.save_work(&item, true);
            }
        }
    }

    /// Work whose process already ended gets time to drain its output and save its final record
    /// before the ledger is sealed: at most `limit` in all. Work still running is not waited for.
    /// The caller holds the publication gate and hands it over; it comes back held.
    pub(crate) fn drain_ended<'a>(&'a self, gate: MutexGuard<'a, bool>, limit: Duration) -> MutexGuard<'a, bool> {
        let deadline = Instant::now() + limit;
        let mut gate = gate;
        while !*gate {
            let ended = self.list.lock().unwrap().iter().find(|b| b.draining()).cloned();
            let Some(ended) = ended else { break };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            drop(gate);
            ended.wait_ended_within(left);
            gate = self.sealed.lock().unwrap();
        }
        gate
    }

    pub(crate) fn pending(&self, scan: &Scan, delivery: Delivery) -> Vec<Arc<Background>> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .filter(|b| {
                (b.call().is_empty()
                    || b.destination.lock().unwrap().is_some()
                    || b.launch.get().map_or_else(|| scan.calls.contains(b.call()), |id| scan.launches.contains(id)))
                    && (delivery != Delivery::Automatic || !self.paused(b))
                    && !scan.told.contains(b.id())
                    && !b.killed.load(Ordering::SeqCst)
                    && match b.ending() {
                        None => delivery == Delivery::Handover,
                        Some(Ending::Killed) => false,
                        Some(_) => true,
                    }
            })
            .cloned()
            .collect()
    }

    pub(crate) fn news(
        &self,
        scan: &Scan,
        steered: bool,
        delivery: Delivery,
    ) -> Option<oi_kit_provider_types::conversation::message::Message> {
        let ended = self.pending(scan, delivery);
        (!ended.is_empty()).then(|| crate::news::message(&ended, steered, scan))
    }

    pub(crate) fn restore(&self, cx: &Context, store: crate::store::Store, records: Vec<Record>, known: usize) {
        let _ = self.store.set(store);
        // Commands and calls share a counter. Child runs (including resumes)
        // have their own UUIDs. Preserve launch order and key by the full ID.
        let mut positions = std::collections::HashMap::new();
        let mut latest = Vec::new();
        for (index, record) in records.into_iter().enumerate() {
            if let Some(n) = record.id.split_once('_').and_then(|(_, n)| n.parse::<u64>().ok()) {
                self.next.fetch_max(n, Ordering::Relaxed);
            }
            let pos = *positions.entry(record.id.clone()).or_insert(latest.len());
            let entry = (record, index >= known);
            if pos == latest.len() {
                latest.push(entry);
            } else {
                latest[pos] = entry;
            }
        }
        for (record, imported) in latest {
            self.install(cx, record, imported);
        }
    }

    /// The redactor of the session these shells belong to, once it is known.
    pub(crate) fn mask_output(&self, redactor: Arc<Mutex<crate::redact::Redactor>>) {
        let _ = self.redactor.set(redactor);
    }

    fn keeps_out(&self) -> Option<Arc<Mutex<crate::redact::Redactor>>> {
        self.redactor.get().cloned()
    }

    fn install(&self, cx: &Context, r: Record, transfer: bool) {
        let had_log = r.capture.is_some();
        // The stored preview was masked with the keys of the session that made it, which may not
        // include this one's. What this session keeps and tells is a copy with its keys hidden
        // too; the stored record stays as it is.
        let mut preview = r.preview;
        if let Some(preview) = &mut preview {
            preview.hide(&cx.command_output);
        }
        let capture = r.capture.clone().and_then(|saved| Capture::restore(cx, saved));
        let mut b =
            Background::new(r.title, &r.call, Work::Gone { call: r.id.starts_with("call_"), wait: r.wait }, capture);
        *b.hide.get_mut().unwrap() = self.keeps_out();
        b.started_ms = r.start;
        *b.resume_at.get_mut() = r.resume_at;
        let _ = b.id.set(r.id);
        b.restored_log = r.capture;
        *b.saved_preview.get_mut().unwrap() = preview.or_else(|| {
            (had_log || (b.id().starts_with("bash_") && r.output.is_empty() && r.at == 0 && r.file.is_none()))
                .then(|| CommandPreview::unavailable(0))
        });
        if let Some(launch) = r.launch {
            let _ = b.launch.set(launch);
        }
        let out = b.out.get_mut().unwrap();
        out.total = r.at;
        out.at = r.at;
        out.push(r.output.as_bytes());
        out.archive = r.archive;
        *b.end.get_mut().unwrap() =
            Some(r.end.unwrap_or_else(|| (if r.killed { Ending::Killed } else { Ending::Lost }, now_ms())));
        if transfer {
            self.save(&b);
        }
        self.list.lock().unwrap().push(Arc::new(b));
    }

    /// Imported entries have no local launch call. Their output is still
    /// available to BashOutput in the new session, including after restart.
    pub(crate) fn transfer(&self, scan: &Scan, cx: &Context) -> Vec<Arc<Background>> {
        let target = &cx.shells;
        let mut running = Vec::new();
        target.next.fetch_max(self.next.load(Ordering::Relaxed), Ordering::Relaxed);
        for b in self.pending(scan, Delivery::Handover) {
            let mut record = b.record(scan.offset(b.id()), true);
            // The destination's file gets a copy masked with its own keys, as `install` keeps.
            if let Some(preview) = &mut record.preview {
                preview.hide(&cx.command_output);
            }
            record.call.clear();
            record.launch = None;
            record.capture = None;
            record.archive = record.archive.as_ref().map(Archive::for_transfer);
            record.resume_at = if self.paused(&b) { target.users() + 1 } else { 0 };
            // Masked before it is the destination's: of its file and of what it reads.
            if let Some(redactor) = target.keeps_out() {
                redactor.lock().unwrap().output(&mut record.output);
            }
            if record.end.is_none() {
                if let Some(store) = target.store.get() {
                    store.record(record);
                }
                running.push(b);
            } else {
                target.install(cx, record, true);
            }
        }
        running
    }

    /// The source gate is still held. Redirect existing waiters only after the
    /// destination saved every record, so a failed handover leaves them intact.
    pub(crate) fn adopt_running(&self, cx: &Context, running: Vec<Arc<Background>>) {
        let target = &cx.shells;
        let answered = self.store.get().map(crate::store::Store::answered);
        if running.is_empty() {
            return;
        }
        let mut source = self.list.lock().unwrap();
        let mut dest = target.list.lock().unwrap();
        for b in running {
            if let Some(capture) = &b.capture {
                capture.lock().unwrap().hand_over(&cx.command_output);
            }
            // Its kept preview was masked with the source's keys. What the destination is told
            // of it, and saves from now on, hides its own keys too.
            if let Some(preview) = b.saved_preview.lock().unwrap().as_mut() {
                preview.hide(&cx.command_output);
            }
            if let Some(scan) = &answered {
                b.transferred_read.fetch_max(scan.offset(b.id()), Ordering::AcqRel);
            }
            let resume = if self.paused(&b) { target.users() + 1 } else { 0 };
            b.resume_at.store(resume, Ordering::Release);
            *b.destination.lock().unwrap() = Some(Arc::downgrade(target));
            *b.hide.lock().unwrap() = target.keeps_out();
            source.retain(|old| !Arc::ptr_eq(old, &b));
            dest.push(b);
        }
        drop(dest);
        drop(source);
        target.notify();
    }

    /// Register each execution under its own ID and its launching message,
    /// even when the provider has reused an earlier tool request ID.
    fn register(&self, shell: &Arc<Background>, id: String) {
        let gate = self.sealed.lock().unwrap();
        let _ = shell.id.set(id);
        *shell.hide.lock().unwrap() = self.keeps_out();
        if let Some(launch) = self.store.get().and_then(|s| s.launch_message(shell.call())) {
            let _ = shell.launch.set(launch);
        }
        self.list.lock().unwrap().push(shell.clone());
        self.save(shell);
        drop(gate);
        self.notify();
    }

    /// Lists a subagent's background run, started by the Task call `call`, under its own ID. The
    /// start is a record of the ledger at once, and the run is known by its launching message: an
    /// answer that comes before the step's tool responses are saved is kept (`Background::launch`).
    pub(crate) fn agent(self: &Arc<Self>, title: String, call: &str) -> Arc<Background> {
        // Each execution, including a resume, has its own durable work ID.
        let work = Arc::new(Background::new(title, call, Work::Agent, None));
        self.register(&work, format!("agent_{}", uuid::Uuid::new_v4().simple()));
        work
    }

    /// The subagent's run `work` ended with `answer`: its end goes into the ledger like any other.
    pub(crate) fn answered(self: &Arc<Self>, work: &Background, answer: &Result<String, String>, stopped: bool) {
        let text = match answer {
            Ok(t) | Err(t) => t,
        };
        work.collect(text.as_bytes());
        work.finish(
            if stopped { Ending::Killed } else { Ending::Exit(i32::from(answer.is_err())) },
            &Arc::downgrade(self),
        );
    }

    #[cfg(test)]
    pub(crate) fn fixture_child(&self, id: String) -> Arc<Background> {
        let b = Arc::new(Background::new("child".into(), "task", Work::Gone { call: false, wait: None }, None));
        self.register(&b, id);
        b
    }

    /// Lists the work, giving it its ID.
    fn add(self: &Arc<Self>, shell: &Arc<Background>, limit: Option<Duration>) -> String {
        let kind = if shell.is_call() { "call" } else { "bash" };
        let id = format!("{kind}_{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        self.register(shell, id.clone());
        if let Some(limit) = limit {
            let shell = Arc::downgrade(shell);
            crate::runtime::get().spawn(async move {
                tokio::time::sleep(limit).await;
                if let Some(shell) = shell.upgrade()
                    && shell.ending().is_none()
                {
                    shell.expired.store(true, Ordering::SeqCst);
                    shell.stop();
                }
            });
        }
        id
    }

    /// Starts `command` in the background and answers with its id.
    pub(crate) fn start(
        self: &Arc<Self>,
        cx: &Context,
        call: &str,
        command: &str,
        description: Option<&str>,
        cmd: Command,
        sandboxed: bool,
    ) -> Output {
        let shell = spawn(cx, call, command, description, cmd, sandboxed)?;
        let id = self.add(&shell, None);
        let hear = if cx.wake { format!(" {WILL_HEAR}") } else { String::new() };
        Ok(format!("{STARTED}{id}. Read its output with BashOutput and end it with KillShell.{hear}"))
    }

    /// Takes over a command that reached its time limit in the foreground.
    pub(crate) fn take_over(
        self: &Arc<Self>,
        shell: &Arc<Background>,
        waited: Duration,
        limit: Duration,
        step: Option<&crate::store::Loaded>,
    ) -> String {
        let id = self.add(shell, Some(limit));
        let (so_far, note, to) = shell.command_preview(0).expect("a moved shell has capture");
        let so_far = output_with_note(so_far, &note);
        if let Some(step) = step {
            step.reads().read(shell.call(), &id, to, false);
        }
        let so_far = if so_far.trim().is_empty() { "(no output yet)".to_owned() } else { so_far };
        format!(
            "{so_far}\n\nThe command did not finish in {} seconds and {MOVED}{id}. It goes on there: do not start it \
             again. {WILL_HEAR} BashOutput reads what it writes, KillShell ends it, and it is ended after {}.",
            waited.as_secs(),
            crate::news::duration(limit)
        )
    }

    /// Lists a call of an MCP server that goes on in the background, and gives its ID. `answer`
    /// is made once the work is listed (it may name what the call waits for, `set_waiting`), and
    /// gives the call's text and whether that is an error.
    pub(crate) fn add_call<F, Fut>(
        self: &Arc<Self>,
        call: &str,
        (server, tool, input): (String, String, Value),
        connection: u64,
        cancel: CancellationToken,
        answer: F,
    ) -> String
    where
        F: FnOnce(Arc<Background>) -> Fut,
        Fut: Future<Output = (String, bool)> + Send + 'static,
    {
        let title = crate::news::call_title(&server, &tool, &input);
        let work = Arc::new(Background::new(title, call, Work::Call { cancel, server, connection, tool, input }, None));
        *work.hide.lock().unwrap() = self.keeps_out();
        let id = self.add(&work, Some(CALL_MOVED_LIMIT));
        let shells = Arc::downgrade(self);
        let answer = answer(work.clone());
        crate::runtime::get().spawn(async move {
            let (text, is_error) = answer.await;
            work.collect(text.as_bytes());
            work.finish(Ending::Exit(i32::from(is_error)), &shells);
        });
        id
    }

    /// The ID of background work that already does what this call would: the same call over the
    /// same connection, or the waits for every job it names. A call that only looks
    /// (`wait_seconds: 0`) is not one.
    pub(crate) fn same_call(&self, server: &str, connection: u64, tool: &str, input: &Value) -> Option<String> {
        if input["wait_seconds"].as_f64() == Some(0.0) {
            return None;
        }
        let running = self.calls(server, connection);
        let of_tool =
            || running.iter().filter_map(|b| b.waits_for().filter(|(_, t, _)| t == tool).map(|(_, _, i)| (b.id(), i)));
        if let Some((id, _)) = of_tool().find(|(_, i)| *i == *input) {
            return Some(id.to_owned());
        }
        let jobs = crate::news::jobs(input);
        let ids: Option<Vec<&str>> =
            jobs.iter().map(|j| of_tool().find(|(_, i)| crate::news::waits_only_for(i, j)).map(|(id, _)| id)).collect();
        ids.filter(|ids| !ids.is_empty()).map(|ids| ids.join(", "))
    }

    /// A tracked job has exactly one bridge wait, including a zero-second
    /// lookup. Never start a second request in the gap before it completes.
    pub(crate) fn answer_of(&self, server: &str, input: &Value, request: &str, scan: &mut Scan) -> Option<String> {
        use crate::news::ALREADY;
        let list = self.list.lock().unwrap();
        let mut answered = Vec::new();
        let mut waiting = Vec::new();
        let mut unknown = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for job in crate::news::jobs(input) {
            let Some(b) = list.iter().rev().find(|b| {
                b.waits_for()
                    .is_some_and(|(s, t, i)| s == server && t == "result" && crate::news::waits_only_for(&i, job))
                    && (self.paused(b) || matches!(b.ending(), None | Some(Ending::Exit(0))))
            }) else {
                unknown.push(job);
                continue;
            };
            if !seen.insert(b.id()) {
                continue;
            }
            if self.paused(b) {
                return Some("The result waits for a message from the user.".into());
            }
            if b.ending().is_some() {
                answered.push(b);
            } else {
                waiting.push(b.id());
            }
        }
        if seen.is_empty() {
            return None;
        }
        let mut text = String::new();
        if !answered.is_empty() {
            text.push_str(&format!("{ALREADY}{}.\n", answered.iter().map(|b| b.id()).collect::<Vec<_>>().join(", ")));
        }
        for b in answered {
            let id = b.id();
            if scan.told.contains(id) {
                text.push_str(&format!("{id}: already reported. BashOutput gives any remaining output.\n"));
                continue;
            }
            text.push_str(&format!("{id} {}\n", status_line(b, b.ending())));
            let (part, lost, more, to) = b.part(scan.offset(id), PART);
            text.push_str(&part);
            if lost > 0 {
                text.push_str(&format!("\n[{lost} bytes of its output were not kept]"));
            }
            if more > 0 {
                text.push_str(&format!("\n[{more} more bytes: BashOutput gives the rest, part by part.]"));
            }
            text.push('\n');
            scan.read(request, id, to, true);
        }
        if !waiting.is_empty() {
            text.push_str(&format!(
                "Not made again: the background already waits for this ({}). {WILL_HEAR}\n",
                waiting.join(", ")
            ));
        }
        if !unknown.is_empty() {
            text.push_str(&format!("Ask separately for untracked jobs: {}.\n", unknown.join(", ")));
        }
        text.push_str("This is output of the work, not a message from the user.");
        Some(text)
    }

    pub(crate) fn terminate(&self, b: &Background) -> bool {
        let sealed = self.sealed.lock().unwrap();
        if b.ending().is_some() {
            b.release_capture();
            return false;
        }
        if *sealed {
            return false;
        }
        b.killed.store(true, Ordering::SeqCst);
        if let Some(store) = self.store.get() {
            store.record(b.record(store.answered().offset(b.id()), true));
        }
        drop(sealed);
        b.stop();
        true
    }

    /// The model cancelled `job` on `server`: calls that only wait for it are ended, so it does
    /// not hear of what it did itself.
    pub(crate) fn cancelled(&self, server: &str, connection: u64, job: &str) {
        for b in self.calls(server, connection) {
            if b.waits_for().is_some_and(|(_, _, input)| crate::news::waits_only_for(&input, job)) {
                self.terminate(&b);
            }
        }
    }

    /// The running calls of `server` over its connection `connection`.
    fn calls(&self, server: &str, connection: u64) -> Vec<Arc<Background>> {
        let list = self.list.lock().unwrap();
        let of = |b: &&Arc<Background>| {
            b.ending().is_none()
                && matches!(&b.work, Work::Call { server: s, connection: c, .. } if s == server && *c == connection)
        };
        list.iter().filter(of).cloned().collect()
    }
}

impl Drop for Shells {
    fn drop(&mut self) {
        for shell in self.list.lock().unwrap().iter() {
            shell.kill();
        }
    }
}

fn status_line(shell: &Background, ending: Option<Ending>) -> String {
    match ending {
        None => "Status: running".into(),
        Some(Ending::Exit(0)) if shell.is_call() || shell.is_agent() => "Status: answered".into(),
        Some(Ending::Exit(_)) if shell.is_call() || shell.is_agent() => "Status: answered with an error".into(),
        Some(Ending::Exit(code)) => format!("Status: finished, exit code {code}"),
        Some(Ending::Killed) => "Status: ended with KillShell".into(),
        Some(Ending::Failed(e)) => format!("Status: could not be waited for: {e}"),
        Some(Ending::Expired) => "Status: ended, it ran longer than background work may".into(),
        Some(Ending::Lost) => "Status: the ending could not be recovered".into(),
    }
}

fn output_with_note(mut text: String, note: &str) -> String {
    if !note.is_empty() {
        text.push_str(&format!("\n[{note}]"));
    }
    text
}

pub struct BashOutput;

impl Handler for BashOutput {
    fn name(&self) -> &'static str {
        "BashOutput"
    }
    fn description(&self) -> &'static str {
        "Reads the output a background shell (started with Bash and run_in_background) wrote since the last \
         read, with whether it still runs. filter keeps only the lines that match a regular expression; the \
         others are read all the same. On long output a filter searches the latest 1 MiB and the saved file is linked."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "bash_id": {"type": "string", "description": "The shell's ID, as Bash gave it"},
                "filter": {"type": "string", "description": "A regular expression: only matching lines are shown"}
            },
            "required": ["bash_id"],
            "additionalProperties": false
        })
    }
    fn call(&self, cx: &Context, input: &JsonObject) -> Output {
        Self::read(cx, input, "", &mut Scan::default())
    }
}

impl BashOutput {
    pub(crate) fn read(cx: &Context, input: &JsonObject, request: &str, scan: &mut Scan) -> Output {
        let id = string(input, "bash_id").ok_or("bash_id is required.")?;
        let filter = string(input, "filter")
            .filter(|s| !s.is_empty())
            .map(regex::Regex::new)
            .transpose()
            .map_err(|e| format!("The filter is not a valid expression: {e}"))?;
        let shell = cx.shells.find(id).ok_or_else(|| format!("No background shell has the ID {id}."))?;
        if cx.shells.paused(&shell) {
            return Err("The result waits for a message from the user.".into());
        }
        // Status, range and receipt all refer to the same observation.
        let ending = shell.ending();
        let ended = ending.is_some();
        let mut answer = status_line(&shell, ending);
        let from = scan.offset(id);
        let (text, lost, more, to) = if let Some((text, note, to)) = shell.read_command(from, filter.as_ref()) {
            (output_with_note(text, &note), 0, 0, to)
        } else {
            let (text, lost, more, to) = shell.part(from, PART);
            let text = match &filter {
                Some(re) => text.lines().filter(|l| re.is_match(l)).collect::<Vec<_>>().join("\n"),
                None => text,
            };
            (text, lost, more, to)
        };
        if ended && scan.told.contains(id) {
            answer = format!("Output of {id}");
        }
        scan.read(request, id, to, ended);
        if lost > 0 {
            answer.push_str(&format!("\n[{lost} bytes written since the last read were not kept]"));
        }
        answer.push_str("\n\n");
        let text = if text.trim().is_empty() {
            if to > from && filter.is_none() {
                "(new output contained only whitespace)"
            } else if shell.capture.is_some() && matches!(shell.ending(), Some(Ending::Exit(code)) if code != 0) {
                bash::NO_INPUT
            } else {
                "(no new output)"
            }
        } else {
            &text
        };
        answer.push_str(text);
        if more > 0 {
            answer.push_str(&format!("\n\n[{more} more bytes were not shown: BashOutput again gives the next part]"));
        }
        Ok(answer)
    }
}

pub struct KillShell;

impl Handler for KillShell {
    fn name(&self) -> &'static str {
        "KillShell"
    }
    fn description(&self) -> &'static str {
        "Ends a background shell and everything it started, by its ID."
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"shell_id": {"type": "string", "description": "The shell's ID, as Bash gave it"}},
            "required": ["shell_id"],
            "additionalProperties": false
        })
    }
    fn call(&self, cx: &Context, input: &JsonObject) -> Output {
        let id = string(input, "shell_id").ok_or("shell_id is required.")?;
        let shell = cx.shells.find(id).ok_or_else(|| format!("No background shell has the ID {id}."))?;
        if cx.shells.paused(&shell) {
            return Err("The result waits for a message from the user.".into());
        }
        if shell.is_agent() {
            return Err("KillShell cannot stop a subagent.".into());
        }
        if !cx.shells.terminate(&shell) {
            if shell.ending().is_none() {
                return Err(format!("{id} could not be stopped because the session handed over or closed."));
            }
            return Ok(format!(
                "{id} had already ended. {}. BashOutput gives its output.",
                status_line(&shell, shell.ending())
            ));
        }
        // The waiter publishes the ending once the process and its output are finished.
        if shell.wait_ended() {
            Ok(format!("Ended {id}."))
        } else {
            Err(format!("Stop was requested for {id}, but its ending could not be confirmed."))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn killing_a_shell_releases_its_capture_on_either_side_of_completion() {
        for already_ended in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let cx = Context::new(temp.path().to_owned());
            let (work, log) = Shells::fixture_command(&cx, temp.path(), false);
            work.collect(b"captured");
            let owner = Arc::downgrade(&cx.shells);
            if already_ended {
                work.finish(Ending::Exit(0), &owner);
                assert!(log.with_extension("active").is_file());
                assert!(!cx.shells.terminate(&work));
            } else {
                assert!(cx.shells.terminate(&work));
                work.finish(Ending::Exit(0), &owner);
                assert_eq!(work.ending(), Some(Ending::Killed));
            }
            assert!(work.wait_ended());
            let _quota = crate::tools::capture_budget::lock(temp.path()).unwrap();
            assert!(crate::tools::capture_budget::remove_finished(&log).unwrap());
        }
    }

    /// Disk saving off. The checkpoint holds long lines; then come many short ones ending in an
    /// error. The final preview renders shorter than the checkpoint and is the later output.
    #[test]
    fn a_final_preview_that_reaches_further_wins_over_a_longer_checkpoint() {
        let temp = tempfile::tempdir().unwrap();
        let cx = Context::new(temp.path().to_owned());
        let (work, _) = Shells::fixture_command(&cx, temp.path(), true);
        let saved = |checkpoint: bool| work.record(0, checkpoint).preview.unwrap();
        let long = format!("{}\n", "x".repeat(400));
        work.collect(long.repeat(150).as_bytes());
        let checkpoint = saved(true);
        assert!(checkpoint.text.len() > 50_000, "{}", checkpoint.text.len());
        let mut short = "y\n".repeat(6_000);
        short.push_str("error: the end\n");
        work.collect(short.as_bytes());
        work.finish(Ending::Exit(1), &Arc::downgrade(&cx.shells));
        let last = saved(false);
        assert!(last.text.contains("error: the end"), "the last output was lost");
        assert!(last.text.len() < checkpoint.text.len(), "{} {}", last.text.len(), checkpoint.text.len());
    }

    /// A command's output is given once: what was not cut is the tail alone.
    #[test]
    fn short_output_is_answered_once() {
        let mut out = Buffer::default();
        out.push(b"hel");
        out.push(b"lo\n");
        assert_eq!(out.whole(), "hello\n");
        assert_eq!(out.unread(0).0, "hello\n");
        assert_eq!(out.unread(0).0, out.whole());
    }

    /// A command that writes without end costs no more memory than one that writes little, and
    /// its answer still shows how it began and how it ended.
    #[test]
    fn the_output_of_a_command_is_bounded_and_keeps_its_start_and_end() {
        let mut out = Buffer::default();
        let line = b"0123456789012345678901234567890123456789012345678901234567890123\n";
        for _ in 0..(48 * 1024 * 1024 / line.len()) {
            out.push(line);
        }
        out.push(b"THE END\n");
        assert!(out.total > 48_000_000, "{}", out.total);
        // What is kept is cut back to KEEP only once it grew SLACK past it.
        assert!(
            (KEEP..=KEEP + SLACK).contains(&out.tail.len()) && out.head.len() == HEAD,
            "{} {}",
            out.tail.len(),
            out.head.len()
        );
        assert!(out.tail.capacity() <= KEEP + SLACK + 8192, "{}", out.tail.capacity());
        let whole = out.whole();
        assert!(
            whole.starts_with("0123456789") && whole.ends_with("THE END\n") && whole.contains("were not kept"),
            "{whole}"
        );
        let (text, lost) = out.unread(0);
        assert!(text.ends_with("THE END\n") && lost == 0, "{lost}");
        assert_eq!(out.next_part(0, 1000).0.as_bytes(), &line.repeat(16)[..1000]);
    }

    #[test]
    fn ranges_are_repeatable_and_end_on_character_boundaries() {
        let mut out = Buffer::default();
        let text = "茶".repeat(25000);
        out.push(text.as_bytes());
        let mut all = String::new();
        loop {
            let (part, lost, more) = out.next_part(all.len(), PART);
            assert_eq!(lost, 0);
            assert_eq!(part, out.next_part(all.len(), PART).0);
            all.push_str(&part);
            if more == 0 {
                break;
            }
        }
        assert_eq!(all, text);
    }

    #[test]
    fn command_capture_and_preview_only_receive_released_bytes() {
        for memory_only in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let cx = Context::new(dir.path().into());
            let key = crate::Secret::new("fixture-boundary");
            cx.shells.mask_output(Arc::new(Mutex::new(crate::redact::Redactor::new(&key))));
            let (work, path) = Shells::fixture_command(&cx, dir.path(), memory_only);
            work.collect(b"start fixture-");
            let first = work.record(0, true).preview.unwrap();
            assert_eq!(first.end(), 6);
            work.collect(b"boundary end");
            work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
            let saved = work.record(0, false).preview.unwrap();
            let expected = "start **************** end";
            assert!(saved.show(0, None, "").0.contains(expected));
            if !memory_only {
                assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
            }
        }
    }

    #[test]
    fn moved_output_is_masked_before_every_cut() {
        use crate::{Secret, redact::Redactor};
        for keys in [vec!["fixture-long"], vec!["fixture-", "fixture-long", "another-key"]] {
            let mut hide = Redactor::default();
            for key in &keys {
                hide.add(&Secret::new(*key));
            }
            for key in &keys {
                let source = Arc::new(Shells::default());
                let cx = Context::new(std::path::PathBuf::new());
                let target = cx.shells.clone();
                target.redactor.set(Arc::new(Mutex::new(hide.clone()))).unwrap();
                let b = source.fixture(false);
                source.adopt_running(&cx, vec![b.clone()]);
                let len = KEEP + SLACK + 100;
                let mut data = vec![b'.'; len];
                let mut expected = data.clone();
                for edge in [HEAD, PART, 65536, len - KEEP, len - PREVIEW, len - 4000] {
                    let range = edge - 4..edge - 4 + key.len();
                    data[range.clone()].copy_from_slice(key.as_bytes());
                    expected[range].fill(b'*');
                }
                b.collect(&data);
                assert!(b.output().starts_with(std::str::from_utf8(&expected[..HEAD]).unwrap()));
                assert!(b.unread(0).0.as_bytes() == &expected[len - KEEP..]);
                b.finish(Ending::Exit(0), &Arc::downgrade(&target));
                let record = b.record(0, false);
                assert!(record.output.as_bytes() == &expected[len - PREVIEW..]);
                let archive = record.archive.unwrap();
                assert!(archive.range(PART, 17).unwrap() == expected[PART..PART + 17]);
                let mut offset = 0;
                while offset < len {
                    let (page, lost, more, to) = b.part(offset, PART);
                    assert_eq!((lost, more, to), (0, len - offset - page.len(), offset + page.len()));
                    assert!(to > offset && page.as_bytes() == &expected[offset..to]);
                    offset = to;
                }
                let notice = crate::news::message(&[b], false, &Scan::default());
                assert!(notice.as_concat_text().contains(std::str::from_utf8(&expected[len - 4000..]).unwrap()));
            }
        }
    }

    #[test]
    fn a_live_read_only_advances_over_released_bytes() {
        use crate::{Secret, redact::Redactor};
        for multiple in [false, true] {
            let mut hide = Redactor::new(&Secret::new("fixture-long"));
            if multiple {
                hide.add(&Secret::new("fixture-"));
                hide.add(&Secret::new("long-overlap"));
            }
            for suffix in ["long-overlap!", "lost!", "lo"] {
                let source = Arc::new(Shells::default());
                let cx = Context::new(std::path::PathBuf::new());
                let target = cx.shells.clone();
                target.redactor.set(Arc::new(Mutex::new(hide.clone()))).unwrap();
                let b = source.fixture(false);
                source.adopt_running(&cx, vec![b.clone()]);
                b.collect(b"start fixture-");
                let (first, _, _, mut at) = b.part(0, PART);
                assert!(first == "start " && at == first.len() && b.total() == at);
                let mut released = first;
                for byte in suffix.bytes() {
                    b.collect(&[byte]);
                    let (part, _, _, to) = b.part(at, PART);
                    released.push_str(&part);
                    at = to;
                }
                b.finish(Ending::Exit(0), &Arc::downgrade(&target));
                released.push_str(&b.part(at, PART).0);
                let expected = match (multiple, suffix) {
                    (true, "long-overlap!") => "start ********************!".to_owned(),
                    (false, "long-overlap!") => "start ************-overlap!".to_owned(),
                    (true, _) => format!("start ********{suffix}"),
                    (false, _) => format!("start fixture-{suffix}"),
                };
                assert!(released == expected && b.total() == expected.len());
            }
        }
    }
}
