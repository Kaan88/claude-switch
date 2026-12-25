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
use std::ops::Range;
use std::process::Command;
use std::sync::TryLockError;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::news::Scan;
use crate::redact::{OutputMask, Redactor};

use rmcp::model::JsonObject;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::bash::{self, tree};
use super::capture::Unpoisoned as _;
use super::capture::{Capture, CommandPreview, LivePreview, SavedCapture};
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

pub(crate) const OUTPUT: &str = "BashOutput";
/// The longest one `BashOutput` call of a subagent waits.
const LONGEST_WAIT: u64 = 600;
/// Added to Bash's description for a subagent, which is not told of the end of background work.
pub(crate) const CHILD_NOTE: &str = " Start a command that may take longer than 10 minutes with run_in_background, and \
     wait for it with BashOutput and wait_seconds, never by sleeping. You are not told when it ends, so do not end your \
     turn while one whose result you need still runs.";

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// The session's background work, oldest first.
#[derive(Default)]
pub struct Shells {
    store: OnceLock<crate::store::Store>,
    /// The redactor the session's file shares with its session: every key used there.
    redactor: OnceLock<Arc<Mutex<crate::redact::Redactor>>>,
    // Serializes publication with a model change or transfer to a new session.
    pub(crate) sealed: Mutex<bool>,
    /// True once a real close has started; late registrations are refused and ended.
    closing: AtomicBool,
    /// Incremented under `list` on each `pause_running()` snapshot: any work spawned before a
    /// Stop whose `register()` lands after `pause_running()` inherits the pause watermark, while
    /// new work started by a later automatic round (e.g. a resumed goal) does not.
    stop_epoch: AtomicU64,
    /// Launch identities whose prompts were staged-undone; late child registrations for them are
    /// refused and ended immediately.
    undone_launches: Mutex<std::collections::HashSet<String>>,
    /// The prompts whose turns were staged-undone: what a subagent that ran in one of them starts
    /// late is refused and ended too ([`Background::turn`]).
    undone_turns: Mutex<std::collections::HashSet<String>>,
    list: Mutex<Vec<Arc<Background>>>,
    next: AtomicU64,
    /// A move request applies to the live wait and sibling Tasks in the same step.
    foreground: Mutex<ForegroundStep>,
    /// Told when something starts or ends.
    notify: Mutex<Option<Notify>>,
    /// Tests: how late a new command's output collector starts to read.
    #[cfg(test)]
    reader_delay: Mutex<Duration>,
    /// Tests: a new command's leftover processes outlive the drain.
    #[cfg(test)]
    outlived: Mutex<bool>,
    /// Tests: runs for each command while a Stop marks it.
    #[cfg(test)]
    pub(crate) pausing: Mutex<Option<Pausing>>,
}

#[cfg(test)]
type Pausing = Box<dyn Fn(&Arc<Background>) + Send>;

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

/// Sandboxed execution metadata carried by a [`Background`] command across foreground,
/// explicit background, and timeout hand-over so every completion mode produces the exact
/// same structured refusal or careful diagnostic hint.
pub(crate) struct SandboxRun {
    pub platform: crate::sandbox::SandboxPlatform,
    pub network: bool,
    pub launcher_status: Option<std::path::PathBuf>,
    pub container_record: Option<std::path::PathBuf>,
    pub unattended: bool,
    pub cwd: std::path::PathBuf,
    pub command: String,
    pub budget_lease: Option<super::sandbox_budget::BudgetLease>,
    /// Ends with the command: this is what holds it.
    pub proxy: Option<crate::sandbox::proxy::SiteProxy>,
}

impl SandboxRun {
    fn take_launcher_error(&mut self) -> Option<String> {
        let path = self.launcher_status.take()?;
        let text = std::fs::read_to_string(&path).ok();
        let _ = std::fs::remove_file(&path);
        text.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }
}

