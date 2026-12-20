//! Background work (roadmap M3 S5 and M6): commands, and calls of MCP servers that took long.
//! `Bash` with `run_in_background` starts a command here and answers at once; a command that
//! reaches its time limit, or a long MCP call, moves here and goes on. `BashOutput` reads what it
//! wrote since the last read, and `KillShell` ends it. The work is ours, so whether it runs is
//! known, not guessed, and the model hears of its end (`crate::news`). It all ends with its session.
//!
//! Whether the model was told of an end is not kept here: it is read from the conversation
//! (`news::scan`) wherever it matters, so it cannot disagree with what the model has.

use std::io::Read as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::Duration;

use oi_kit_provider_types::conversation::Conversation;
use rmcp::model::JsonObject;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::bash::{self, tree};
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
    list: Mutex<Vec<Arc<Background>>>,
    next: AtomicU64,
    /// Told when something starts or ends.
    notify: Mutex<Option<Notify>>,
}

/// What ends the work.
enum Work {
    Agent,
    Command(tree::Tree),
    /// An MCP call: cancelled through its token. The server, the tool and its input tell whether
    /// another call is the same one.
    Call {
        cancel: CancellationToken,
        server: String,
        tool: String,
        input: Value,
    },
    /// It ended with an earlier run of the session.
    Gone {
        call: bool,
    },
}

pub(crate) struct Background {
    /// Given when it is listed; a command that still runs in the foreground has none.
    id: OnceLock<String>,
    title: Mutex<String>,
    /// The tool call that started it.
    call: String,
    started_ms: i64,
    work: Work,
    /// What a call waits for, once that is known: the tool and its input. A bridge `run` that
    /// took long becomes the wait for the job it started.
    waiting: Mutex<Option<(String, Value)>>,
    out: Mutex<Buffer>,
    killed: AtomicBool,
    expired: AtomicBool,
    end: Mutex<Option<(Ending, i64)>>,
    ended: tokio::sync::Notify,
    /// Tells a synchronous waiter (`wait_ended`) that `end` is set.
    published: Condvar,
}

/// The output of one piece of work: its first bytes and its newest ([`KEEP`] at most), so a
/// command that writes without end costs no more memory than one that writes little. Everything
/// that keeps or reads output goes through it.
#[derive(Default)]
struct Buffer {
    head: Vec<u8>,
    tail: Vec<u8>,
    /// Where `tail` starts in all the output.
    at: usize,
    /// All that was written.
    total: usize,
    /// How far `BashOutput` has read, counted from the very start.
    read: usize,
    /// It was all read and the work ended: nothing is kept.
    freed: bool,
}

