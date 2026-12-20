//! Background work (roadmap M3 S5 and M6): commands, and calls of MCP servers that took long.
//! `Bash` with `run_in_background` starts a command here and answers at once; a command that
//! reaches its time limit, or a long MCP call, moves here and goes on. `BashOutput` reads what it
//! wrote since the last read, and `KillShell` ends it. The work is ours, so whether it runs is
//! known, not guessed, and the model hears of its end (`crate::news`). It all ends with its session.

use std::io::Read as _;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::Duration;

use rmcp::model::JsonObject;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::bash::{self, tree};
use super::capture::Capture;
use super::{Context, Handler, Output, string};

/// How much of the output of listed work is kept: the newest part.
const KEEP: usize = 1024 * 1024;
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
    title: String,
    /// The tool call that started it.
    call: String,
    started_ms: i64,
    work: Work,
    out: Mutex<Buffer>,
    capture: Option<Mutex<Capture>>,
    killed: AtomicBool,
    expired: AtomicBool,
    /// The model knows how it ended.
    told: AtomicBool,
    end: Mutex<Option<(Ending, i64)>>,
    ended: tokio::sync::Notify,
    settled: Condvar,
}

/// The output of one piece of work. Everything that keeps or reads output goes through it.
#[derive(Default)]
struct Buffer {
    bytes: Vec<u8>,
    /// Bytes dropped from the front to keep `KEEP`.
    dropped: usize,
    /// How far `BashOutput` has read, counted from the very start.
    read: usize,
}

impl Buffer {
    fn push(&mut self, bytes: &[u8], keep: usize) {
        self.bytes.extend_from_slice(bytes);
        let over = self.bytes.len().saturating_sub(keep);
        self.bytes.drain(..over);
        self.dropped += over;
    }

    /// What was not read yet, and how many bytes of it were not kept.
    fn unread(&self) -> (String, usize) {
        let from = self.read.saturating_sub(self.dropped).min(self.bytes.len());
        (String::from_utf8_lossy(&self.bytes[from..]).into_owned(), self.dropped.saturating_sub(self.read))
    }