impl Drop for SandboxRun {
    fn drop(&mut self) {
        if let Some(path) = self.launcher_status.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(crate) struct Background {
    /// Given when it is listed; a command that still runs in the foreground has none.
    id: OnceLock<String>,
    title: Mutex<String>,
    /// The tool call that started it.
    call: String,
    /// Stable session id of the session (parent or subagent) that started this entry.
    owner: String,
    launch: OnceLock<String>,
    destination: Mutex<Option<Weak<Shells>>>,
    /// True only when handed over into another conversation (`handover_to`), not a same-file replacement.
    imported: AtomicBool,
    /// True when started by a subagent on its parent's ledger; undo of the launching prompt ends it.
    from_child: AtomicBool,
    /// For such work, the parent's prompt in whose turn the subagent ran when it started this.
    /// Undo of that turn ends it. A workflow's agent that ran in a turn its run went on in is
    /// found by nothing else: its launch is the run's call, of an earlier turn that stands. It
    /// stays with the work, so that it is found after a model change, which keeps no child.
    turn: OnceLock<String>,
    transferred_read: AtomicUsize,
    /// Number of saved user submissions required to lift Stop for this run.
    resume_at: AtomicU64,
    /// `Shells::stop_epoch` when this work was spawned, to detect a Stop racing with `register()`.
    spawn_epoch: u64,
    started_ms: i64,
    work: Work,
    /// What a call waits for, once that is known: the tool and its input. A bridge `run` that
    /// took long becomes the wait for the job it started.
    waiting: Mutex<Option<(String, Value)>>,
    out: Mutex<Buffer>,
    capture: Option<Mutex<Capture>>,
    live_preview: Option<Mutex<LivePreview>>,
    saved_capture: Mutex<Option<SavedCapture>>,
    saved_preview: Mutex<Option<CommandPreview>>,
    restored_log: Option<SavedCapture>,
    /// Bound before the first write, including for foreground commands.
    hide: Mutex<Option<Arc<Mutex<crate::redact::Redactor>>>>,
    sandbox_run: Mutex<Option<SandboxRun>>,
    sandbox_refusal: Mutex<Option<(crate::sandbox::SandboxRefusal, String)>>,
    killed: AtomicBool,
    interrupted: AtomicBool,
    expired: AtomicBool,
    finishing: AtomicBool,
    /// It ended, and processes it had started outlived the wait for them to end.
    left_running: AtomicBool,
    /// Its end is published with output still unread.
    cut: AtomicBool,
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
    fn whole(&self, keys: &Redactor, eof: bool) -> (String, Option<Range<usize>>) {
        let (range, tail) = self.suffix(0, self.tail.len(), keys, eof);
        if self.at == 0 {
            // Nothing was cut: the tail is all of it (the head is a copy of its start).
            return (String::from_utf8_lossy(&tail).into_owned(), Some(range));
        }
        let (base, bytes) = self.window(0, self.head.len(), keys);
        let head = if base == 0 { &bytes } else { &self.head };
        let masked = OutputMask::default().release(keys, head, true);
        let head = &masked[..self.head.len().min(masked.len())];
        let gap = self.at.saturating_sub(head.len());
        let text = format!(
            "{}\n\n[... {gap} bytes written in the middle were not kept ...]\n\n{}",
            String::from_utf8_lossy(head),
            String::from_utf8_lossy(&tail)
        );
        (text, None)
    }

    /// Read just the requested interval and its key overlap. The archive
    /// normally overlaps the tail. Prefer its original bytes at the join
    /// since a restored preview may already have been masked.
    fn window(&self, from: usize, end: usize, keys: &Redactor) -> (usize, Vec<u8>) {
        let pad = keys.overlap().max(1);
        let start = from.saturating_sub(pad);
        let stop = end.saturating_add(pad).min(self.total);
        if start < self.at
            && let Some(file) = &self.archive
            && let Ok(mut bytes) = file.range(start, stop - start)
            && start + bytes.len() > from
        {
            let next = start + bytes.len();
            if next < stop && next >= self.at {
                bytes.extend_from_slice(&self.tail[next - self.at..stop - self.at]);
            }
            return (start, bytes);
        }
        let start = start.max(self.at);
        (start, self.tail[start - self.at..stop.max(start) - self.at].to_vec())
    }

    /// A suffix for a notice or a saved preview. Include a whole key
    /// across the planned start, without going back over a read receipt.
    fn suffix(&self, read: usize, max: usize, keys: &Redactor, eof: bool) -> (Range<usize>, Vec<u8>) {
        let floor = read.max(self.at).min(self.total);
        let from = floor.max(self.total.saturating_sub(max));
        let (base, bytes) = self.window(from, self.total, keys);
        let mut start = (base + keys.cut(&bytes, from - base, None)).max(floor);
        while start > floor.max(base) && start < self.total && (bytes[start - base] & 0xc0) == 0x80 {
            start -= 1;
        }
        let masked = OutputMask::default().release(keys, &bytes, eof);
        // Count stored bytes before lossy UTF-8 conversion or display trimming.
        let bytes = &masked[(start - base).min(masked.len())..];
        (start..start + bytes.len(), bytes.to_vec())
    }

    /// The next page and its receipt, measured in stored bytes.
    fn page(&self, read: usize, max: usize, keys: &Redactor, eof: bool) -> (String, usize, usize, usize) {
        let read_at = read.min(self.total);
        let (base, mut bytes) = self.window(read_at, read_at.saturating_add(max), keys);
        let from = read_at.max(base);
        if base > read_at {
            bytes = self.tail[..self.tail.len().min(max.saturating_add(keys.overlap().max(1)))].to_vec();
        }
        let start = from - base;
        let mut end = (start + max).min(bytes.len());
        while end > start && end < bytes.len() && (bytes[end] & 0xc0) == 0x80 {
            end -= 1;
        }
        if end == start {
            end = (start + max).min(bytes.len());
        }
        end = keys.cut(&bytes, end, Some(start));
        let masked = OutputMask::default().release(keys, &bytes, eof || base + bytes.len() < self.total);
        let end = end.min(masked.len());
        let text = String::from_utf8_lossy(&masked[start.min(end)..end]).into_owned();
        let to = end.max(start);
        let held = bytes.len() - masked.len();
        (text, from - read_at, (self.total - base - to).saturating_sub(held), read.max(base + to))
    }
}

/// The latest record for an ID wins. A start without an end belongs to a
/// previous process on reopen. Conversation replacement leaves the output intact.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Record {
    pub id: String,
    pub call: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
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
    /// How the work ended was saved and could not be read ([`Ending::Unread`]). Versions that do
    /// not know this read [`Ending::Lost`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

impl Record {
    /// What can still be told of a saved record that is damaged or from a later version.
    pub fn unreadable(item: &Value) -> Self {
        let text = |key: &str| item[key].as_str().map(str::to_owned);
        Self {
            id: text("id").unwrap_or_default(),
            call: text("call").unwrap_or_default(),
            owner: text("owner"),
            launch: text("launch"),
            title: text("title").unwrap_or_default(),
            start: item["start"].as_i64().unwrap_or_default(),
            unread: true,
            ..Default::default()
        }
    }

    /// The same for a line of which only the start was written, when it is such a record.
    pub fn torn(line: &[u8]) -> Option<Self> {
        let line = String::from_utf8_lossy(&line[..line.len().min(1024)]);
        line.contains("\"op\":\"work\"").then(|| {
            let id =
                line.split_once("\"item\":{\"id\":\"").and_then(|(_, rest)| Some(rest.split_once('"')?.0.to_owned()));
            Self { id: id.unwrap_or_default(), unread: true, ..Default::default() }
        })
    }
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
    /// How it ended was saved, and the record cannot be read. Never saved itself ([`Record::unread`]).
    #[serde(skip)]
    Unread,
}

/// One piece of background work as the Shells panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInfo {
    /// Tool call that launched this entry.
    pub call: String,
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
    fn new(title: String, call: &str, owner: String, work: Work, capture: Option<Capture>) -> Background {
        Background {
            id: OnceLock::new(),
            title: Mutex::new(title),
            call: call.to_owned(),
            owner,
            launch: OnceLock::new(),
            destination: Mutex::default(),
            imported: AtomicBool::new(false),
            from_child: AtomicBool::new(false),
            turn: OnceLock::new(),
            transferred_read: AtomicUsize::new(0),
            resume_at: AtomicU64::new(0),
            spawn_epoch: 0,
            started_ms: now_ms(),
            work,
            waiting: Mutex::new(None),
            out: Mutex::default(),
            saved_capture: Mutex::new(capture.as_ref().and_then(Capture::saved)),
            live_preview: capture.as_ref().map(|c| Mutex::new(c.live_preview())),
            capture: capture.map(Mutex::new),
            saved_preview: Mutex::default(),
            restored_log: None,
            hide: Mutex::new(None),
            sandbox_run: Mutex::default(),
            sandbox_refusal: Mutex::default(),
            killed: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            finishing: AtomicBool::new(false),
            cut: AtomicBool::new(false),
            left_running: AtomicBool::new(false),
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

    /// Whether this entry is visible to `owner`: `None` (parent / user panel) sees all entries;
    /// `Some(session_id)` (a subagent) sees only entries it started itself.
    pub(crate) fn visible_to(&self, owner: Option<&str>) -> bool {
        match owner {
            None => true,
            Some(session) => !session.is_empty() && self.owner == session,
        }
    }

    pub(crate) fn title(&self) -> String {
        self.title.held().clone()
    }

    // The same IDs survive restoration, when there is no live child or tree.
    pub(crate) fn is_agent(&self) -> bool {
        self.id().starts_with("agent_") || self.is_flow()
    }

    /// A workflow's run ([`Shells::flow`]): answered like a subagent's, and told of as a workflow.
    pub(crate) fn is_flow(&self) -> bool {
        self.id().starts_with("flow_")
    }

    pub(crate) fn is_call(&self) -> bool {
        matches!(self.work, Work::Call { .. } | Work::Gone { call: true, .. })
    }

    pub(crate) fn ending(&self) -> Option<Ending> {
        self.end.held().as_ref().map(|(e, _)| e.clone())
    }

    pub(crate) fn sandbox_refusal_note(&self) -> Option<String> {
        self.sandbox_refusal.held().as_ref().map(|(_, note)| note.clone())
    }

    fn record_sandbox_outcome(&self, code: i32, approvals: Option<&Weak<Mutex<crate::bash_approval::Approvals>>>) {
        use crate::sandbox::{SandboxHint, SandboxRefusal};

        let mut run = self.sandbox_run.held();
        let Some(run) = run.as_mut() else { return };
        let launcher_err = run.take_launcher_error();
        if code == 0 {
            return;
        }
        let text = self.output();
        let mut refusal = bash::classify_sandbox_exit(run.platform, run.network, code, &text, launcher_err);
        // What the proxy knows for certain comes before a guess about the network.
        if let None | Some(SandboxRefusal::PossibleHint { category: SandboxHint::NetworkOff }) = refusal
            && let Some(hosts) = run.proxy.as_ref().map(|p| p.blocked()).filter(|hosts| !hosts.is_empty())
        {
            refusal = Some(SandboxRefusal::SitesBlocked { hosts });
        }
        if let Some(refusal) = refusal {
            let repeated =
                approvals.and_then(Weak::upgrade).is_some_and(|a| a.held().record_refusal(&run.cwd, &run.command));
            if let SandboxRefusal::PossibleHint { category: SandboxHint::FilesystemAccess { folder: Some(folder) } } =
                &refusal
                && let Some(approvals) = approvals.and_then(Weak::upgrade)
            {
                approvals.held().note_refused_folder(&run.cwd, &run.command, folder);
            }
            let rendered = refusal.render(run.platform, run.network, run.unattended, repeated);
            *self.sandbox_refusal.held() = Some((refusal, rendered));
        }
    }

    /// How long it ran; `None` while it runs.
    pub(crate) fn lasted(&self) -> Option<Duration> {
        let (_, at) = self.end.held().clone()?;
        Some(Duration::from_millis(u64::try_from(at - self.started_ms).unwrap_or(0)))
    }

    /// A call's server, tool and input: what it waits for, which another call may wait for too.
    pub(crate) fn waits_for(&self) -> Option<(String, String, Value)> {
        if let Work::Gone { wait, .. } = &self.work {
            return wait.clone();
        }
        let Work::Call { server, tool, input, .. } = &self.work else { return None };
        let (tool, input) = self.waiting.held().clone().unwrap_or_else(|| (tool.clone(), input.clone()));
        Some((server.clone(), tool, input))
    }

    /// Names what a call waits for, once that is known, and names the work by it.
    pub(crate) fn set_waiting(&self, shells: &Weak<Shells>, tool: &str, input: Value) {
        let Work::Call { server, .. } = &self.work else { return };
        let previous = shells.upgrade();
        let gate = previous.as_ref().map(|s| s.sealed.held());
        let next = self.destination.held().clone();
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
        *self.title.held() = crate::news::call_title(server, tool, &input);
        *self.waiting.held() = Some((tool.to_owned(), input));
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

    pub(crate) fn is_command(&self) -> bool {
        matches!(self.work, Work::Command(_))
    }

    pub(crate) fn mark_interrupted(&self) {
        self.interrupted.store(true, Ordering::SeqCst);
    }

    /// Ends it because its owning session closed: records Ending::Lost (preserving capture/preview).
    pub(crate) fn interrupt(&self) {
        self.mark_interrupted();
        self.stop();
    }

    fn stop(&self) {
        match &self.work {
            Work::Command(tree) => {
                let _ = tree.request_end();
            }
            Work::Call { cancel, .. } => cancel.cancel(),
            Work::Agent | Work::Gone { .. } => {}
        }
    }

    /// The capture, if it can be had within [`CAPTURE_WAIT`]: its collector can hold it while it
    /// waits for the shared cache, and no call's end waits on that.
    fn capture_within(&self) -> Option<MutexGuard<'_, Capture>> {
        let capture = self.capture.as_ref()?;
        let deadline = Instant::now() + CAPTURE_WAIT;
        loop {
            let held = try_held(capture);
            if held.is_some() || Instant::now() >= deadline {
                return held;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The preview kept in memory, when the capture cannot be had.
    fn keep_live_preview(&self, from: usize, running: bool) {
        if let Some(live) = &self.live_preview {
            let preview = live.held().preview(from, &self.keys(), running);
            let mut saved = self.saved_preview.held();
            *saved = Some(CommandPreview::retain(preview, saved.as_ref()));
        }
    }

    pub(crate) fn collect(&self, bytes: &[u8]) {
        self.release(bytes, false);
    }

    fn release(&self, bytes: &[u8], eof: bool) {
        let hide = self.hide.held().clone();
        if let Some(capture) = &self.capture {
            // Compute masked output under `out`, then drop `out` before acquiring `capture`
            // (which may touch disk and the shared capture quota lock).
            let ready = {
                let mut out = self.out.held();
                if let Some(hide) = hide { out.mask.release(&hide.held(), bytes, eof) } else { bytes.to_vec() }
            };
            if let Some(live) = &self.live_preview {
                live.held().push(&ready, eof);
            }
            // At the end the caller is publishing the result, and does not wait without limit.
            let held = if eof { self.capture_within() } else { Some(capture.held()) };
            if let Some(mut capture) = held {
                capture.push(&ready);
                *self.saved_capture.held() = capture.saved();
            }
            return;
        }
        let mut out = self.out.held();
        let ready;
        let bytes = if let Some(hide) = hide {
            ready = out.mask.release(&hide.held(), bytes, eof);
            ready.as_slice()
        } else {
            bytes
        };
        out.push(bytes);
    }

    /// Archives output too large for the ledger's record, if it is not yet: whether it was now.
    /// A busy cache leaves it for the next try.
    fn keep_archive(&self) -> bool {
        if self.capture.is_some() {
            return false;
        }
        let tail = {
            let out = self.out.held();
            (out.total > PREVIEW && out.at == 0 && out.archive.is_none()).then(|| out.tail.clone())
        };
        let Some(Ok(archive)) = tail.map(|tail| Archive::new(&tail)) else { return false };
        let mut out = self.out.held();
        let none = out.at == 0 && out.archive.is_none();
        if none {
            out.archive = Some(archive);
        }
        none
    }

    fn record(&self, from: usize, checkpoint: bool) -> Record {
        let from = from.max(self.transferred_read.load(Ordering::Acquire));
        let end = self.end.held().clone();
        let capture = self
            .capture
            .as_ref()
            .and_then(|capture| {
                // Never block a checkpoint (Stop/close) on a capture mutex currently doing disk
                // or quota-lock work; fall back to the already-known saved capture + preview.
                if let Some(mut capture) = try_held(capture) {
                    if end.is_none() && checkpoint {
                        self.update_preview(&mut capture, from, true);
                    }
                    let saved = capture.saved();
                    *self.saved_capture.held() = saved.clone();
                    (end.is_some() || checkpoint).then_some(saved).flatten()
                } else {
                    if (end.is_some() || checkpoint)
                        && let Some(live) = &self.live_preview
                    {
                        let preview = live.held().preview(from, &self.keys(), end.is_none());
                        let mut saved = self.saved_preview.held();
                        *saved = Some(CommandPreview::retain(preview, saved.as_ref()));
                    }
                    (end.is_some() || checkpoint).then(|| self.saved_capture.held().clone()).flatten()
                }
            })
            .or_else(|| self.restored_log.clone());
        let mut command_preview = self.saved_preview.held().clone();
        if let Some(preview) = &mut command_preview {
            self.keys().output(&mut preview.text);
        }
        let mut out = self.out.held();
        // Small answers fit in the end record. Larger ones leave a preview
        // and a reference to the full byte stream.
        // Others may wait on this record (Stop, close), so the cache is not waited for here.
        if end.is_some() && out.total > PREVIEW && out.at == 0 && out.archive.is_none() {
            out.archive = super::capture_budget::hurried(|| Archive::new(&out.tail)).ok();
        }
        let mut output = String::new();
        let mut at = out.at;
        if end.is_some() {
            let (range, bytes) = out.suffix(0, PREVIEW, &self.keys(), true);
            output = preview(&bytes);
            at = range.start;
            // Without an archive the text stays whole here, and a later save keeps all of it.
            if out.archive.is_some() {
                let skip = at - out.at;
                out.tail.drain(..skip);
                out.at = at;
            }
        }
        Record {
            id: self.id().into(),
            call: self.call.clone(),
            owner: (!self.owner.is_empty()).then(|| self.owner.clone()),
            launch: self.launch.get().cloned(),
            resume_at: self.resume_at.load(Ordering::Acquire),
            title: self.title(),
            start: self.started_ms,
            wait: self.waits_for().filter(|(_, tool, _)| tool == "result"),
            at,
            capture,
            preview: command_preview,
            file: out.archive.as_ref().filter(|_| end.is_some()).map(|_| uuid::Uuid::new_v4().to_string()),
            archive: out.archive.clone(),
            unread: matches!(end, Some((Ending::Unread, _))),
            output,
            end: end.map(|(end, at)| (if end == Ending::Unread { Ending::Lost } else { end }, at)),
            killed: self.killed.load(Ordering::Acquire),
        }
    }

    pub(crate) fn finish(&self, ending: Ending, shells: &Weak<Shells>) {
        self.finish_inner(ending, false, shells);
    }

    pub(crate) fn finish_failed(&self, error: String, shells: &Weak<Shells>) {
        self.finish_inner(Ending::Failed(error), true, shells);
    }

    fn finish_inner(&self, ending: Ending, preserve_failure: bool, shells: &Weak<Shells>) {
        if self.end.held().is_some() || self.finishing.swap(true, Ordering::AcqRel) {
            return;
        }
        // Step 1: perform all capture/disk/archive work OUTSIDE `Shells::sealed` so blocked file
        // work (such as the capture quota lock) never stalls starts, Stop, or close.
        let mut target = shells.clone();
        loop {
            let next = self.destination.held().clone();
            if let Some(next) = next
                && !next.ptr_eq(&target)
            {
                target = next;
                continue;
            }
            break;
        }
        let pre_owner = target.upgrade();
        // Output still being read is not flushed: a key may be cut where it stands.
        let cut = self.cut.load(Ordering::Acquire);
        if !cut {
            self.release(&[], true);
        }
        if self.capture.is_some() {
            let from = pre_owner
                .as_ref()
                .and_then(|s| s.store.get())
                .map_or(0, |store| store.answered().offset(self.id()))
                .max(self.transferred_read.load(Ordering::Acquire));
            if let Some(mut capture) = self.capture_within() {
                if cut {
                    capture.mark_incomplete();
                }
                self.update_preview(&mut capture, from, false);
                capture.finish();
                *self.saved_capture.held() = capture.saved();
            } else {
                self.keep_live_preview(from, false);
            }
        } else {
            self.keep_archive();
        }
        drop(pre_owner);

        // Step 2: under `Shells::sealed`, decide and publish state only (one end, saved before it
        // is shown, nothing written after close), with zero capture/quota file locks.
        let (owner, listed, killed) = loop {
            let owner = target.upgrade();
            let gate = owner.as_ref().map(|s| s.sealed.held());
            let next = self.destination.held().clone();
            if let Some(next) = next
                && !next.ptr_eq(&target)
            {
                drop(gate);
                target = next;
                continue;
            }
            let final_ending = match ending {
                Ending::Failed(e) if preserve_failure => Ending::Failed(e),
                _ if self.killed.load(Ordering::SeqCst) => Ending::Killed,
                _ if self.expired.load(Ordering::SeqCst) => Ending::Expired,
                _ if self.interrupted.load(Ordering::SeqCst) => Ending::Lost,
                e => e,
            };
            let killed = final_ending == Ending::Killed;
            *self.end.held() = Some((final_ending, now_ms()));
            let listed = self.id.get().is_some() && gate.as_deref() == Some(&false);
            // Stop and close wait on `sealed`: a busy output cache leaves the save queued.
            if listed && let Some(s) = &owner {
                super::capture_budget::hurried(|| s.save(self));
            }
            *self.published_end.held() = true;
            drop(gate);
            break (owner, listed, killed);
        };

        // Step 3: release sandbox budget lease and killed capture lease, then wake waiters/UI
        // outside `Shells::sealed`.
        if let Some(run) = self.sandbox_run.held().as_mut() {
            run.budget_lease = None;
            run.proxy = None;
        }
        if killed {
            self.release_capture();
        }
        self.ended.notify_waiters();
        self.published.notify_all();
        if listed && let Some(s) = owner {
            s.notify();
        }
    }

    /// Runs `publish`, which publishes this work's end. When it panics a failed end is published in its
    /// place: whoever waits for the work, the model or a turn, hears of it.
    fn publishing(&self, shells: &Weak<Shells>, publish: impl FnOnce()) {
        if crate::panics::caught_now(publish).is_ok() {
            return;
        }
        if let Work::Command(tree) = &self.work {
            let _ = tree.request_end();
        }
        let shells = self.destination.held().clone().unwrap_or_else(|| shells.clone()).upgrade();
        {
            let gate = shells.as_ref().map(|s| s.sealed.held());
            let mut end = self.end.held();
            let first = end.is_none();
            if first {
                *end = Some((Ending::Failed("an internal fault in Switch".into()), now_ms()));
            }
            drop(end);
            if first
                && self.id.get().is_some()
                && gate.as_deref() == Some(&false)
                && let Some(s) = &shells
            {
                // Stop and close wait on `sealed`, as at the end of `finish_inner`.
                let _ = crate::panics::caught_now(|| super::capture_budget::hurried(|| s.save(self)));
            }
            *self.published_end.held() = true;
        }
        if let Some(run) = self.sandbox_run.held().as_mut() {
            run.budget_lease = None;
            run.proxy = None;
        }
        self.ended.notify_waiters();
        self.published.notify_all();
        if let Some(s) = shells {
            let _ = crate::panics::caught_now(|| s.notify());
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
        let end = self.published_end.held();
        let (end, _) = self.published.wait_timeout_while(end, limit, |end| !*end).unwrap_or_else(|e| e.into_inner());
        *end
    }

    /// Its process ended but its end is not published yet: its output may still be draining.
    pub(crate) fn draining(&self) -> bool {
        matches!(&self.work, Work::Command(tree) if tree.has_exited()) && self.end.held().is_none()
    }

    fn release_capture(&self) {
        // Busy: dropping the work releases it.
        if let Some(mut capture) = self.capture_within() {
            capture.released_summary();
        }
    }

    /// Waits for its end.
    pub(crate) async fn wait(&self) {
        loop {
            let ended = self.ended.notified();
            if self.end.held().is_some() {
                return;
            }
            ended.await;
        }
    }

    fn keys(&self) -> Redactor {
        self.hide.held().as_ref().map(|h| h.held().clone()).unwrap_or_default()
    }

    pub(crate) fn notice(&self, read: usize, max: usize) -> (String, usize, Range<usize>) {
        let eof = self.ending().is_some();
        let out = self.out.held();
        let kept = out.archive.as_ref().map_or(0, Archive::kept);
        let lost = out.at.saturating_sub(read.max(kept));
        let (range, bytes) = out.suffix(read, max, &self.keys(), eof);
        (String::from_utf8_lossy(&bytes).into_owned(), lost, range)
    }

    fn part(&self, read: usize, max: usize) -> (String, usize, usize, usize) {
        let eof = self.ending().is_some();
        self.out.held().page(read, max, &self.keys(), eof)
    }

    pub(crate) fn command_preview(&self, read: usize) -> Option<(String, String, usize)> {
        self.read_command(read, None)
    }

    fn update_preview(&self, capture: &mut Capture, from: usize, running: bool) {
        let pending = capture.pending(&self.keys(), running);
        let mut saved = self.saved_preview.held();
        *saved = Some(CommandPreview::retain(capture.ledger_preview(from, pending), saved.as_ref()));
    }

    fn read_command(&self, read: usize, filter: Option<&regex::Regex>) -> Option<(String, String, usize)> {
        let (mut text, mut note, to) = self.command_parts(read, filter)?;
        self.keys().output(&mut text);
        if self.left_running.load(Ordering::Acquire) {
            if !note.is_empty() {
                note.push(' ');
            }
            note.push_str(LEFT_RUNNING);
        }
        Some((text, note, to))
    }
    fn command_parts(&self, read: usize, filter: Option<&regex::Regex>) -> Option<(String, String, usize)> {
        let read = read.max(self.transferred_read.load(Ordering::Acquire));
        let running = self.ending().is_none();
        const NOTE: &str =
            "The full command log is unavailable here or its redaction keys are unknown. Showing the retained preview.";
        let mut saved = self.saved_preview.held().clone();
        let keys = self.keys();
        if let Some(preview) = &mut saved {
            keys.output(&mut preview.text);
        }
        if self.capture.is_some() {
            let Some(mut capture) = self.capture_within() else {
                if saved.is_none() {
                    self.keep_live_preview(read, running);
                    saved = self.saved_preview.held().clone();
                }
                return saved.map(|preview| preview.parts(read, filter, NOTE));
            };
            let pending = capture.pending(&keys, running);
            let complete_log = saved.as_ref().is_none_or(|p| p.end() <= capture.total());
            let here = !self.imported.load(Ordering::Acquire);
            if complete_log
                && here
                && let Some((text, to)) = capture.try_preview_at(read, filter, pending)
            {
                capture.released_summary();
                return Some((text, String::new(), to));
            }
            let preview = if running {
                CommandPreview::retain(capture.ledger_preview(read, pending), saved.as_ref())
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
        if let Some((text, note, _)) = self.command_preview(0) {
            return output_with_note(text, &note);
        }
        let eof = self.ending().is_some();
        self.out.held().whole(&self.keys(), eof).0
    }

    #[cfg(test)]
    pub(crate) fn total(&self) -> usize {
        self.out.held().total
    }

    /// For tests: work that ended as `ending` says, listed as `id`.
    #[cfg(test)]
    pub(crate) fn test_ended(id: &str, title: &str, is_call: bool, ending: Ending) -> Arc<Background> {
        let b = Arc::new(Background::new(
            title.to_owned(),
            "test",
            String::new(),
            Work::Gone { call: is_call, wait: None },
            None,
        ));
        let _ = b.id.set(id.to_owned());
        *b.end.held() = Some((ending, b.started_ms));
        b
    }
}

/// Maximum time the waiter thread waits for a terminated process tree to drain.
const END_DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// After the tree drain, how long the output pipe may stay open with nothing arriving from it, and
/// how long in all while output still does. A loaded computer can be slow to run the collector.
const PIPE_IDLE_LIMIT: Duration = Duration::from_secs(5);
const PIPE_DRAIN_LIMIT: Duration = Duration::from_secs(20);
/// How long a call's end waits for the capture before it shows what is kept in memory.
const LEFT_RUNNING: &str = "Processes it left running had not ended when its result was taken.";
const CAPTURE_WAIT: Duration = Duration::from_secs(2);
/// Chunks read and not yet saved, before the pipe is left to fill.
const UNSAVED_CHUNKS: usize = 256;

/// Runs `work`, which may wait for a file lock, without holding up the runtime's other tasks.
pub(crate) fn off_runtime<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}

/// The lock if it is free, poisoned or not.
fn try_held<T>(lock: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match lock.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Waits for the collector to save the output to the end of the pipe (`done`). Chunks still `arrived` give it
/// another `idle`, up to `most` in all, so a process left holding the pipe never holds up the call.
fn pipe_drained(done: &std::sync::mpsc::Receiver<()>, arrived: &AtomicU64, idle: Duration, most: Duration) -> bool {
    use std::sync::mpsc::RecvTimeoutError;
    let start = Instant::now();
    let (mut seen, mut last) = (arrived.load(Ordering::Acquire), start);
    loop {
        let until = (last + idle).min(start + most);
        match done.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(()) => return true,
            Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = arrived.load(Ordering::Acquire);
        if now == seen || start.elapsed() >= most {
            return false;
        }
        (seen, last) = (now, Instant::now());
    }
}

/// Unified pre-launch gate, checked before a process is made and again before it runs: enforces session close/seal, Stop cancellation and stop-epoch changes,
/// staged-undone child launches, and B6 effective-policy revalidation in one place.
pub(crate) struct LaunchGate<'a> {
    cx: &'a Context,
    spawn_epoch: u64,
    cancel: Option<&'a CancellationToken>,
    grant: Option<(&'a super::BashExecutionGrant, &'a JsonObject)>,
    undone_launch: Option<&'a str>,
    /// When the command's own time is over, its start included.
    until: Option<Instant>,
}

impl<'a> LaunchGate<'a> {
    pub(crate) fn new(
        cx: &'a Context,
        spawn_epoch: u64,
        cancel: Option<&'a CancellationToken>,
        grant: Option<(&'a super::BashExecutionGrant, &'a JsonObject)>,
        undone_launch: Option<&'a str>,
    ) -> Self {
        Self { cx, spawn_epoch, cancel, grant, undone_launch, until: None }
    }

    pub(crate) fn until(self, until: Instant) -> Self {
        Self { until: Some(until), ..self }
    }

    fn with_undone_launch<'b>(&'b self, undone_launch: Option<&'b str>) -> LaunchGate<'b> {
        LaunchGate {
            cx: self.cx,
            spawn_epoch: self.spawn_epoch,
            cancel: self.cancel,
            grant: self.grant,
            undone_launch,
            until: self.until,
        }
    }

    fn check_lifecycle(&self) -> Result<(), String> {
        if self.cx.shells.is_closing() || *self.cx.shells.sealed.held() {
            return Err("The session is closed.".into());
        }
        if self.cancel.is_some_and(CancellationToken::is_cancelled)
            || self.cx.shells.stop_epoch.load(Ordering::Acquire) != self.spawn_epoch
        {
            return Err("The command was stopped.".into());
        }
        if let Some(launch) = self.undone_launch
            && self.cx.shells.undone_launches.held().contains(launch)
        {
            return Err("The command was stopped.".into());
        }
        Ok(())
    }

    // Only at the last gate. A repository scan can take seconds, so check Stop and policy
    // again afterwards before letting the process run.
    fn check_before_run(&self) -> Result<(), String> {
        if let Some((grant, input)) = self.grant {
            self.cx.recheck_git(grant, input)?;
        }
        self.check()?;
        if self.until.is_some_and(|until| Instant::now() >= until) {
            return Err("The command reached its time limit before launch.".into());
        }
        Ok(())
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        self.check_lifecycle()?;
        if let Some((grant, input)) = self.grant {
            self.cx.recheck_bash_execution(grant, input)?;
            // Re-check pure-memory lifecycle state after policy validation, which may take a while.
            self.check_lifecycle()?;
        }
        Ok(())
    }
}

/// How often a command that is being started looks whether it was stopped.
const START_LOOK: Duration = Duration::from_millis(10);

/// Makes the process apart from this thread, checks the gate again and lets it run. Stop, a close
/// and the command's time limit are heard while the system still makes it: it is ended then, once
/// it is there, without having run.
fn started(cmd: Command, sandboxed: bool, gate: &LaunchGate<'_>) -> Result<tree::Tree, String> {
    use std::sync::mpsc::RecvTimeoutError;
    let failed = |e: std::io::Error| format!("Cannot start the shell: {e}");
    let (made, arrives) = std::sync::mpsc::channel();
    // Unix starts immediately. Windows creates a suspended process.
    #[cfg(unix)]
    gate.check_before_run()?;
    bash::create_apart(cmd, sandboxed, move |created| {
        let _ = made.send(created);
    })
    .map_err(failed)?;
    let created = loop {
        match arrives.recv_timeout(START_LOOK) {
            Ok(created) => break created.map_err(failed)?,
            Err(RecvTimeoutError::Disconnected) => return Err("Cannot start the shell: its start failed.".into()),
            Err(RecvTimeoutError::Timeout) => {
                gate.check_lifecycle()?;
                if gate.until.is_some_and(|until| Instant::now() >= until) {
                    return Err("The system did not start the command within its time limit; it did not run.".into());
                }
            }
        }
    };
    #[cfg(windows)]
    gate.check_before_run()?;
    #[cfg(unix)]
    gate.check()?;
    created.resume().map(|(tree, _)| tree).map_err(failed)
}

/// Starts `command`, not listed yet. `call` is the tool call's id.
pub(crate) fn spawn(
    cx: &Context,
    call: &str,
    command: &str,
    description: Option<&str>,
    mut cmd: Command,
    sandbox_run: Option<SandboxRun>,
    gate: &LaunchGate<'_>,
) -> Result<Arc<Background>, String> {
    let sandboxed = sandbox_run.is_some();
    gate.check()?;
    let capture = off_runtime(|| Capture::new(cx));
    let (mut reader, writer) = match std::io::pipe() {
        Ok(pipe) => pipe,
        Err(e) => {
            capture.discard();
            return Err(format!("Cannot start the shell: {e}"));
        }
    };
    let writer2 = match writer.try_clone() {
        Ok(w) => w,
        Err(e) => {
            capture.discard();
            return Err(format!("Cannot start the shell: {e}"));
        }
    };
    cmd.stdout(writer).stderr(writer2);
    // Takes the command, and with it the pipe's write ends: only the child holds them now.
    let tree = match off_runtime(|| gate.check().and_then(|()| started(cmd, sandboxed, gate))) {
        Ok(tree) => tree,
        Err(err) => {
            capture.discard();
            drop(sandbox_run);
            return Err(err);
        }
    };
    let title = description.map(str::trim).filter(|d| !d.is_empty()).unwrap_or(command).to_owned();
    let mut bg = Background::new(title, call, cx.session_id().to_owned(), Work::Command(tree), Some(capture));
    bg.spawn_epoch = gate.spawn_epoch;
    let shell = Arc::new(bg);
    *shell.hide.held() = cx.shells.keeps_out();
    *shell.sandbox_run.held() = sandbox_run;
    let approvals = cx.bash_approvals.as_ref().map(Arc::downgrade);
    let (saved_tx, saved_rx) = std::sync::mpsc::channel();
    let arrived = Arc::new(AtomicU64::new(0));
    #[cfg(test)]
    let delay = *cx.shells.reader_delay.held();
    // Reading and saving are apart, so that a save that waits (the disk, the shared cache) does
    // not hide that the output has ended.
    let (chunks_tx, chunks_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(UNSAVED_CHUNKS);
    let read = {
        let arrived = arrived.clone();
        std::thread::spawn(move || {
            #[cfg(test)]
            std::thread::sleep(delay);
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break true,
                    Ok(n) => {
                        arrived.fetch_add(1, Ordering::Release);
                        if chunks_tx.send(buf[..n].to_vec()).is_err() {
                            break false;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break false,
                }
            }
        })
    };
    let collect = {
        let (shell, arrived) = (shell.clone(), arrived.clone());
        std::thread::spawn(move || {
            let saved = crate::panics::caught_now(|| {
                for chunk in &chunks_rx {
                    crate::panics::point(&shell.owner, "collect");
                    shell.collect(&chunk);
                    arrived.fetch_add(1, Ordering::Release);
                }
            });
            if saved.is_err() {
                // The command goes on, and its end is told: only its output is cut here. Read on, or
                // it would wait for ever to write.
                shell.capture.as_ref().unwrap().held().mark_incomplete();
                for _ in &chunks_rx {
                    arrived.fetch_add(1, Ordering::Release);
                }
            }
            if !read.join().unwrap_or(false) {
                shell.capture.as_ref().unwrap().held().mark_incomplete();
            }
            // The end was published without it: nothing else closes the log.
            if shell.cut.load(Ordering::Acquire) {
                let mut capture = shell.capture.as_ref().unwrap().held();
                capture.finish();
                *shell.saved_capture.held() = capture.saved();
            }
            let _ = saved_tx.send(());
        })
    };
    let (waiting, shells) = (shell.clone(), Arc::downgrade(&cx.shells));
    #[cfg(test)]
    let outlived = *cx.shells.outlived.held();
    std::thread::spawn(move || {
        waiting.publishing(&shells, || {
            let Work::Command(tree) = &waiting.work else { return };
            let waited = tree.wait();
            crate::panics::point(&waiting.owner, "command end");
            // What it left running ends with it, so the output pipe closes. Drained once here.
            let end_result = tree.drain_end(END_DRAIN_LIMIT);
            #[cfg(test)]
            let end_result = if outlived {
                super::bash::EndResult::TimedOut { active_processes: Some(1), child_reaped: true }
            } else {
                end_result
            };
            if end_result == super::bash::EndResult::Ended
                && let Some(record) = waiting.sandbox_run.held().as_mut().and_then(|r| r.container_record.take())
            {
                crate::sandbox::settle_container_record(&record);
            }
            // A tree that ended says how the command went, whether or not all it wrote was read.
            if pipe_drained(&saved_rx, &arrived, PIPE_IDLE_LIMIT, PIPE_DRAIN_LIMIT) {
                let _ = collect.join();
            } else {
                waiting.cut.store(true, Ordering::Release);
            }
            // The command itself ended: its exit code stands, whatever it left behind. One that was
            // ended from here says that processes are still there.
            let ended_from_here = [&waiting.killed, &waiting.expired, &waiting.interrupted]
                .iter()
                .any(|flag| flag.load(Ordering::SeqCst));
            if matches!(end_result, super::bash::EndResult::TimedOut { child_reaped: true, .. })
                && waited.is_ok()
                && !ended_from_here
            {
                waiting.left_running.store(true, Ordering::Release);
            } else if let Some(err) = end_result.error_message() {
                waiting.finish_failed(err, &shells);
                return;
            }
            if let Ok(code) = &waited {
                waiting.record_sandbox_outcome(*code, approvals.as_ref());
            }
            waiting.finish(waited.map_or_else(|e| Ending::Failed(e.to_string()), Ending::Exit), &shells);
        });
    });
    Ok(shell)
}

pub(crate) enum WaitingFor {
    Command,
    Task,
}

#[derive(Default)]
struct ForegroundStep {
    launch: Option<String>,
    move_tasks: bool,
    moved: watch::Sender<bool>,
}

/// Only a live foreground wait can be moved. Dropping the future (Stop, close or a panic)
/// also removes the offer from the pane.
pub(crate) struct Foreground<'a> {
    shells: &'a Shells,
    signal: Option<watch::Receiver<bool>>,
}

impl Foreground<'_> {
    pub(crate) async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        self.signal.as_mut().unwrap().wait_for(|moved| *moved).await.map(|_| ())
    }
}

impl Drop for Foreground<'_> {
    fn drop(&mut self) {
        self.signal.take();
        self.shells.notify();
    }
}

impl Shells {
    pub(crate) fn foreground(
        &self,
        kind: WaitingFor,
        conversation: Option<&oi_kit_provider_types::conversation::Conversation>,
    ) -> Foreground<'_> {
        // The local launch stamp is fresh even if a provider reuses its message ID.
        let launch = conversation
            .and_then(|c| c.messages().iter().rfind(|m| m.role == rmcp::model::Role::Assistant))
            .and_then(crate::news::launch);
        let mut step = self.foreground.held();
        if launch.is_none() || step.launch != launch {
            step.launch = launch;
            step.move_tasks = false;
        }
        // Sibling Tasks already run together. Commands start serially and may depend
        // on the previous command's result, so each command needs a separate press.
        let (sender, signal) = watch::channel(matches!(kind, WaitingFor::Task) && step.move_tasks);
        step.moved = sender;
        let wait = Foreground { shells: self, signal: Some(signal) };
        drop(step);
        self.notify();
        wait
    }

    pub(crate) fn can_move_foreground(&self) -> bool {
        let step = self.foreground.held();
        step.moved.receiver_count() > 0 && !*step.moved.borrow()
    }

    pub(crate) fn move_foreground(&self) -> bool {
        let mut step = self.foreground.held();
        let moved = *step.moved.borrow();
        if moved || step.moved.send(true).is_err() {
            return false;
        }
        step.move_tasks = true;
        true
    }

    pub fn set_notify(&self, notify: Notify) {
        *self.notify.held() = Some(notify);
    }

    fn notify(&self) {
        let notify = self.notify.held().clone();
        if let Some(n) = notify {
            n();
        }
    }

    pub fn list(&self) -> Vec<ShellInfo> {
        self.list_for(None)
    }

    pub fn list_for(&self, owner: Option<&str>) -> Vec<ShellInfo> {
        self.list
            .held()
            .iter()
            .filter(|b| !b.is_agent() && b.visible_to(owner))
            .map(|b| ShellInfo {
                call: b.call().to_owned(),
                id: b.id().to_owned(),
                title: b.title(),
                is_call: b.is_call(),
                started_ms: b.started_ms,
                ended: b.end.held().clone(),
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn find(&self, id: &str) -> Option<Arc<Background>> {
        self.find_for(id, None)
    }

    pub(crate) fn find_for(&self, id: &str, owner: Option<&str>) -> Option<Arc<Background>> {
        self.list.held().iter().find(|b| b.id() == id && b.visible_to(owner)).cloned()
    }

    pub(super) fn saved_log_preview_for(&self, cx: &Context, path: &std::path::Path) -> String {
        let path = super::shown(path);
        let note = "Redaction keys for this log are unknown. Showing the retained preview.";
        let owner = cx.shell_owner_filter();
        self.list
            .held()
            .iter()
            .filter(|item| item.visible_to(owner))
            .find_map(|item| {
                let saved = item.saved_preview.held();
                let preview = saved.as_ref().filter(|preview| preview.log.as_deref() == Some(path.as_str()))?;
                let mut text = preview.show(0, None, note).0;
                item.keys().output(&mut text);
                Some(text)
            })
            .unwrap_or_else(|| format!("[{note} Full command log location: {path}]"))
    }

    /// Ends everything that still runs.
    pub fn end_all(&self) {
        self.end_all_for(None);
    }

    /// Ends everything that still runs (or only entries owned by `owner` when scoped to a child).
    pub fn end_all_for(&self, owner: Option<&str>) {
        let running: Vec<_> =
            self.list.held().iter().filter(|b| b.visible_to(owner) && b.end.held().is_none()).cloned().collect();
        for shell in running {
            shell.kill();
        }
    }

    fn session_id(&self) -> String {
        self.store.get().map(|s| s.id().to_owned()).unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn fixture(self: &Arc<Self>, job: bool) -> Arc<Background> {
        let b = self.unlisted_fixture(job);
        self.add(&b, None);
        b
    }

    #[cfg(test)]
    pub(crate) fn unlisted_fixture(&self, job: bool) -> Arc<Background> {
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
        let mut bg = Background::new("work".into(), "launch", String::new(), work, None);
        bg.spawn_epoch = self.stop_epoch.load(Ordering::Acquire);
        let b = Arc::new(bg);
        *b.hide.held() = self.keeps_out();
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
        let b = Arc::new(Background::new(
            "work".into(),
            "launch",
            cx.session_id().to_owned(),
            Work::Gone { call: false, wait: None },
            Some(capture),
        ));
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
        let b = Arc::new(Background::new(
            "work".into(),
            "launch",
            cx.session_id().to_owned(),
            Work::Gone { call: false, wait: None },
            Some(capture),
        ));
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
        let b = Arc::new(Background::new(
            "work".into(),
            "launch",
            cx.session_id().to_owned(),
            Work::Command(tree),
            Some(capture),
        ));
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
        self.list.held()
    }

    fn save_work(&self, item: &Background, checkpoint: bool) {
        if let Some(store) = self.store.get() {
            let mut record = item.record(store.answered().offset(item.id()), checkpoint);
            if item.imported.load(Ordering::Acquire) {
                record.call.clear();
                record.owner = None;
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
    /// submission releases the executions in this snapshot. Only in memory, so that Stop does not
    /// wait for a disk: [`Self::save_paused`] saves what it returns.
    pub(crate) fn pause_running(&self) -> Vec<Arc<Background>> {
        let list = self.list.held();
        let resume_at = self.users() + 1;
        self.stop_epoch.fetch_add(1, Ordering::AcqRel);
        let mark = |b: &&Arc<Background>| {
            // Held over both: a command that ends now has ended before Stop, or saves its end with
            // the mark.
            let end = b.end.held();
            if end.is_some() {
                return false;
            }
            #[cfg(test)]
            if let Some(run) = self.pausing.held().as_ref() {
                run(b);
            }
            b.resume_at.swap(resume_at, Ordering::AcqRel) != resume_at || b.capture.is_some()
        };
        list.iter().filter(mark).cloned().collect()
    }

    /// Saves the work a Stop paused. What ended since saved its own end, and a sealed ledger was
    /// saved by what sealed it.
    pub(crate) fn save_paused(&self, paused: &[Arc<Background>]) {
        let gate = self.sealed.held();
        if *gate {
            return;
        }
        for b in paused.iter().filter(|b| b.ending().is_none()) {
            self.save_work(b, true);
        }
    }

    /// The caller holds the publication gate through the final flush or writer release.
    pub(crate) fn checkpoint_commands(&self) {
        let Some(store) = self.store.get() else { return };
        let scan = store.answered();
        let work = self.list.held().clone();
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
            let ended = self.list.held().iter().find(|b| b.draining()).cloned();
            let Some(ended) = ended else { break };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            drop(gate);
            ended.wait_ended_within(left);
            gate = self.sealed.held();
        }
        gate
    }

    pub(crate) fn pending(&self, scan: &Scan, delivery: Delivery) -> Vec<Arc<Background>> {
        self.pending_for(scan, delivery, None)
    }

    pub(crate) fn pending_for(&self, scan: &Scan, delivery: Delivery, owner: Option<&str>) -> Vec<Arc<Background>> {
        self.list
            .held()
            .iter()
            .filter(|b| {
                b.visible_to(owner)
                    && (b.call().is_empty()
                        || b.imported.load(Ordering::Acquire)
                        || b.launch
                            .get()
                            .map_or_else(|| scan.calls.contains(b.call()), |id| scan.launches.contains(id)))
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

    pub(crate) fn news_for(
        &self,
        scan: &Scan,
        steered: bool,
        delivery: Delivery,
        owner: Option<&str>,
    ) -> Option<oi_kit_provider_types::conversation::message::Message> {
        let ended = self.pending_for(scan, delivery, owner);
        (!ended.is_empty()).then(|| crate::news::message(&ended, steered, scan))
    }

    /// Running shell commands currently owned by this session (not MCP calls or subagents).
    pub(crate) fn running_commands(&self) -> Vec<Arc<Background>> {
        self.list
            .held()
            .iter()
            .filter(|b| b.ending().is_none() && !b.is_call() && !matches!(b.work, Work::Agent))
            .cloned()
            .collect()
    }

    /// Running shell commands and background MCP/worker calls owned by this session (not
    /// subagents), carried across a same-folder same-session model replacement.
    pub(crate) fn running_same_session(&self) -> Vec<Arc<Background>> {
        self.list
            .lock()
            .unwrap()
            .iter()
            .filter(|b| b.ending().is_none() && !matches!(b.work, Work::Agent))
            .cloned()
            .collect()
    }

    /// True if any background MCP/worker call is currently running on this ledger.
    pub(crate) fn has_running_calls(&self) -> bool {
        self.list.held().iter().any(|b| b.is_call() && b.ending().is_none())
    }

    pub(crate) fn restore(
        &self,
        cx: &Context,
        store: crate::store::Store,
        records: Vec<Record>,
        known: usize,
        skip_live: &std::collections::HashSet<String>,
    ) {
        let _ = self.store.set(store);
        // Commands and calls share a counter. Child runs (including resumes)
        // have their own UUIDs. Preserve launch order and key by the full ID.
        let mut positions = std::collections::HashMap::new();
        let mut latest = Vec::new();
        for (index, record) in records.into_iter().enumerate() {
            self.reserve(&record.id);
            if record.unread && record.end.is_none() {
                // An end that was read stays: only the output it goes with is saved again later.
                let open =
                    latest.iter_mut().map(|(known, _): &mut (Record, bool)| known).filter(|known| known.end.is_none());
                if record.id.is_empty() {
                    // It can be of any work that had not ended by then.
                    open.for_each(|known| known.unread = true);
                    continue;
                }
                if positions.contains_key(&record.id) {
                    open.filter(|known| known.id == record.id).for_each(|known| known.unread = true);
                    continue;
                }
                // Without its call nothing says that the conversation still has it.
                if record.call.is_empty() {
                    continue;
                }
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
            if skip_live.contains(&record.id) {
                continue;
            }
            self.install(cx, record, imported);
        }
    }

    /// Keeps the number in the ID of earlier work from being given out again. Commands and calls
    /// share them.
    pub(crate) fn reserve(&self, id: &str) {
        let number = id.strip_prefix("bash_").or_else(|| id.strip_prefix("call_"));
        if let Some(n) = number.and_then(|n| n.parse::<u32>().ok()) {
            self.next.fetch_max(n.into(), Ordering::Relaxed);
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
        let mut b = Background::new(
            r.title,
            &r.call,
            r.owner.unwrap_or_default(),
            Work::Gone { call: r.id.starts_with("call_"), wait: r.wait },
            capture,
        );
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
            Some(r.end.unwrap_or_else(|| (if r.killed { Ending::Killed } else { Ending::Lost }, now_ms())))
                // That it was ended on purpose is known all the same.
                .map(|(end, at)| (if r.unread && !r.killed { Ending::Unread } else { end }, at));
        if transfer {
            self.save(&b);
        }
        self.list.held().push(Arc::new(b));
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
            record.owner = None;
            record.launch = None;
            record.capture = None;
            record.archive = record.archive.as_ref().map(Archive::for_transfer);
            record.resume_at = if self.paused(&b) { target.users() + 1 } else { 0 };
            // Masked before it is the destination's: of its file and of what it reads.
            if let Some(redactor) = target.keeps_out() {
                redactor.held().output(&mut record.output);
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

    /// Redirects running commands to a replacement session on the same history file.
    /// Keeps launch identity, capture references, and read offsets intact.
    pub(crate) fn redirect_running(&self, cx: &Context, running: Vec<Arc<Background>>) {
        let target = &cx.shells;
        target.next.fetch_max(self.next.load(Ordering::Relaxed), Ordering::Relaxed);
        if running.is_empty() {
            return;
        }
        for b in &running {
            if let Some(capture) = &b.capture {
                capture.held().hand_over(&cx.command_output);
            }
            if let Some(live) = &b.live_preview {
                live.held().hand_over(&cx.command_output);
            }
            if let Some(preview) = b.saved_preview.held().as_mut() {
                preview.hide(&cx.command_output);
            }
            *b.destination.held() = Some(Arc::downgrade(target));
            *b.hide.held() = target.keeps_out();
        }
        let mut source = self.list.held();
        let mut dest = target.list.held();
        for b in running {
            source.retain(|old| !Arc::ptr_eq(old, &b));
            dest.push(b);
        }
        drop(dest);
        drop(source);
        target.notify();
    }

    /// The source gate is still held. Redirect existing waiters only after the
    /// destination saved every record, so a failed handover leaves them intact.
    /// Marks each handed-over command as imported from another conversation.
    pub(crate) fn adopt_running(&self, cx: &Context, running: Vec<Arc<Background>>) {
        let target = &cx.shells;
        let answered = self.store.get().map(crate::store::Store::answered);
        if running.is_empty() {
            return;
        }
        for b in &running {
            if let Some(capture) = &b.capture {
                capture.held().hand_over(&cx.command_output);
            }
            if let Some(live) = &b.live_preview {
                live.held().hand_over(&cx.command_output);
            }
            // Its kept preview was masked with the source's keys. What the destination is told
            // of it, and saves from now on, hides its own keys too.
            if let Some(preview) = b.saved_preview.held().as_mut() {
                preview.hide(&cx.command_output);
            }
            if let Some(scan) = &answered {
                b.transferred_read.fetch_max(scan.offset(b.id()), Ordering::AcqRel);
            }
            let resume = if self.paused(b) { target.users() + 1 } else { 0 };
            b.resume_at.store(resume, Ordering::Release);
            b.imported.store(true, Ordering::Release);
            *b.destination.held() = Some(Arc::downgrade(target));
            *b.hide.held() = target.keeps_out();
        }
        let mut source = self.list.held();
        let mut dest = target.list.held();
        for b in running {
            source.retain(|old| !Arc::ptr_eq(old, &b));
            dest.push(b);
        }
        drop(dest);
        drop(source);
        target.notify();
    }

    /// Stops accepting new background work. Late registrations are refused and ended immediately.
    pub(crate) fn begin_close(&self) {
        self.closing.store(true, Ordering::Release);
    }

    pub(crate) fn stop_epoch(&self) -> u64 {
        self.stop_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    /// Register each execution under its own ID and its launching message,
    /// even when the provider has reused an earlier tool request ID.
    /// Returns `false` (and ends `shell`) if the ledger is already closing/sealed, the call was
    /// cancelled (Stop / undo), or a child's launching prompt was already staged-undone.
    fn register(
        &self,
        shell: &Arc<Background>,
        id: String,
        explicit_launch: Option<String>,
        cancel: Option<&CancellationToken>,
    ) -> bool {
        let gate = self.sealed.held();
        if *gate || self.is_closing() || cancel.is_some_and(CancellationToken::is_cancelled) {
            drop(gate);
            close_items(vec![shell.clone()], true);
            return false;
        }
        let launch = explicit_launch.or_else(|| self.store.get().and_then(|s| s.launch_message(shell.call())));
        if shell.from_child.load(Ordering::Acquire)
            && (launch.as_ref().is_some_and(|l| self.undone_launches.held().contains(l))
                || shell.turn.get().is_some_and(|turn| self.undone_turns.held().contains(turn)))
        {
            drop(gate);
            close_items(vec![shell.clone()], true);
            return false;
        }
        let _ = shell.id.set(id);
        *shell.hide.held() = self.keeps_out();
        if let Some(launch) = launch {
            let _ = shell.launch.set(launch);
        }
        {
            // With the list held, a Stop either finds this work there or is seen here.
            let mut list = self.list.held();
            if self.stop_epoch.load(Ordering::Acquire) != shell.spawn_epoch {
                shell.resume_at.fetch_max(self.users() + 1, Ordering::AcqRel);
            }
            list.push(shell.clone());
        }
        self.save(shell);
        drop(gate);
        self.notify();
        true
    }

    /// Lists a subagent's background run, started by the Task call `call`, under its own ID. The
    /// start is a record of the ledger at once, and the run is known by its launching message: an
    /// answer that comes before the step's tool responses are saved is kept (`Background::launch`).
    pub(crate) fn agent(self: &Arc<Self>, title: String, call: &str, launch: Option<String>) -> Arc<Background> {
        // Each execution, including a resume, has its own durable work ID.
        let mut bg = Background::new(title, call, self.session_id(), Work::Agent, None);
        bg.spawn_epoch = self.stop_epoch.load(Ordering::Acquire);
        let work = Arc::new(bg);
        self.register(&work, format!("agent_{}", uuid::Uuid::new_v4().simple()), launch, None);
        work
    }

    /// Lists a workflow's run ([`crate::workflows`]) under `id`, which starts with `flow_`: it is
    /// answered through [`Shells::answered`] like a subagent's. `None` where the ledger takes no
    /// more work (the session closes).
    pub(crate) fn flow(
        self: &Arc<Self>,
        id: String,
        title: String,
        call: &str,
        launch: Option<String>,
    ) -> Option<Arc<Background>> {
        let mut bg = Background::new(title, call, self.session_id(), Work::Agent, None);
        bg.spawn_epoch = self.stop_epoch.load(Ordering::Acquire);
        let work = Arc::new(bg);
        self.register(&work, id, launch, None).then_some(work)
    }

    /// The workflow `flow` goes on in a new run: the runs of it that a session's end cut off are
    /// told of no more, here and after the next restart, since the new run's end tells of the whole.
    pub(crate) fn flow_goes_on(&self, flow: &str) {
        let sealed = self.sealed.held();
        if *sealed {
            return;
        }
        let cut_off: Vec<Arc<Background>> = self
            .list
            .held()
            .iter()
            .filter(|b| b.id() == flow || b.id().strip_prefix(flow).is_some_and(|run| run.starts_with('_')))
            .filter(|b| matches!(b.ending(), Some(Ending::Lost | Ending::Unread)))
            .cloned()
            .collect();
        for b in cut_off {
            b.killed.store(true, Ordering::SeqCst);
            if let Some(end) = b.end.held().as_mut() {
                end.0 = Ending::Killed;
            }
            self.save(&b);
        }
    }

    /// The subagent's run `work` ended with `answer`: its end goes into the ledger like any other.
    pub(crate) fn answered(self: &Arc<Self>, work: &Background, answer: &Result<String, String>, stopped: bool) {
        let text = match answer {
            Ok(t) | Err(t) => t,
        };
        let shells = Arc::downgrade(self);
        work.publishing(&shells, || {
            crate::panics::point(&self.session_id(), "answered");
            work.collect(text.as_bytes());
            work.finish(if stopped { Ending::Killed } else { Ending::Exit(i32::from(answer.is_err())) }, &shells);
        });
    }

    #[cfg(test)]
    pub(crate) fn fixture_child(&self, id: String) -> Arc<Background> {
        let b = Arc::new(Background::new(
            "child".into(),
            "task",
            String::new(),
            Work::Gone { call: false, wait: None },
            None,
        ));
        self.register(&b, id, None, None);
        b
    }

    /// Lists the work, giving it its ID. Returns `None` if the session is closing/sealed or cancelled.
    #[cfg(test)]
    fn add(self: &Arc<Self>, shell: &Arc<Background>, limit: Option<Duration>) -> Option<String> {
        self.add_with_launch(shell, limit, None, None)
    }

    fn add_with_launch(
        self: &Arc<Self>,
        shell: &Arc<Background>,
        limit: Option<Duration>,
        launch: Option<String>,
        cancel: Option<&CancellationToken>,
    ) -> Option<String> {
        let kind = if shell.is_call() { "call" } else { "bash" };
        let id = format!("{kind}_{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        if !self.register(shell, id.clone(), launch, cancel) {
            return None;
        }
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
        Some(id)
    }

    /// Starts `command` in the background and answers with its id.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start(
        self: &Arc<Self>,
        cx: &Context,
        call: &str,
        command: &str,
        description: Option<&str>,
        cmd: Command,
        sandbox_run: Option<SandboxRun>,
        gate: &LaunchGate<'_>,
    ) -> Output {
        let child_info = cx.child_call();
        let (effective_call, explicit_launch, from_child) = match &child_info {
            Some((task_call, launch)) => (task_call.as_str(), launch.clone(), true),
            None => (call, None, false),
        };
        let start_gate = gate.with_undone_launch(explicit_launch.as_deref().or(gate.undone_launch));
        let shell = spawn(cx, effective_call, command, description, cmd, sandbox_run, &start_gate)?;
        if from_child {
            shell.from_child.store(true, Ordering::Release);
            if let Some(turn) = cx.parent_anchor.lock().unwrap().clone() {
                let _ = shell.turn.set(turn);
            }
        }
        #[cfg(any(test, feature = "fake"))]
        run_before_listed(cx.session_id());
        let Some(id) = self.add_with_launch(&shell, None, explicit_launch, gate.cancel) else {
            return Err(if gate.cancel.is_some_and(CancellationToken::is_cancelled) {
                "The command was stopped.".into()
            } else {
                "The session is closed.".into()
            });
        };
        let hear = if cx.wake {
            format!(" {WILL_HEAR}")
        } else if cx.can_wait() {
            " To wait for its end, call BashOutput with wait_seconds.".to_owned()
        } else {
            String::new()
        };
        Ok(format!("{STARTED}{id}. Read its output with BashOutput and end it with KillShell.{hear}"))
    }

    /// Takes over a foreground command at its time limit or at the user's request (no timeout).
    pub(crate) fn take_over(
        self: &Arc<Self>,
        shell: &Arc<Background>,
        waited: impl Into<Option<Duration>>,
        limit: Duration,
        step: Option<&crate::store::Loaded>,
        cancel: Option<&CancellationToken>,
    ) -> String {
        let Some(id) = self.add_with_launch(shell, Some(limit), None, cancel) else {
            return if cancel.is_some_and(CancellationToken::is_cancelled) {
                "The command was stopped.".into()
            } else {
                "The session is closed.".into()
            };
        };
        let (so_far, range) = if let Some((text, note, to)) = shell.command_preview(0) {
            (output_with_note(text, &note), Some(0..to))
        } else {
            let eof = shell.ending().is_some();
            shell.out.held().whole(&shell.keys(), eof)
        };
        // A middle cut leaves a gap, so the model still needs the full result.
        if let (Some(step), Some(range)) = (step, range)
            && so_far.len() <= bash::MAX_OUTPUT
        {
            step.reads().read(shell.call(), &id, range.end, false);
        }
        let so_far = if so_far.trim().is_empty() { "(no output yet)".to_owned() } else { so_far };
        let reason = match waited.into() {
            Some(timeout) => format!("did not finish in {} seconds and ", timeout.as_secs()),
            None => String::new(),
        };
        format!(
            "{so_far}\n\nThe command {reason}{MOVED}{id}. It goes on there: do not start it \
             again. {WILL_HEAR} BashOutput reads what it writes, KillShell ends it, and it is ended after {}.",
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
        let cancel_check = cancel.clone();
        let mut bg = Background::new(
            title,
            call,
            self.session_id(),
            Work::Call { cancel, server, connection, tool, input },
            None,
        );
        bg.spawn_epoch = self.stop_epoch.load(Ordering::Acquire);
        let work = Arc::new(bg);
        *work.hide.held() = self.keeps_out();
        let Some(id) = self.add_with_launch(&work, Some(CALL_MOVED_LIMIT), None, Some(&cancel_check)) else {
            return String::new();
        };
        let shells = Arc::downgrade(self);
        let session = self.session_id();
        let answer = answer(work.clone());
        crate::runtime::get().spawn(async move {
            let answered = crate::panics::caught(answer).await;
            work.publishing(&shells, || {
                crate::panics::point(&session, "call end");
                let (text, is_error) = answered.unwrap_or_else(|fault| (fault.told(crate::panics::CALL), true));
                work.collect(text.as_bytes());
                work.finish(Ending::Exit(i32::from(is_error)), &shells);
            });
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
        // Not held while output is read from the disk: Stop needs the list.
        let list = self.list.held().clone();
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
        let sealed = self.sealed.held();
        if b.ending().is_some() {
            drop(sealed);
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
        let list = self.list.held();
        let of = |b: &&Arc<Background>| {
            b.ending().is_none()
                && matches!(&b.work, Work::Call { server: s, connection: c, .. } if s == server && *c == connection)
        };
        list.iter().filter(of).cloned().collect()
    }

    /// Every unfinished item owned by this session, to end on a real close.
    pub(crate) fn running_for_close(&self) -> Vec<Arc<Background>> {
        self.list.held().iter().filter(|b| b.ending().is_none()).cloned().collect()
    }

    /// Running items whose process/call has not already exited, to interrupt during close
    /// before bounded draining. Already-exited (`draining`) commands are left to finish draining.
    pub(crate) fn running_to_interrupt(&self) -> Vec<Arc<Background>> {
        self.list.held().iter().filter(|b| b.ending().is_none() && !b.draining()).cloned().collect()
    }

    /// Clears remembered undone launch identities and turns when a staged undo is redone.
    pub(crate) fn clear_undone_launches(&self) {
        self.undone_launches.held().clear();
        self.undone_turns.held().clear();
    }

    /// Ends running background shells started by subagents whose launching prompt is being undone,
    /// including commands carried over across a model switch or MCP restart. Serializes with
    /// `register` via `sealed` so a command registering concurrently for an undone launch is
    /// refused and ended too.
    pub(crate) fn kill_undone_child_shells(&self, undone: &[oi_kit_provider_types::conversation::message::Message]) {
        use oi_kit_provider_types::conversation::message::MessageContent;
        let mut launches = std::collections::HashSet::new();
        let mut calls = std::collections::HashSet::new();
        for m in undone {
            if let Some(launch) = crate::news::launch(m) {
                launches.insert(launch);
            }
            for content in &m.content {
                if let MessageContent::ToolRequest(r) = content {
                    calls.insert(r.id.clone());
                }
            }
        }
        if launches.is_empty() && calls.is_empty() {
            return;
        }
        let _gate = self.sealed.held();
        if !launches.is_empty() {
            self.undone_launches.held().extend(launches.iter().cloned());
        }
        let doomed: Vec<Arc<Background>> = self
            .list
            .held()
            .iter()
            .filter(|b| {
                b.from_child.load(Ordering::Acquire)
                    && !b.imported.load(Ordering::Acquire)
                    && b.ending().is_none()
                    && match b.launch.get() {
                        Some(l) => launches.contains(l),
                        None => calls.contains(b.call()),
                    }
            })
            .cloned()
            .collect();
        drop(_gate);
        if doomed.is_empty() {
            return;
        }
        for b in &doomed {
            b.killed.store(true, Ordering::SeqCst);
        }
        close_items(doomed, true);
    }

    #[cfg(test)]
    pub(crate) fn turn_is_undone(&self, prompt: &str) -> bool {
        self.undone_turns.held().contains(prompt)
    }

    /// Ends the running background work that subagents started in the turns of `prompts`, which
    /// are being undone. For the agents of a workflow that went on in such a turn: they are of
    /// their run's call, which is of an earlier turn and stands, so
    /// [`Self::kill_undone_child_shells`] does not find what they started by its launch. The work
    /// itself says which turn it is of, so nothing needs the agent to be there still: it may have
    /// finished, or a model change replaced the session that started it. Serializes with
    /// `register` via `sealed`, as that does: what an agent still under way lists a moment later
    /// is refused and ended there.
    pub(crate) fn kill_undone_turns(&self, prompts: &[String]) {
        if prompts.is_empty() {
            return;
        }
        let gate = self.sealed.held();
        self.undone_turns.held().extend(prompts.iter().cloned());
        let doomed: Vec<Arc<Background>> = self
            .list
            .held()
            .iter()
            .filter(|b| {
                b.from_child.load(Ordering::Acquire)
                    && !b.imported.load(Ordering::Acquire)
                    && b.ending().is_none()
                    && b.turn.get().is_some_and(|turn| prompts.contains(turn))
            })
            .cloned()
            .collect();
        drop(gate);
        if doomed.is_empty() {
            return;
        }
        for b in &doomed {
            b.killed.store(true, Ordering::SeqCst);
        }
        close_items(doomed, true);
    }
}

impl std::fmt::Debug for Shells {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shells")
    }
}

/// For tests: runs `work` once, between the start of the next background command of session
/// `session`, or of a subagent of it, and its listing.
#[cfg(any(test, feature = "fake"))]
pub fn before_listed(session: &str, work: impl FnOnce() + Send + 'static) {
    BEFORE_LISTED.held().push((session.to_owned(), Box::new(work)));
}

#[cfg(any(test, feature = "fake"))]
type BeforeListed = (String, Box<dyn FnOnce() + Send>);

#[cfg(any(test, feature = "fake"))]
static BEFORE_LISTED: Mutex<Vec<BeforeListed>> = Mutex::new(Vec::new());

#[cfg(any(test, feature = "fake"))]
fn run_before_listed(session: &str) {
    let work = {
        let mut waiting = BEFORE_LISTED.held();
        let is_for =
            |id: &str| session.strip_prefix(id).is_some_and(|rest| rest.is_empty() || rest.starts_with("-agent-"));
        waiting.iter().position(|(id, _)| is_for(id)).map(|at| waiting.remove(at).1)
    };
    if let Some(work) = work {
        off_runtime(work);
    }
}

static CLOSING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// Runs a session-close continuation on a blocking worker tracked by [`wait_closing`],
/// so tab close / app exit never blocks the window thread.
pub(crate) fn run_closing(f: impl FnOnce() + Send + 'static) {
    *CLOSING.0.held() += 1;
    crate::runtime::get().spawn_blocking(move || {
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                let mut count = CLOSING.0.held();
                *count = count.saturating_sub(1);
                if *count == 0 {
                    CLOSING.1.notify_all();
                }
            }
        }
        let _done = Done;
        f();
    });
}

/// Ends unfinished work collected by late registration or drop. When `background` is true,
/// process-tree termination runs on a tracked blocking worker so the window thread never waits.
pub(crate) fn close_items(items: Vec<Arc<Background>>, background: bool) {
    if items.is_empty() {
        return;
    }
    let mut blocking = Vec::new();
    for item in items {
        if matches!(item.work, Work::Command(_)) {
            blocking.push(item);
        } else {
            item.kill();
        }
    }
    if blocking.is_empty() {
        return;
    }
    if !background {
        for item in blocking {
            item.kill();
        }
        return;
    }
    run_closing(move || {
        for item in blocking {
            item.kill();
        }
    });
}

/// Waits up to `limit` for background close workers started by [`crate::Session::close`]
/// or [`Shells::drop`] to finish before process exit.
pub fn wait_closing(limit: Duration) {
    let deadline = Instant::now() + limit;
    let mut count = CLOSING.0.held();
    while *count > 0 {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let (guard, timeout) = CLOSING.1.wait_timeout(count, left).unwrap_or_else(|e| e.into_inner());
        count = guard;
        if timeout.timed_out() {
            break;
        }
    }
}

impl Drop for Shells {
    fn drop(&mut self) {
        // Never block the dropping (e.g., window) thread waiting on OS process reaping.
        close_items(self.running_for_close(), true);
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
        Some(Ending::Unread) => "Status: ended, but its result cannot be read".into(),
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
        OUTPUT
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
    /// The tool as a subagent gets it: it can wait for the end, which the subagent is not told of.
    pub(crate) fn for_child() -> rmcp::model::Tool {
        let Value::Object(mut schema) = BashOutput.schema() else { unreachable!() };
        schema["properties"]["wait_seconds"] = json!({
            "type": "integer",
            "description": format!("Wait up to this long (at most {LONGEST_WAIT}) for it to end; answers as soon as it does")
        });
        let description = format!(
            "{} To wait for the end of a command, set wait_seconds instead of sleeping; call again while it still runs.",
            BashOutput.description()
        );
        rmcp::model::Tool::new(OUTPUT, description, Arc::new(schema))
    }

    /// Waits for the work to end, as long as a subagent's call asks for. False when it was stopped.
    pub(crate) async fn wait(cx: &Context, input: &JsonObject, cancel: &CancellationToken) -> bool {
        let seconds = super::number(input, "wait_seconds").unwrap_or(0).min(LONGEST_WAIT);
        if seconds == 0 || !cx.can_wait() {
            return true;
        }
        let shell = string(input, "bash_id").and_then(|id| cx.shells.find_for(id, cx.shell_owner_filter()));
        let Some(shell) = shell.filter(|s| !cx.shells.paused(s)) else { return true };
        tokio::select! {
            biased;
            () = cancel.cancelled() => false,
            _ = tokio::time::timeout(Duration::from_secs(seconds), shell.wait()) => true,
        }
    }

    pub(crate) fn read(cx: &Context, input: &JsonObject, request: &str, scan: &mut Scan) -> Output {
        let id = string(input, "bash_id").ok_or("bash_id is required.")?;
        let filter = string(input, "filter")
            .filter(|s| !s.is_empty())
            .map(regex::Regex::new)
            .transpose()
            .map_err(|e| format!("The filter is not a valid expression: {e}"))?;
        let shell = cx
            .shells
            .find_for(id, cx.shell_owner_filter())
            .ok_or_else(|| format!("No background shell has the ID {id}."))?;
        if cx.shells.paused(&shell) {
            return Err("The result waits for a message from the user.".into());
        }
        // Kept late, it goes into the ledger now.
        if shell.ending().is_some() && shell.keep_archive() {
            let sealed = cx.shells.sealed.held();
            if !*sealed {
                super::capture_budget::hurried(|| cx.shells.save(&shell));
            }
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
        if ended && let Some(refusal) = shell.sandbox_refusal_note() {
            answer.push_str(&format!("\n\n{refusal}"));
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
        "Ends a background shell and everything it started, or stops a running Task by background or subagent ID."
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
        let shell = cx
            .shells
            .find_for(id, cx.shell_owner_filter())
            .ok_or_else(|| format!("No background shell has the ID {id}."))?;
        if cx.shells.paused(&shell) {
            return Err("The result waits for a message from the user.".into());
        }
        if shell.is_agent() {
            return Err("No running Task with this ID can be stopped here.".into());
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
        assert_eq!(out.whole(&Redactor::default(), true).0, "hello\n");
        assert_eq!(out.page(0, PART, &Redactor::default(), true).0, "hello\n");
        assert!(out.page(out.total, PART, &Redactor::default(), true).0.is_empty());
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
        let whole = out.whole(&Redactor::default(), true).0;
        assert!(
            whole.starts_with("0123456789") && whole.ends_with("THE END\n") && whole.contains("were not kept"),
            "{whole}"
        );
        let (text, lost, _, _) = out.page(out.at, KEEP + SLACK, &Redactor::default(), true);
        assert!(text.ends_with("THE END\n") && lost == 0, "{lost}");
        assert_eq!(out.page(0, 1000, &Redactor::default(), true).0.as_bytes(), &line.repeat(16)[..1000]);
    }

    /// A result read slowly from the disk does not hold up Stop.
    #[test]
    fn stop_does_not_wait_for_an_answer_that_is_being_read() {
        let shells = Arc::new(Shells::default());
        let b = shells.fixture(true);
        b.collect(b"REPORT");
        b.finish(Ending::Exit(0), &Arc::downgrade(&shells));
        std::thread::scope(|scope| {
            let reading = b.out.lock().unwrap();
            let answer = scope.spawn(|| shells.answer_of("w", &json!({"job": "job_1"}), "look", &mut Scan::default()));
            std::thread::sleep(Duration::from_millis(200));
            let (done, stopped) = std::sync::mpsc::channel();
            let stopping = shells.clone();
            scope.spawn(move || {
                stopping.pause_running();
                let _ = done.send(());
            });
            let stopped = stopped.recv_timeout(Duration::from_secs(2));
            assert!(!answer.is_finished());
            drop(reading);
            assert!(stopped.is_ok(), "Stop waited for the read");
            assert!(answer.join().unwrap().unwrap().contains("REPORT"));
        });
    }

    #[test]
    fn ranges_are_repeatable_and_end_on_character_boundaries() {
        let mut out = Buffer::default();
        let text = "茶".repeat(25000);
        out.push(text.as_bytes());
        let mut all = String::new();
        loop {
            let (part, lost, more, _) = out.page(all.len(), PART, &Redactor::default(), true);
            assert_eq!(lost, 0);
            assert_eq!(part, out.page(all.len(), PART, &Redactor::default(), true).0);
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
                assert!(b.notice(0, usize::MAX).0.as_bytes() == &expected[len - KEEP..]);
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

    #[test]
    fn a_command_rechecks_new_keys_before_previewing_or_advancing() {
        for memory in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let cx = Context::new(dir.path().into());
            let keys = Arc::new(Mutex::new(Redactor::default()));
            cx.shells.mask_output(keys.clone());
            let (b, path) = Shells::fixture_command(&cx, dir.path(), memory);
            b.collect(b"\xffnewly");
            keys.lock().unwrap().add(&crate::Secret::new("newly-known"));
            let (text, _, to) = b.command_preview(0).unwrap();
            assert!(!text.contains("newly"));
            assert_eq!(to, 1);
            assert_eq!(b.record(0, true).preview.unwrap().end(), 1);
            b.collect(b"-known end");
            b.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
            let (text, _, end) = b.command_preview(to).unwrap();
            assert!(text.starts_with("*********** end"));
            assert_eq!(end, 16);
            assert!(!b.record(to, false).preview.unwrap().text.contains("newly"));
            if !memory {
                assert_eq!(std::fs::read(path).unwrap(), b"\xffnewly-known end");
            }
        }
    }

    #[test]
    fn a_restored_command_preview_does_not_acknowledge_the_cut_middle() {
        for memory in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let cx = Context::new(dir.path().into());
            let (b, path) = Shells::fixture_command(&cx, dir.path(), memory);
            b.collect(&vec![b'a'; 80 * 1024]);
            b.collect(b"known-later");
            b.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
            let record = b.record(0, false);
            let (_, _, to) = b.command_preview(0).unwrap();
            assert_eq!(to, 25 * 1024);
            if !memory {
                std::fs::remove_file(path).unwrap();
            }
            let restored = Shells::default();
            let keys = Arc::new(Mutex::new(Redactor::default()));
            restored.mask_output(keys.clone());
            restored.install(&cx, record, false);
            let work = restored.find(b.id()).unwrap();
            keys.lock().unwrap().add(&crate::Secret::new("known-later"));
            let (text, _, through) = work.command_preview(0).unwrap();
            assert_eq!(through, to);
            assert!(text.ends_with("***********"));
            assert_eq!(work.command_preview(to).unwrap().2, to);
        }
    }

    fn running() -> (Arc<Shells>, Arc<Background>, Arc<Mutex<Redactor>>) {
        let shells = Arc::new(Shells::default());
        let keys = Arc::new(Mutex::new(Redactor::new(&crate::Secret::new("pending-old"))));
        shells.mask_output(keys.clone());
        let b = shells.fixture(false);
        (shells, b, keys)
    }

    #[test]
    fn replacement_rechecks_the_live_tail_and_pending_prefix() {
        let (shells, b, keys) = running();
        b.collect(b"first newly-known and more-pending");
        keys.lock().unwrap().add(&crate::Secret::new("newly-known"));
        keys.lock().unwrap().add(&crate::Secret::new("more-pending-end"));
        assert!(b.output() == "first *********** and ");
        b.collect(b"-end next newly");
        assert!(b.notice(0, usize::MAX).0 == "first *********** and **************** next ");
        b.finish(Ending::Exit(0), &Arc::downgrade(&shells));
        assert!(b.record(0, false).output == "first *********** and **************** next newly");
    }

    #[test]
    fn replacement_masks_archive_only_bytes_and_both_retained_edges() {
        let (shells, b, keys) = running();
        let len = KEEP + SLACK + 512;
        let mut bytes = vec![b'.'; len];
        let mut expected = bytes.clone();
        for edge in [HEAD, 65536, len - KEEP, len - PREVIEW] {
            bytes[edge - 5..edge + 6].copy_from_slice(b"newly-known");
            expected[edge - 5..edge + 6].fill(b'*');
        }
        b.collect(&bytes);
        keys.lock().unwrap().add(&crate::Secret::new("newly-known"));
        assert!(b.part(65536 - 6, 13).0 == ".***********.");
        assert!(b.output().as_bytes().starts_with(&expected[..HEAD]));
        assert!(b.notice(0, usize::MAX).0.as_bytes() == &expected[len - KEEP..]);
        b.collect(b"!");
        b.finish(Ending::Exit(0), &Arc::downgrade(&shells));
        expected.push(b'!');
        let record = b.record(0, false);
        assert!(record.output.as_bytes() == &expected[record.at..]);
        bytes.push(b'!');
        assert!(record.archive.unwrap().range(0, bytes.len()).unwrap() == bytes);
    }

    #[test]
    fn the_next_page_after_a_key_change_starts_at_the_previous_receipt() {
        let (_shells, b, keys) = running();
        let mut scan = Scan::default();
        b.collect(&vec![b'.'; PART - 4]);
        b.collect(b"newly-known next");
        let (first, lost, more, to) = b.part(0, PART);
        assert_eq!((first.len(), lost, more, to), (PART, 0, 12, PART));
        scan.read("first", b.id(), to, false);
        keys.lock().unwrap().add(&crate::Secret::new("newly-known"));
        let (next, lost, more, to) = b.part(scan.offset(b.id()), PART);
        assert!(next == "******* next");
        assert_eq!((lost, more, to), (0, 0, PART + 12));
        scan.read("next", b.id(), to, false);
        assert!(b.part(scan.offset(b.id()), PART).0.is_empty());
    }

    #[test]
    fn reopening_rechecks_saved_ranges_and_preview_with_the_current_key() {
        let (source, b, _) = running();
        b.collect(b"newly-known");
        b.collect(&vec![b'.'; PREVIEW]);
        b.collect(b"newly-known");
        b.finish(Ending::Exit(0), &Arc::downgrade(&source));
        let record = b.record(0, false);
        let dir = tempfile::tempdir().unwrap();
        record.archive.as_ref().unwrap().save(&dir.path().join("s.jsonl"), record.file.as_ref().unwrap()).unwrap();
        let restored = Shells::default();
        restored.mask_output(Arc::new(Mutex::new(Redactor::new(&crate::Secret::new("newly-known")))));
        restored.install(&Context::new(dir.path().into()), record, false);
        let b = restored.find("bash_1").unwrap();
        assert!(b.part(0, 11).0 == "***********");
        assert!(b.notice(0, usize::MAX).0.ends_with("***********"));
    }

    #[test]
    fn learning_a_key_between_pages_moves_the_next_cut_and_preserves_receipts() {
        let (_shells, b, keys) = running();
        b.collect(&vec![b'.'; 2 * PART - 4]);
        b.collect(b"newly-known end");
        let (_, _, _, first) = b.part(0, PART);
        keys.lock().unwrap().add(&crate::Secret::new("newly-known"));
        let (page, lost, more, second) = b.part(first, PART);
        assert_eq!((page.len(), lost, more, second), (PART - 4, 0, 15, 2 * PART - 4));
        let (whole, _, more, third) = b.part(second, 3);
        assert!(whole == "***********");
        assert_eq!((more, third), (4, second + 11));
        assert!(b.part(third, PART).0 == " end");
    }

    #[test]
    fn a_notice_includes_a_whole_masked_match_at_its_cut() {
        let (shells, b, keys) = running();
        b.collect(b"before newly-known");
        b.collect(&vec![b'.'; 3996]);
        b.finish(Ending::Exit(0), &Arc::downgrade(&shells));
        keys.lock().unwrap().add(&crate::Secret::new("newly-known"));
        let notice = crate::news::message(&[b], false, &Scan::default());
        assert!(notice.as_concat_text().contains("***********..."));
    }

    #[test]
    fn a_pipe_that_still_gives_output_is_waited_for_and_no_longer_than_the_limit() {
        let ms = Duration::from_millis;
        for (chunks, closes, drained) in [(8, true, true), (0, false, false), (1000, false, false)] {
            let (tx, rx) = std::sync::mpsc::channel();
            let arrived = Arc::new(AtomicU64::new(0));
            let (stop, count) = (Arc::new(AtomicBool::new(false)), arrived.clone());
            let stopped = stop.clone();
            // A chunk every 50 ms, then the end of the pipe or silence with it open.
            let reader = std::thread::spawn(move || {
                for _ in 0..chunks {
                    if stopped.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(ms(50));
                    count.fetch_add(1, Ordering::SeqCst);
                }
                if closes {
                    let _ = tx.send(());
                }
                tx
            });
            let start = Instant::now();
            assert_eq!(pipe_drained(&rx, &arrived, ms(300), ms(1200)), drained, "{chunks} chunks");
            let took = start.elapsed();
            assert!(took < ms(5000), "{took:?}");
            // Longer than one idle wait where output went on.
            assert!(chunks == 0 || took > ms(300), "{chunks} chunks: {took:?}");
            stop.store(true, Ordering::SeqCst);
            drop(reader.join());
        }
    }

    #[test]
    fn a_collector_that_lags_behind_an_ended_command_leaves_its_exit_code() {
        let temp = tempfile::tempdir().unwrap();
        let cx = Context::new(temp.path().to_owned());
        // Far later than the wait, however slowly the command itself starts and ends.
        *cx.shells.reader_delay.lock().unwrap() = Duration::from_secs(120);
        let input = serde_json::json!({"command": "exit 3", "run_in_background": true});
        let run = crate::tools::bash::run(&cx, "t", input.as_object().unwrap(), &[]);
        crate::runtime::get().block_on(run).unwrap();
        let work = cx.shells.find(&cx.shells.list()[0].id).unwrap();
        assert!(work.wait_ended());
        assert_eq!(work.ending(), Some(Ending::Exit(3)));
        let (text, _) = work.capture.as_ref().unwrap().lock().unwrap().try_preview_at(0, None, 0).unwrap();
        assert!(text.contains("could not be read to its end"), "{text}");
    }

    /// The cache's lock is held elsewhere throughout: the command runs, and its result comes back
    /// without a saved log.
    #[test]
    fn a_held_cache_lock_does_not_hold_up_a_command() {
        let temp = tempfile::tempdir().unwrap();
        let cap = temp.path().join("cap");
        let root = Capture::prepare_test_root(&cap);
        let mut cx = Context::new(temp.path().to_owned());
        cx.capture_root = Some(cap);
        let _held = crate::tools::capture_budget::lock(&root).unwrap();
        let start = Instant::now();
        let input = serde_json::json!({"command": "echo held-lock"});
        let run = crate::tools::bash::run(&cx, "t", input.as_object().unwrap(), &[]);
        let answer = crate::runtime::get().block_on(run).unwrap();
        assert!(answer.contains("held-lock") && answer.contains("busy"), "{answer}");
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", start.elapsed());
    }

    /// Something holds the capture itself, as a collector does while it waits: the end is still
    /// published, within the limit, with what is kept in memory.
    #[test]
    fn a_held_capture_does_not_hold_up_the_end_of_a_command() {
        let temp = tempfile::tempdir().unwrap();
        let cx = Context::new(temp.path().to_owned());
        let (work, _) = Shells::fixture_command(&cx, temp.path(), true);
        work.collect(b"seen before the stall");
        let held = work.capture.as_ref().unwrap().lock().unwrap();
        work.cut.store(true, Ordering::SeqCst);
        let (done, finished) = std::sync::mpsc::channel();
        let (ending, shells) = (work.clone(), Arc::downgrade(&cx.shells));
        std::thread::spawn(move || {
            ending.finish(Ending::Exit(0), &shells);
            let _ = done.send(ending.output());
        });
        let text = finished.recv_timeout(Duration::from_secs(60)).expect("the end waited for the capture");
        drop(held);
        assert_eq!(work.ending(), Some(Ending::Exit(0)));
        assert!(text.contains("seen before the stall"), "{text}");
    }

    #[test]
    fn a_command_whose_leftovers_outlive_the_drain_reports_its_exit_code_and_a_note() {
        let temp = tempfile::tempdir().unwrap();
        let cx = Context::new(temp.path().to_owned());
        *cx.shells.outlived.lock().unwrap() = true;
        let input = serde_json::json!({"command": "echo main-done"});
        let run = crate::tools::bash::run(&cx, "t", input.as_object().unwrap(), &[]);
        let answer = crate::runtime::get().block_on(run).unwrap();
        assert!(answer.contains("main-done") && answer.contains(LEFT_RUNNING), "{answer}");
    }

    #[test]
    fn a_killed_command_whose_processes_outlive_the_drain_does_not_say_it_ended() {
        let temp = tempfile::tempdir().unwrap();
        let cx = Context::new(temp.path().to_owned());
        *cx.shells.outlived.lock().unwrap() = true;
        let command = if cfg!(windows) { "Start-Sleep -Seconds 2" } else { "sleep 2" };
        let input = serde_json::json!({"command": command, "run_in_background": true});
        let run = crate::tools::bash::run(&cx, "t", input.as_object().unwrap(), &[]);
        crate::runtime::get().block_on(run).unwrap();
        let work = cx.shells.find(&cx.shells.list()[0].id).unwrap();
        // The mark alone: the command still exits by itself, as one that ends just before a kill.
        work.killed.store(true, Ordering::SeqCst);
        assert!(work.wait_ended());
        assert!(
            matches!(work.ending(), Some(Ending::Failed(why)) if why.contains("process tree")),
            "{:?}",
            work.ending()
        );
    }

    /// A subagent's or MCP server's large result while the cache is busy: none of it is cut, and
    /// it is archived once the cache is free.
    #[test]
    fn a_large_result_is_kept_whole_while_the_cache_is_busy_and_archived_later() {
        use crate::tools::capture_budget::BUSY;
        let temp = tempfile::tempdir().unwrap();
        let cx = Context::new(temp.path().to_owned());
        let work = cx.shells.unlisted_fixture(false);
        cx.shells.add(&work, None).unwrap();
        let text = "0123456789abcdef".repeat(8 * 1024);
        work.collect(text.as_bytes());
        BUSY.set(true);
        work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
        let record = work.record(0, false);
        BUSY.set(false);
        assert!(record.archive.is_none() && record.at == text.len() - PREVIEW, "{}", record.at);
        let (page, lost, more, _) = work.part(0, PART);
        assert_eq!((lost, page.len() + more), (0, text.len()), "cut without an archive");
        assert!(work.keep_archive(), "not archived once the cache is free");
        let archive = work.record(0, false).archive.unwrap();
        assert_eq!(archive.range(0, 16).unwrap(), b"0123456789abcdef");
    }

    /// Waiting for a busy capture leaves the runtime's one worker to the other chats.
    #[test]
    fn news_of_a_command_with_a_busy_capture_leaves_the_runtime_running() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_time().build().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let cx = Context::new(temp.path().to_owned());
        let (work, _) = Shells::fixture_command(&cx, temp.path(), true);
        work.collect(b"output");
        work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
        let held = work.capture.as_ref().unwrap().lock().unwrap();
        let waiting = work.clone();
        let (telling, started) = std::sync::mpsc::channel();
        let told = rt.spawn(async move {
            telling.send(()).unwrap();
            crate::news::message(&[waiting], false, &Scan::default()).as_concat_text()
        });
        started.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        rt.block_on(rt.spawn(async {})).unwrap();
        assert!(start.elapsed() < CAPTURE_WAIT / 2, "the worker was held: {:?}", start.elapsed());
        assert!(rt.block_on(told).unwrap().contains("output"));
        drop(held);
    }

    /// The log's file is gone when a last write comes, then the capture's lock is poisoned: the
    /// command still finishes with its exit code and its output.
    #[test]
    fn a_late_write_and_a_poisoned_capture_leave_a_finished_command() {
        for poisoned in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let cx = Context::new(temp.path().to_owned());
            let (work, _) = Shells::fixture_command(&cx, temp.path(), false);
            work.collect(b"before ");
            if poisoned {
                let held = work.clone();
                let panicked = std::thread::spawn(move || {
                    let _capture = held.capture.as_ref().unwrap().lock().unwrap();
                    panic!("a panic with the capture held");
                });
                assert!(panicked.join().is_err() && work.capture.as_ref().unwrap().is_poisoned());
            } else {
                work.capture.as_ref().unwrap().lock().unwrap().finish();
            }
            work.collect(b"after");
            work.finish(Ending::Exit(0), &Arc::downgrade(&cx.shells));
            assert_eq!(work.ending(), Some(Ending::Exit(0)), "poisoned: {poisoned}");
            let output = work.output();
            assert!(output.contains("before after"), "poisoned: {poisoned}: {output}");
            assert_eq!(output.contains("already closed"), !poisoned, "{output}");
            let record = work.record(0, false);
            assert!(record.preview.unwrap().text.contains("before after"));
        }
    }

    #[test]
    fn finish_failed_is_preserved_even_when_killed_or_expired() {
        let (shells, b, _) = running();
        b.killed.store(true, Ordering::SeqCst);
        b.finish_failed("timed out waiting for process tree to end".into(), &Arc::downgrade(&shells));
        assert_eq!(b.ending(), Some(Ending::Failed("timed out waiting for process tree to end".into())));

        let (shells2, b2, _) = running();
        b2.expired.store(true, Ordering::SeqCst);
        b2.finish_failed("output pipe did not close within 2 seconds".into(), &Arc::downgrade(&shells2));
        assert_eq!(b2.ending(), Some(Ending::Failed("output pipe did not close within 2 seconds".into())));
    }

    #[test]
    fn end_all_requests_termination_without_blocking_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        let cx = Context::new(dir.path().to_path_buf());
        let sleep_cmd = if cfg!(windows) { "Start-Sleep -Seconds 60" } else { "sleep 60" };
        let gate = LaunchGate::new(&cx, cx.shells.stop_epoch(), None, None, None);
        let mut started = Vec::new();
        for i in 0..3 {
            let mut cmd = bash::shell(sleep_cmd);
            cmd.current_dir(dir.path());
            let sh = spawn(&cx, &format!("c{i}"), sleep_cmd, None, cmd, None, &gate).unwrap();
            let id = cx.shells.add(&sh, None);
            started.push((id, sh));
        }
        let t0 = Instant::now();
        cx.shells.end_all();
        assert!(t0.elapsed() < Duration::from_secs(1), "end_all blocked caller for {:?}", t0.elapsed());
        for (_, sh) in &started {
            assert!(sh.wait_ended_within(Duration::from_secs(5)), "waiter thread did not publish end");
            assert_eq!(sh.ending(), Some(Ending::Killed));
        }
    }

    #[test]
    fn background_and_timeout_handover_preserve_structured_sandbox_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let status = dir.path().join("launcher-status.txt");
        std::fs::write(&status, "ProcessContainer could not start").unwrap();
        let (shells, b, _) = running();
        *b.sandbox_run.lock().unwrap() = Some(SandboxRun {
            platform: crate::sandbox::SandboxPlatform::Windows,
            network: false,
            launcher_status: Some(status.clone()),
            container_record: None,
            unattended: false,
            cwd: dir.path().to_path_buf(),
            command: "git commit -m test".into(),
            budget_lease: None,
            proxy: None,
        });
        b.record_sandbox_outcome(125, None);
        b.finish(Ending::Exit(125), &Arc::downgrade(&shells));
        assert!(!status.exists(), "launcher status file must be consumed and deleted");
        let note = b.sandbox_refusal_note().expect("trusted launcher refusal recorded");
        assert!(note.contains("Windows sandbox launcher") && note.contains("ProcessContainer could not start"));
        let notice = crate::news::message(std::slice::from_ref(&b), false, &Scan::default());
        assert!(notice.as_concat_text().contains("Windows sandbox launcher"), "{}", notice.as_concat_text());
        // Unsandboxed commands never attach a sandbox refusal note.
        let (shells2, plain, _) = running();
        plain.collect(b"Permission denied on .git/index.lock");
        plain.record_sandbox_outcome(128, None);
        plain.finish(Ending::Exit(128), &Arc::downgrade(&shells2));
        assert!(plain.sandbox_refusal_note().is_none());
    }

    #[test]
    fn a_refused_site_is_named_and_the_proxy_ends_with_its_command() {
        use base64::Engine as _;
        use std::io::{Read as _, Write as _};

        for panics in [false, true] {
            let (shells, b, _) = running();
            let sites = crate::sandbox::allowlist::Allowlist::from_patterns(&["crates.io"]).unwrap();
            let proxy = crate::sandbox::proxy::SiteProxy::start(sites).unwrap();
            let port = proxy.address().port();
            let url = proxy.address().url();
            let secret = url.strip_prefix("http://").unwrap().split_once('@').unwrap().0;
            let secret = base64::engine::general_purpose::STANDARD.encode(secret);
            let mut asking = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(asking, "CONNECT evil.example:443 HTTP/1.1\r\nProxy-Authorization: Basic {secret}\r\n\r\n").unwrap();
            let mut said = String::new();
            asking.read_to_string(&mut said).unwrap();
            assert!(said.starts_with("HTTP/1.1 403"), "{said}");
            *b.sandbox_run.lock().unwrap() = Some(SandboxRun {
                platform: crate::sandbox::SandboxPlatform::Windows,
                network: false,
                launcher_status: None,
                container_record: None,
                unattended: false,
                cwd: std::env::temp_dir(),
                command: "tool".into(),
                budget_lease: None,
                proxy: Some(proxy),
            });
            // What curl and Git print names no host.
            b.collect(b"curl: (56) CONNECT tunnel failed, response 403");
            b.record_sandbox_outcome(56, None);
            let note = b.sandbox_refusal_note().unwrap();
            assert!(note.contains("refused evil.example") && note.contains("outside_sandbox"), "{note}");
            if panics {
                b.publishing(&Arc::downgrade(&shells), || panic!("on purpose"));
            } else {
                b.finish(Ending::Exit(56), &Arc::downgrade(&shells));
            }
            assert!(b.sandbox_run.lock().unwrap().as_ref().unwrap().proxy.is_none());
            // The port closes a moment later, on the proxy's own thread.
            let until = Instant::now() + Duration::from_secs(5);
            while std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                assert!(Instant::now() < until, "the proxy outlived its command");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    #[test]
    fn register_checks_pause_cancel_and_undone_launch() {
        use oi_kit_provider_types::conversation::message::Message;

        // 1. Work spawned before Stop (`pause_running`) whose registration lands after Stop
        //    inherits the pause watermark, while brand-new work spawned after Stop does not.
        let shells = Arc::new(Shells::default());
        let racing_with_stop = shells.unlisted_fixture(false);
        shells.pause_running();
        assert!(shells.add(&racing_with_stop, None).is_some());
        assert!(
            shells.paused(&racing_with_stop),
            "work spawned before Stop and registered after pause_running must be paused"
        );
        let started_after_stop = shells.unlisted_fixture(false);
        assert!(shells.add(&started_after_stop, None).is_some());
        assert!(
            !shells.paused(&started_after_stop),
            "new work spawned by a later round after Stop must not be falsely paused"
        );

        // 2. Registering with a cancelled token is refused and ends the item immediately.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let doomed = shells.unlisted_fixture(false);
        assert!(shells.add_with_launch(&doomed, None, None, Some(&cancelled)).is_none());
        assert!(doomed.killed.load(Ordering::SeqCst), "cancelled registration must kill the item");
        assert!(shells.find(doomed.id()).is_none() || doomed.id().is_empty());

        // 3. Registering a child command whose launch identity was staged-undone is refused.
        let mut msg = Message::assistant()
            .with_generated_id_if_missing()
            .with_tool_request("t_undone", Ok(rmcp::model::CallToolRequestParams::new("Task")));
        crate::news::mark_launch(&mut msg);
        let undone_launch = crate::news::launch(&msg).unwrap();
        shells.kill_undone_child_shells(&[msg]);

        let late_child = shells.unlisted_fixture(false);
        late_child.from_child.store(true, Ordering::Release);
        assert!(
            shells.add_with_launch(&late_child, None, Some(undone_launch.clone()), None).is_none(),
            "child shell registering concurrently with undo of its launch must be refused"
        );
        assert!(late_child.killed.load(Ordering::SeqCst));

        // Redo clears undone_launches.
        shells.clear_undone_launches();
        let after_redo = shells.unlisted_fixture(false);
        after_redo.from_child.store(true, Ordering::Release);
        assert!(shells.add_with_launch(&after_redo, None, Some(undone_launch), None).is_some());

        // 4. The same by the turn a child ran in when it started the work: a workflow's agent in a
        //    turn its run went on in has a launch of an earlier turn, which stands.
        let child_work = |turn: &str| {
            let work = shells.unlisted_fixture(false);
            work.from_child.store(true, Ordering::Release);
            let _ = work.turn.set(turn.to_owned());
            work
        };
        let (of_turn, of_another) = (child_work("prompt_2"), child_work("prompt_1"));
        assert!(shells.add(&of_turn, None).is_some() && shells.add(&of_another, None).is_some());
        shells.kill_undone_turns(&["prompt_2".to_owned()]);
        assert!(of_turn.killed.load(Ordering::SeqCst), "the work of an undone turn ends");
        assert!(!of_another.killed.load(Ordering::SeqCst), "that of a turn that stands goes on");
        // What an agent that was still under way lists a moment after the undo is refused.
        let late = child_work("prompt_2");
        assert!(shells.add(&late, None).is_none() && late.killed.load(Ordering::SeqCst));
        shells.clear_undone_launches();
        assert!(shells.add(&child_work("prompt_2"), None).is_some(), "a redo lets the turn's work start again");
    }

    #[test]
    fn blocked_finish_file_work_does_not_block_start_stop_or_close() {
        let dir = tempfile::tempdir().unwrap();
        let cap_root = dir.path().join("cap");
        std::fs::create_dir_all(&cap_root).unwrap();
        let cx = Context::new(dir.path().to_path_buf());
        let (capture, _log_path) = Capture::fixture(&cx, &cap_root);
        let finishing = Arc::new(Background::new(
            "slow finish".into(),
            "call_slow",
            String::new(),
            Work::Gone { call: false, wait: None },
            Some(capture),
        ));
        let slow_id = cx.shells.add(&finishing, None).expect("register slow command");
        // Put bytes into the capture so `release(&[], true)` / `capture.push()` hits `budget::lock`.
        finishing.collect(b"partial output");

        // Hold the capture folder's quota lock on this thread so `finishing.finish()` blocks
        // inside its capture file work.
        let quota_guard = crate::tools::capture_budget::lock(&cap_root).unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let f_clone = finishing.clone();
        let s_weak = Arc::downgrade(&cx.shells);
        let finish_thread = std::thread::spawn(move || {
            let _ = entered_tx.send(());
            f_clone.finish(Ending::Exit(0), &s_weak);
        });
        entered_rx.recv().unwrap();
        // Wait until `finish()` has started and blocked on the quota lock.
        let wait_started = Instant::now() + Duration::from_secs(2);
        while !finishing.finishing.load(Ordering::Acquire) {
            assert!(Instant::now() < wait_started, "finish() did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(30));
        assert!(finishing.ending().is_none(), "finish() must still be blocked on file work");

        // 1. Start (registering a new command) completes immediately without waiting on `finishing`.
        let t0 = Instant::now();
        let fresh = cx.shells.unlisted_fixture(false);
        assert!(cx.shells.add(&fresh, None).is_some(), "start must not block on finishing file work");
        assert!(t0.elapsed() < Duration::from_millis(300), "start took {:?}", t0.elapsed());

        // 2. Stop (`pause_running`) completes immediately without waiting on `finishing`.
        let t1 = Instant::now();
        cx.shells.pause_running();
        assert!(t1.elapsed() < Duration::from_millis(300), "Stop (pause_running) took {:?}", t1.elapsed());

        // 3. Close (`begin_close` + `checkpoint_commands` + sealing) completes immediately without
        //    blocking on `finishing`'s capture lock or file lock, and prevents late writes after close.
        let t2 = Instant::now();
        cx.shells.begin_close();
        {
            let mut sealed = cx.shells.sealed.lock().unwrap();
            cx.shells.checkpoint_commands();
            *sealed = true;
        }
        assert!(t2.elapsed() < Duration::from_millis(300), "close took {:?}", t2.elapsed());

        // Release the quota lock: `finish()` completes cleanly without panicking or writing after close.
        drop(quota_guard);
        finish_thread.join().unwrap();
        assert!(finishing.ending().is_some(), "{slow_id} should settle once file work unblocks");
    }

    #[test]
    fn closing_while_capture_quota_is_busy_preserves_masked_output_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let cap_root = dir.path().join("cap");
        std::fs::create_dir_all(&cap_root).unwrap();
        let history_path = dir.path().join("session.jsonl");
        let secret_val = "sk-ant-secret-quota-test-99999";

        let mut cfg = crate::Config::new(
            crate::Format::Anthropic,
            "http://127.0.0.1:1",
            crate::Secret::new(secret_val),
            "sonnet",
        );
        cfg.cwd = dir.path().to_path_buf();
        cfg.system_prompt = "Test".into();
        cfg.claude_home = None;
        cfg.wake = true;

        let session = crate::Session::open_file("s1", cfg.clone(), &history_path, Arc::new(|| {})).unwrap();
        let cx = session.tools_context_for_test();
        let (capture, _log_path) = Capture::fixture(&cx, &cap_root);
        let cmd = Arc::new(Background::new(
            "quota blocked cmd".into(),
            "call_quota",
            String::new(),
            Work::Gone { call: false, wait: None },
            Some(capture),
        ));
        *cmd.hide.lock().unwrap() = cx.shells.keeps_out();
        let id = cx.shells.add(&cmd, None).expect("register cmd");

        // Push output containing a secret plus a tail shorter than the masking overlap (so the tail
        // stays held in `out.mask` until `finish()` flushes EOF), while `saved_preview` is still
        // empty. Then hold the capture quota lock before `finish()` runs so `finish()` blocks on
        // the quota lock while holding `cmd.capture`.
        cmd.collect(format!("OUTPUT_VISIBLE_MARKER {secret_val} TAIL_AFTER_SECRET\n").as_bytes());
        let quota_guard = crate::tools::capture_budget::lock(&cap_root).unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let cmd_w = cmd.clone();
        let weak_shells = Arc::downgrade(&cx.shells);
        let worker = std::thread::spawn(move || {
            let _ = started_tx.send(());
            cmd_w.finish(Ending::Exit(0), &weak_shells);
        });
        started_rx.recv().unwrap();
        // Wait until `finish()` has entered `capture.lock()` and blocked on `quota_guard`.
        let wait_locked = Instant::now() + Duration::from_secs(2);
        while cmd.capture.as_ref().unwrap().try_lock().is_ok() {
            assert!(Instant::now() < wait_locked, "worker did not block on capture quota lock");
            std::thread::sleep(Duration::from_millis(5));
        }

        // Close the session while the capture quota lock is still held.
        session.close();
        wait_closing(Duration::from_secs(5));
        drop(session);

        // Release the quota lock so the background worker thread can exit cleanly.
        drop(quota_guard);
        worker.join().unwrap();

        // Reopen the history file and read the command's output via BashOutput.
        let reopened = crate::Session::open_file("s1", cfg, &history_path, Arc::new(|| {})).unwrap();
        let reopened_cx = reopened.tools_context_for_test();
        let mut input = serde_json::Map::new();
        input.insert("bash_id".into(), serde_json::Value::String(id));
        let text = BashOutput::read(&reopened_cx, &input, "read1", &mut Scan::default())
            .expect("BashOutput on reopened session");
        assert!(
            text.contains("OUTPUT_VISIBLE_MARKER") && text.contains("TAIL_AFTER_SECRET"),
            "reopened command output must preserve text even when close happened while capture quota was busy: {text}"
        );
        assert!(!text.contains(secret_val), "reopened command output must keep secrets masked: {text}");
        reopened.close();
        wait_closing(Duration::from_secs(5));
    }

    /// Runs `command` with its process made and then held back until the result is there, and gives
    /// the result, how long it took and whether the command ran in the end.
    fn while_it_is_made(timeout_ms: u64, stop: bool) -> (Output, Duration, bool) {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let command = match cfg!(windows) {
            true => format!("Set-Content -Path '{}' -Value 'ran'", marker.display()),
            // It runs as soon as it is made here, so it must still be at it when it is ended.
            false => format!("sleep 3; touch '{}'", marker.display()),
        };
        let mut cx = Context::new(dir.path().to_path_buf());
        cx.capture_root = Some(Capture::prepare_test_root(&dir.path().join("cap")));
        let (made, is_made) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        bash::HOLD.set(Some(Arc::new(move || {
            let _ = made.send(());
            let _ = held.held().recv();
        })));
        let cancel = CancellationToken::new();
        let stopping = cancel.clone();
        let stopper = std::thread::spawn(move || {
            is_made.recv().unwrap();
            if stop {
                stopping.cancel();
            }
        });
        let input = json!({"command": command, "timeout": timeout_ms});
        let started = Instant::now();
        let result = crate::runtime::get().block_on(bash::run_in_step(
            &cx,
            "held",
            input.as_object().unwrap(),
            &[],
            None,
            Some(&cancel),
            &mut None,
        ));
        let took = started.elapsed();
        bash::HOLD.set(None);
        stopper.join().unwrap();
        // The process comes late: it must not run.
        drop(release);
        std::thread::sleep(Duration::from_millis(if cfg!(windows) { 1500 } else { 3500 }));
        (result, took, marker.exists())
    }

    /// The system can take long over making a process: Stop is heard meanwhile, and the process that
    /// comes later is ended without having run.
    #[test]
    fn stop_while_a_process_is_made_is_heard_and_the_late_process_does_not_run() {
        let (result, _, ran) = while_it_is_made(600_000, true);
        assert_eq!(result.unwrap_err(), "The command was stopped.");
        assert!(!ran, "a stopped command ran");
    }

    #[test]
    fn a_process_that_is_not_made_in_time_ends_the_call() {
        let (result, took, ran) = while_it_is_made(1_000, false);
        assert!(result.unwrap_err().contains("did not start the command within its time limit"));
        assert!(took >= Duration::from_secs(1) && !ran, "{took:?}");
    }

    #[test]
    fn stop_while_waiting_for_capture_lock_prevents_starting_command_foreground_and_background() {
        let dir = tempfile::tempdir().unwrap();
        let cap_root = Capture::prepare_test_root(&dir.path().join("cap"));

        let make_cmd = |marker: &std::path::Path| {
            if cfg!(windows) {
                format!("Set-Content -Path '{}' -Value 'ran'", marker.to_string_lossy().replace('\'', "''"))
            } else {
                format!("touch '{}'", marker.to_string_lossy().replace('\'', "'\\''"))
            }
        };

        // 1. Background command blocked on capture quota lock when Stop arrives.
        {
            let marker = dir.path().join("bg_ran");
            let mut cx = Context::new(dir.path().to_path_buf()).with_wake(true);
            cx.capture_root = Some(cap_root.clone());
            let cx = Arc::new(cx);
            let cancel = CancellationToken::new();

            let quota_guard = crate::tools::capture_budget::lock(&cap_root).unwrap();
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let cx_bg = cx.clone();
            let cancel_bg = cancel.clone();
            let cmd_text = make_cmd(&marker);
            let handle = std::thread::spawn(move || {
                let mut input = serde_json::Map::new();
                input.insert("command".into(), serde_json::Value::String(cmd_text));
                input.insert("run_in_background".into(), serde_json::Value::Bool(true));
                let _ = entered_tx.send(());
                crate::runtime::get().block_on(crate::tools::bash::run_in_step(
                    &cx_bg,
                    "bg_stop",
                    &input,
                    &[],
                    None,
                    Some(&cancel_bg),
                    &mut None,
                ))
            });
            entered_rx.recv().unwrap();
            std::thread::sleep(Duration::from_millis(80));
            assert!(!handle.is_finished(), "background spawn must block on the capture quota lock");
            // Press Stop while spawn is waiting for the capture quota lock.
            cancel.cancel();
            cx.shells.pause_running();
            drop(quota_guard);

            let res = handle.join().unwrap();
            std::thread::sleep(Duration::from_millis(200));
            assert!(res.is_err(), "background command must fail when stopped before spawn: {res:?}");
            assert!(!marker.exists(), "background command marker must NEVER appear after Stop");
        }

        // 2. Foreground command blocked on capture quota lock when Stop arrives.
        {
            let marker = dir.path().join("fg_ran");
            let mut cx = Context::new(dir.path().to_path_buf()).with_wake(true);
            cx.capture_root = Some(cap_root.clone());
            let cx = Arc::new(cx);
            let cancel = CancellationToken::new();

            let quota_guard = crate::tools::capture_budget::lock(&cap_root).unwrap();
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let cx_fg = cx.clone();
            let cancel_fg = cancel.clone();
            let cmd_text = make_cmd(&marker);
            let handle = std::thread::spawn(move || {
                let mut input = serde_json::Map::new();
                input.insert("command".into(), serde_json::Value::String(cmd_text));
                let _ = entered_tx.send(());
                crate::runtime::get().block_on(crate::tools::bash::run_in_step(
                    &cx_fg,
                    "fg_stop",
                    &input,
                    &[],
                    None,
                    Some(&cancel_fg),
                    &mut None,
                ))
            });
            entered_rx.recv().unwrap();
            std::thread::sleep(Duration::from_millis(80));
            assert!(!handle.is_finished(), "foreground spawn must block on the capture quota lock");
            // Press Stop while spawn is waiting for the capture quota lock.
            cancel.cancel();
            cx.shells.pause_running();
            drop(quota_guard);

            let res = handle.join().unwrap();
            std::thread::sleep(Duration::from_millis(200));
            assert!(res.is_err(), "foreground command must fail when stopped before spawn: {res:?}");
            assert!(!marker.exists(), "foreground command marker must NEVER appear after Stop");
        }
    }
}