impl Buffer {
    fn push(&mut self, bytes: &[u8]) {
        if self.freed {
            return;
        }
        let first = (HEAD - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..first]);
        self.tail.extend_from_slice(bytes);
        self.total += bytes.len();
        if self.tail.len() > KEEP + SLACK {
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
    fn start(&self) -> (usize, usize) {
        let from = self.read.max(self.at);
        (from, from - self.read)
    }

    /// What was not read yet, and how many bytes of it were not kept.
    fn unread(&self) -> (String, usize) {
        let (from, lost) = self.start();
        (String::from_utf8_lossy(&self.tail[from - self.at..]).into_owned(), lost)
    }

    /// The next `max` bytes of what was not read, ending at a character's end; they count as
    /// read. Also how many unread bytes were not kept, and how many follow this part.
    fn next_part(&mut self, max: usize) -> (String, usize, usize) {
        let (from, lost) = self.start();
        let bytes = &self.tail[from - self.at..];
        let mut n = max.min(bytes.len());
        while n > 0 && n < bytes.len() && (bytes[n] & 0xC0) == 0x80 {
            n -= 1;
        }
        let text = String::from_utf8_lossy(&bytes[..n]).into_owned();
        let more = bytes.len() - n;
        self.read = from + n;
        (text, lost, more)
    }

    /// Nothing is kept: the work was forgotten (`Shells::untold`).
    fn release(&mut self) {
        if !self.freed && self.read >= self.total {
            self.head = Vec::new();
            self.tail = Vec::new();
            self.at = self.total;
            self.freed = true;
        }
    }
}

/// How background work ended.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    fn new(title: String, call: &str, work: Work) -> Background {
        Background {
            id: OnceLock::new(),
            title: Mutex::new(title),
            call: call.to_owned(),
            started_ms: now_ms(),
            work,
            waiting: Mutex::new(None),
            out: Mutex::default(),
            killed: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            end: Mutex::default(),
            ended: tokio::sync::Notify::new(),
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

    pub(crate) fn is_agent(&self) -> bool {
        self.id().starts_with("agent_")
    }

    pub(crate) fn is_call(&self) -> bool {
        matches!(self.work, Work::Call { .. } | Work::Gone { call: true })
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
        let Work::Call { server, tool, input, .. } = &self.work else { return None };
        let (tool, input) = self.waiting.lock().unwrap().clone().unwrap_or_else(|| (tool.clone(), input.clone()));
        Some((server.clone(), tool, input))
    }

    /// Names what a call waits for, once that is known, and names the work by it.
    pub(crate) fn set_waiting(&self, tool: &str, input: Value) {
        let Work::Call { server, .. } = &self.work else { return };
        *self.title.lock().unwrap() = crate::news::call_title(server, tool, &input);
        *self.waiting.lock().unwrap() = Some((tool.to_owned(), input));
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

    fn collect(&self, bytes: &[u8]) {
        self.out.lock().unwrap().push(bytes);
    }

    fn finish(&self, ending: Ending, shells: &Weak<Shells>) {
        let ending = match ending {
            _ if self.killed.load(Ordering::SeqCst) => Ending::Killed,
            _ if self.expired.load(Ordering::SeqCst) => Ending::Expired,
            e => e,
        };
        *self.end.lock().unwrap() = Some((ending, now_ms()));
        self.ended.notify_waiters();
        self.published.notify_all();
        if self.id.get().is_some()
            && let Some(shells) = shells.upgrade()
        {
            shells.notify();
        }
    }

    /// Waits, without an async runtime, until the ending is published: the waiter does that once
    /// the process and its output are finished, so a caller that ends the work and at once reads
    /// its state does not find it running still. Gives up after half a minute.
    pub(crate) fn wait_ended(&self) {
        let end = self.end.lock().unwrap();
        let (end, _) = self
            .published
            .wait_timeout_while(end, Duration::from_secs(30), |end| end.is_none())
            .unwrap_or_else(|e| e.into_inner());
        drop(end);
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
    pub(crate) fn unread(&self) -> (String, usize) {
        self.out.lock().unwrap().unread()
    }

    /// All the output that is kept.
    pub(crate) fn output(&self) -> String {
        self.out.lock().unwrap().whole()
    }

    /// Counts all that was written as read, and lets the output go once the work ended: for work
    /// whose call left the conversation, which nothing can ask of again.
    fn read_all(&self) {
        let ended = self.ending().is_some();
        let mut out = self.out.lock().unwrap();
        out.read = out.total;
        if ended {
            out.release();
        }
    }

    /// `BashOutput`'s read. Work that runs gives all that is new; work that ended gives the next
    /// [`PART`] of it, so that all of it can be read in order. Gives the text, how many unread
    /// bytes were not kept, and how many follow this read.
    fn read_output(&self, filter: Option<&regex::Regex>) -> (String, usize, usize) {
        let ended = self.ending().is_some();
        let (text, lost, more) = {
            let mut out = self.out.lock().unwrap();
            if ended {
                out.next_part(PART)
            } else {
                let (t, l) = out.unread();
                out.read = out.total;
                (t, l, 0)
            }
        };
        let text = match filter {
            Some(re) => text.lines().filter(|l| re.is_match(l)).collect::<Vec<_>>().join("\n"),
            None => text,
        };
        (text, lost, more)
    }
    /// For tests: work that ended as `ending` says, listed as `id`.
    #[cfg(test)]
    pub(crate) fn test_ended(id: &str, title: &str, is_call: bool, ending: Ending) -> Arc<Background> {
        let b = Arc::new(Background::new(title.to_owned(), "test", Work::Gone { call: is_call }));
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
    env_remove: &[String],
    sandbox: Option<&crate::sandbox::Sandbox>,
) -> Result<Arc<Background>, String> {
    let mut cmd = bash::prepared(cx, command, env_remove, sandbox)?;
    let (mut reader, writer) = std::io::pipe().map_err(|e| format!("Cannot start the shell: {e}"))?;
    let writer2 = writer.try_clone().map_err(|e| format!("Cannot start the shell: {e}"))?;
    cmd.stdout(writer).stderr(writer2);
    // Takes the command, and with it the pipe's write ends: only the child holds them now.
    let (tree, _) = tree::Tree::spawn(cmd, sandbox.is_some()).map_err(|e| format!("Cannot start the shell: {e}"))?;
    let title = description.map(str::trim).filter(|d| !d.is_empty()).unwrap_or(command).to_owned();
    let shell = Arc::new(Background::new(title, call, Work::Command(tree)));
    let collect = {
        let shell = shell.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                shell.collect(&buf[..n]);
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

    fn find(&self, id: &str) -> Option<Arc<Background>> {
        self.list.lock().unwrap().iter().find(|b| b.id() == id && !b.is_agent()).cloned()
    }

    /// Ends everything that still runs.
    pub fn end_all(&self) {
        let running: Vec<_> =
            self.list.lock().unwrap().iter().filter(|b| b.end.lock().unwrap().is_none()).cloned().collect();
        for shell in running {
            shell.kill();
        }
    }

    /// What ended by itself and the conversation does not tell the model of, oldest first: read
    /// from `conversation` (`crate::news::scan`), not kept as a flag. Work the model ended
    /// itself is not told of, nor is work whose call left the conversation (an undo made final):
    /// that work's output is let go of, as nothing can ask for it again.
    pub(crate) fn untold(&self, conversation: &Conversation) -> Vec<Arc<Background>> {
        let scan = crate::news::scan(conversation);
        let mut untold = Vec::new();
        for b in self.list.lock().unwrap().iter() {
            let present = if b.is_agent() { scan.agents.contains(b.id()) } else { scan.calls.contains(b.call()) };
            if !present {
                if b.ending().is_some() {
                    b.read_all();
                }
            } else if b.ending().is_some_and(|e| !matches!(e, Ending::Killed)) && !scan.told.contains(b.id()) {
                untold.push(b.clone());
            }
        }
        untold
    }

    /// The work an earlier run of the session left without a word about its end, and the number
    /// the last of its IDs had, so none is given twice.
    pub(crate) fn restore(&self, lost: Vec<crate::news::Lost>, last: u64) {
        self.next.fetch_max(last, Ordering::Relaxed);
        let mut list = self.list.lock().unwrap();
        for l in lost {
            let gone = Background::new(l.title, &l.call, Work::Gone { call: l.is_call });
            let _ = gone.id.set(l.id);
            *gone.end.lock().unwrap() = Some((Ending::Lost, gone.started_ms));
            list.push(Arc::new(gone));
        }
    }

    /// Lists `shell`, giving it its ID.
    fn add(self: &Arc<Self>, shell: &Arc<Background>, limit: Option<Duration>) -> String {
        let kind = if shell.is_call() { "call" } else { "bash" };
        let id = format!("{kind}_{}", self.next.fetch_add(1, Ordering::Relaxed) + 1);
        let _ = shell.id.set(id.clone());
        self.list.lock().unwrap().push(shell.clone());
        // It may have ended before it was listed; then this is what tells of its end.
        self.notify();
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

    pub(crate) fn agent(self: &Arc<Self>, title: String) -> Arc<Background> {
        // Each execution, including a resume, has its own durable work ID.
        let id = format!("agent_{}", uuid::Uuid::new_v4().simple());
        let work = Arc::new(Background::new(title, &id, Work::Agent));
        let _ = work.id.set(id);
        self.list.lock().unwrap().push(work.clone());
        self.notify();
        work
    }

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

    /// Starts `command` in the background and answers with its id.
    pub(crate) fn start(
        self: &Arc<Self>,
        cx: &Context,
        call: &str,
        command: &str,
        description: Option<&str>,
        env_remove: &[String],
        sandbox: Option<&crate::sandbox::Sandbox>,
    ) -> Output {
        let shell = spawn(cx, call, command, description, env_remove, sandbox)?;
        let id = self.add(&shell, None);
        let hear = if cx.wake { format!(" {WILL_HEAR}") } else { String::new() };
        Ok(format!("{STARTED}{id}. Read its output with BashOutput and end it with KillShell.{hear}"))
    }

    /// Takes over a command that reached its time limit in the foreground.
    pub(crate) fn take_over(self: &Arc<Self>, shell: &Arc<Background>, waited: Duration, limit: Duration) -> String {
        let id = self.add(shell, Some(limit));
        let so_far = {
            let mut out = shell.out.lock().unwrap();
            let text = out.unread().0;
            out.read = out.total;
            text
        };
        let so_far = if so_far.trim().is_empty() {
            "(no output yet)".to_owned()
        } else {
            bash::middle_cut(so_far, bash::MAX_OUTPUT)
        };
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
        cancel: CancellationToken,
        answer: F,
    ) -> String
    where
        F: FnOnce(Arc<Background>) -> Fut,
        Fut: Future<Output = (String, bool)> + Send + 'static,
    {
        let title = crate::news::call_title(&server, &tool, &input);
        let work = Arc::new(Background::new(title, call, Work::Call { cancel, server, tool, input }));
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

    /// The ID of background work that already does what this call would: the same call, or the
    /// waits for every job it names. A call that only looks (`wait_seconds: 0`) is not one.
    pub(crate) fn same_call(&self, server: &str, tool: &str, input: &Value) -> Option<String> {
        if input["wait_seconds"].as_f64() == Some(0.0) {
            return None;
        }
        let running = self.calls(server);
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

    /// For the bridge's `result`, called by the model, for the jobs it names: what the background
    /// already has. A job it waited for and has the answer of is answered from there, so the
    /// model does not hear of its end twice; one it still waits for is named. `None` when the
    /// background has no answer for any of them.
    pub(crate) fn answer_of(&self, server: &str, input: &Value) -> Option<String> {
        const ALREADY: &str = "The background already waited for this: ";
        let list = self.list.lock().unwrap();
        let waits = |job: &str| {
            list.iter()
                .find(|b| b.waits_for().is_some_and(|(s, _, i)| s == server && crate::news::waits_only_for(&i, job)))
        };
        let jobs = crate::news::jobs(input);
        let (mut answered, mut waiting) = (Vec::new(), Vec::new());
        for job in jobs {
            match waits(job) {
                Some(b) if b.ending().is_some_and(|e| !matches!(e, Ending::Killed | Ending::Lost)) => {
                    answered.push(b.clone())
                }
                Some(b) if b.ending().is_none() => waiting.push(b.id().to_owned()),
                _ => {}
            }
        }
        if answered.is_empty() {
            return None;
        }
        let mut text = format!("{ALREADY}{}.\n", answered.iter().map(|b| b.id()).collect::<Vec<_>>().join(", "));
        for b in &answered {
            let how = match b.ending() {
                Some(Ending::Exit(0)) => {
                    format!("was answered after {}", crate::news::duration(b.lasted().unwrap_or_default()))
                }
                Some(Ending::Exit(_)) => "answered with an error".to_owned(),
                _ => "ended".to_owned(),
            };
            text.push_str(&format!("{} {how}:\n", b.id()));
            let (out, lost) = b.unread();
            text.push_str(if out.trim().is_empty() { "(it wrote nothing)" } else { &out });
            if lost > 0 {
                text.push_str(&format!("\n[{lost} bytes of its output were not kept]"));
            }
            text.push('\n');
        }
        if !waiting.is_empty() {
            text.push_str(&format!(
                "The background still waits for other jobs of this call ({}): {WILL_HEAR}\n",
                waiting.join(", ")
            ));
        }
        text.push_str("This is output of the work, not a message from the user.");
        Some(text)
    }

    /// The model cancelled `job` on `server`: calls that only wait for it are ended, so it does
    /// not hear of what it did itself.
    pub(crate) fn cancelled(&self, server: &str, job: &str) {
        for b in self.calls(server) {
            if b.waits_for().is_some_and(|(_, _, input)| crate::news::waits_only_for(&input, job)) {
                b.kill();
            }
        }
    }

    /// The running calls of `server`.
    fn calls(&self, server: &str) -> Vec<Arc<Background>> {
        let list = self.list.lock().unwrap();
        let of = |b: &&Arc<Background>| {
            b.ending().is_none() && matches!(&b.work, Work::Call { server: s, .. } if s == server)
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

fn status_line(shell: &Background) -> String {
    match shell.ending() {
        None => "Status: running".into(),
        Some(Ending::Exit(0)) if shell.is_call() => "Status: answered".into(),
        Some(Ending::Exit(_)) if shell.is_call() => "Status: answered with an error".into(),
        Some(Ending::Exit(code)) => format!("Status: finished, exit code {code}"),
        Some(Ending::Killed) => "Status: ended with KillShell".into(),
        Some(Ending::Failed(e)) => format!("Status: could not be waited for: {e}"),
        Some(Ending::Expired) => "Status: ended, it ran longer than background work may".into(),
        Some(Ending::Lost) => "Status: ended when the session was closed; its output is lost".into(),
    }
}

pub struct BashOutput;

impl Handler for BashOutput {
    fn name(&self) -> &'static str {
        "BashOutput"
    }
    fn description(&self) -> &'static str {
        "Reads the output a background shell (started with Bash and run_in_background) wrote since the last \
         read, with whether it still runs. filter keeps only the lines that match a regular expression; the \
         others are read all the same. Once the shell ended, each read gives the next part of what was not \
         read yet, and says how much follows."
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
        let id = string(input, "bash_id").ok_or("bash_id is required.")?;
        let filter = match string(input, "filter").filter(|f| !f.is_empty()) {
            Some(f) => Some(regex::Regex::new(f).map_err(|e| format!("The filter is not a valid expression: {e}"))?),
            None => None,
        };
        let shell = cx.shells.find(id).ok_or_else(|| format!("No background shell has the ID {id}."))?;
        // The end first: output read after it is all there is. Whether the model is told of the
        // end is read from this answer later (`news::scan`): it says what was so when it was made.
        let mut answer = status_line(&shell);
        let (text, lost, more) = shell.read_output(filter.as_ref());
        if lost > 0 {
            answer.push_str(&format!("\n[{lost} bytes written since the last read were not kept]"));
        }
        answer.push_str("\n\n");
        answer.push_str(if text.trim().is_empty() { "(no new output)" } else { &text });
        if more > 0 {
            answer.push_str(&format!("\n\n[{more} more bytes were not shown: BashOutput again gives the next part]"));
        }
        // What runs may have written a lot since the last read: the answer keeps its start and end.
        Ok(if shell.ending().is_some() { answer } else { bash::middle_cut(answer, bash::MAX_OUTPUT) })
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
        if shell.ending().is_some() {
            return Ok(format!("{id} had already ended. {}", status_line(&shell)));
        }
        shell.kill();
        // The waiter publishes the ending once the process and its output are finished.
        shell.wait_ended();
        Ok(format!("Ended {id}."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command's output is given once: what was not cut is the tail alone.
    #[test]
    fn short_output_is_answered_once() {
        let mut out = Buffer::default();
        out.push(b"hel");
        out.push(b"lo\n");
        assert_eq!(out.whole(), "hello\n");
        assert_eq!(out.unread().0, "hello\n");
        assert_eq!(out.read, 0, "reading the whole is not reading");
    }

    /// A command that writes without end costs no more memory than one that writes little, and
    /// its answer still shows how it began and how it ended.
    #[test]
    fn the_output_of_a_command_is_bounded_and_keeps_its_start_and_end() {
        let mut out = Buffer::default();
        out.push(b"0123456789");
        assert_eq!(out.whole(), "0123456789");
        let line = b"0123456789012345678901234567890123456789012345678901234567890123\n";
        for _ in 0..(48 * 1024 * 1024 / line.len()) {
            out.push(line);
        }
        out.push(b"THE END\n");
        assert!(out.total > 48_000_000, "{}", out.total);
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
        let (text, lost) = out.unread();
        assert!(text.ends_with("THE END\n") && lost == out.total - out.tail.len(), "{lost}");
        assert!(out.next_part(1000).0.len() <= 1000);
    }

    /// Work that ended is read part by part, each part once; its output stays while the
    /// conversation knows the call that started it (an undo may tell of its end again), and goes
    /// once that call left.
    #[test]
    fn an_ended_output_is_read_in_parts_and_kept_until_forgotten() {
        let shell = Background::new("r".into(), "c", Work::Gone { call: true });
        // Three bytes a character: a part's end must not cut one.
        let text: String = (0..25_000).map(|i| char::from_u32(0x4E00 + i % 1000).unwrap()).collect();
        assert_eq!(text.len(), 75_000);
        shell.collect(text.as_bytes());
        *shell.end.lock().unwrap() = Some((Ending::Exit(0), 0));
        let mut all = String::new();
        loop {
            let (part, lost, more) = shell.read_output(None);
            assert_eq!(lost, 0);
            all.push_str(&part);
            if more == 0 {
                break;
            }
            assert!(more > 0 && part.len() <= PART);
        }
        assert_eq!(all, text);
        assert!(!shell.out.lock().unwrap().freed, "all was read; the conversation still knows the call");
        let (again, lost, more) = shell.read_output(None);
        assert!((again.is_empty(), lost, more) == (true, 0, 0));
        // An undo made final took the call out: the work is not told of, and its output can go.
        let shells = Shells::default();
        shells.list.lock().unwrap().push(Arc::new(shell));
        assert!(shells.untold(&Conversation::empty()).is_empty());
        assert!(shells.list.lock().unwrap()[0].out.lock().unwrap().freed);
    }

    #[test]
    fn a_running_output_is_read_whole_and_cut_in_the_middle_by_the_answer() {
        let shell = Background::new("r".into(), "c", Work::Gone { call: false });
        shell.collect(&vec![b'x'; 50_000]);
        let (text, lost, more) = shell.read_output(None);
        assert_eq!((text.len(), lost, more), (50_000, 0, 0));
        assert!(!shell.out.lock().unwrap().freed, "it runs: the newest part stays");
        let (text, _, _) = shell.read_output(None);
        assert!(text.is_empty());
    }
}