    fn mark_read(&mut self) {
        self.read = self.dropped + self.bytes.len();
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
    fn new(title: String, call: &str, work: Work, capture: Option<Capture>) -> Background {
        Background {
            id: OnceLock::new(),
            title,
            call: call.to_owned(),
            started_ms: now_ms(),
            work,
            out: Mutex::default(),
            capture: capture.map(Mutex::new),
            killed: AtomicBool::new(false),
            expired: AtomicBool::new(false),
            told: AtomicBool::new(false),
            end: Mutex::default(),
            ended: tokio::sync::Notify::new(),
            settled: Condvar::new(),
        }
    }

    pub(crate) fn id(&self) -> &str {
        self.id.get().map_or("", String::as_str)
    }

    pub(crate) fn title(&self) -> &str {
        &self.title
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

    /// The output `BashOutput` has not given yet.
    pub(crate) fn unread(&self) -> String {
        self.capture
            .as_ref()
            .map_or_else(|| self.out.lock().unwrap().unread().0, |c| c.lock().unwrap().preview(true, false, None))
    }

    pub(crate) fn output(&self) -> String {
        self.capture.as_ref().map_or_else(String::new, |c| c.lock().unwrap().preview(false, false, None))
    }

    pub(crate) fn set_told(&self, told: bool) {
        self.told.store(told, Ordering::SeqCst);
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
            Work::Gone { .. } => {}
        }
    }

    fn collect(&self, bytes: &[u8]) {
        if let Some(capture) = &self.capture {
            capture.lock().unwrap().push(bytes);
        } else {
            self.out.lock().unwrap().push(bytes, KEEP);
        }
    }

    fn finish(&self, ending: Ending, shells: &Weak<Shells>) {
        let ending = match ending {
            _ if self.killed.load(Ordering::SeqCst) => Ending::Killed,
            _ if self.expired.load(Ordering::SeqCst) => Ending::Expired,
            e => e,
        };
        if let Some(capture) = &self.capture {
            capture.lock().unwrap().finish();
        }
        *self.end.lock().unwrap() = Some((ending, now_ms()));
        self.ended.notify_waiters();
        self.settled.notify_all();
        if self.id.get().is_some()
            && let Some(shells) = shells.upgrade()
        {
            shells.notify();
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
}

/// Starts `command`, not listed yet. `call` is the tool call's id.
pub(crate) fn spawn(
    cx: &Context,
    call: &str,
    command: &str,
    description: Option<&str>,
    mut cmd: Command,
) -> Result<Arc<Background>, String> {
    let capture = Capture::new(cx).map_err(|e| format!("Cannot save command output: {e}"))?;
    let (mut reader, writer) = std::io::pipe().map_err(|e| format!("Cannot start the shell: {e}"))?;
    let writer2 = writer.try_clone().map_err(|e| format!("Cannot start the shell: {e}"))?;
    cmd.stdout(writer).stderr(writer2);
    // Takes the command, and with it the pipe's write ends: only the child holds them now.
    let (tree, _) = tree::Tree::spawn(cmd).map_err(|e| format!("Cannot start the shell: {e}"))?;
    let title = description.map(str::trim).filter(|d| !d.is_empty()).unwrap_or(command).to_owned();
    let shell = Arc::new(Background::new(title, call, Work::Command(tree), Some(capture)));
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
            .map(|b| ShellInfo {
                id: b.id().to_owned(),
                title: b.title.clone(),
                is_call: b.is_call(),
                started_ms: b.started_ms,
                ended: b.end.lock().unwrap().clone(),
            })
            .collect()
    }

    fn find(&self, id: &str) -> Option<Arc<Background>> {
        self.list.lock().unwrap().iter().find(|b| b.id() == id).cloned()
    }

    /// Ends everything that still runs.
    pub fn end_all(&self) {
        let running: Vec<_> =
            self.list.lock().unwrap().iter().filter(|b| b.end.lock().unwrap().is_none()).cloned().collect();
        for shell in running {
            shell.kill();
        }
    }

    /// What ended by itself and the model has not heard of, oldest first.
    pub(crate) fn untold(&self) -> Vec<Arc<Background>> {
        let list = self.list.lock().unwrap();
        let untold = |b: &&Arc<Background>| {
            !b.told.load(Ordering::SeqCst) && b.ending().is_some_and(|e| !matches!(e, Ending::Killed))
        };
        list.iter().filter(untold).cloned().collect()
    }

    /// Work whose call left the conversation (an undo made final) is not told of.
    pub(crate) fn forget_unless(&self, in_conversation: impl Fn(&str) -> bool) {
        for b in self.list.lock().unwrap().iter().filter(|b| !in_conversation(&b.call)) {
            b.set_told(true);
        }
    }

    /// The work an earlier run of the session left without a word about its end, and the number
    /// the last of its IDs had, so none is given twice.
    pub(crate) fn restore(&self, lost: Vec<crate::news::Lost>, last: u64) {
        self.next.fetch_max(last, Ordering::Relaxed);
        let mut list = self.list.lock().unwrap();
        for l in lost {
            let gone = Background::new(l.title, &l.call, Work::Gone { call: l.is_call }, None);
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

    /// Starts `command` in the background and answers with its id.
    pub(crate) fn start(
        self: &Arc<Self>,
        cx: &Context,
        call: &str,
        command: &str,
        description: Option<&str>,
        cmd: Command,
    ) -> Output {
        let shell = spawn(cx, call, command, description, cmd)?;
        let id = self.add(&shell, None);
        let hear = if cx.wake { format!(" {WILL_HEAR}") } else { String::new() };
        Ok(format!("{STARTED}{id}. Read its output with BashOutput and end it with KillShell.{hear}"))
    }

    /// Takes over a command that reached its time limit in the foreground.
    pub(crate) fn take_over(self: &Arc<Self>, shell: &Arc<Background>, waited: Duration, limit: Duration) -> String {
        let id = self.add(shell, Some(limit));
        let so_far =
            shell.capture.as_ref().expect("a moved shell has capture").lock().unwrap().preview(true, true, None);
        let so_far = if so_far.trim().is_empty() { "(no output yet)".to_owned() } else { so_far };
        format!(
            "{so_far}\n\nThe command did not finish in {} seconds and {MOVED}{id}. It goes on there: do not start it \
             again. {WILL_HEAR} BashOutput reads what it writes, KillShell ends it, and it is ended after {}.",
            waited.as_secs(),
            crate::news::duration(limit)
        )
    }

    /// Lists a call of an MCP server that goes on in the background, and gives its ID; `answer`
    /// gives its text and whether that is an error.
    pub(crate) fn add_call(
        self: &Arc<Self>,
        call: &str,
        (server, tool, input): (String, String, Value),
        cancel: CancellationToken,
        answer: impl Future<Output = (String, bool)> + Send + 'static,
    ) -> String {
        let title = crate::news::call_title(&server, &tool, &input);
        let work = Arc::new(Background::new(title, call, Work::Call { cancel, server, tool, input }, None));
        let id = self.add(&work, Some(CALL_MOVED_LIMIT));
        let shells = Arc::downgrade(self);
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
        let of_tool = || {
            running.iter().filter_map(|b| match &b.work {
                Work::Call { tool: t, input, .. } if t == tool => Some((b.id(), input)),
                _ => None,
            })
        };
        if let Some((id, _)) = of_tool().find(|(_, i)| *i == input) {
            return Some(id.to_owned());
        }
        let jobs = crate::news::jobs(input);
        let ids: Option<Vec<&str>> =
            jobs.iter().map(|j| of_tool().find(|(_, i)| crate::news::waits_only_for(i, j)).map(|(id, _)| id)).collect();
        ids.filter(|ids| !ids.is_empty()).map(|ids| ids.join(", "))
    }

    /// The model cancelled `job` on `server`: calls that only wait for it are ended, so it does
    /// not hear of what it did itself.
    pub(crate) fn cancelled(&self, server: &str, job: &str) {
        for b in self.calls(server) {
            if let Work::Call { input, .. } = &b.work
                && crate::news::waits_only_for(input, job)
            {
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
         others are read all the same. On long output a filter searches the latest 1 MiB and the full file is linked."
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
        // The end first: output read after it is all there is.
        let mut answer = status_line(&shell);
        if shell.ending().is_some() {
            shell.set_told(true);
        }
        if let Some(capture) = &shell.capture {
            let text = capture.lock().unwrap().preview(true, true, filter.as_ref());
            let text = if !text.trim().is_empty() {
                &text
            } else if matches!(shell.ending(), Some(Ending::Exit(code)) if code != 0) {
                bash::NO_INPUT
            } else {
                "(no new output)"
            };
            return Ok(format!("{answer}\n\n{text}"));
        }
        let (text, lost) = {
            let mut out = shell.out.lock().unwrap();
            let unread = out.unread();
            out.mark_read();
            unread
        };
        let text = match &filter {
            Some(re) => text.lines().filter(|l| re.is_match(l)).collect::<Vec<_>>().join("\n"),
            None => text,
        };
        if lost > 0 {
            answer.push_str(&format!("\n[{lost} bytes written since the last read were not kept]"));
        }
        answer.push_str("\n\n");
        answer.push_str(if text.trim().is_empty() { "(no new output)" } else { &text });
        Ok(bash::middle_cut(answer, bash::MAX_OUTPUT))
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
            shell.set_told(true);
            return Ok(format!("{id} had already ended. {}", status_line(&shell)));
        }
        shell.kill();
        if !shell.is_call() {
            // The shell waiter publishes its ending after the process and output are finished.
            drop(shell.settled.wait_while(shell.end.lock().unwrap(), |end| end.is_none()).unwrap());
        }
        Ok(format!("Ended {id}."))
    }
}
