//! The stream process: three pipes, a reader thread, a writer thread, stderr kept in a ring, and a
//! job object that lists what the process started (docs/JSON-MODE.md, "The child"). The window
//! thread never blocks on a pipe: it sends through a queue and drains what the reader parsed.

use crate::wire::{Incoming, Outgoing, encode, parse};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A line longer than this is skipped to its end and reported as malformed (a `Write` request
/// holds the whole file).
pub const LINE_CAP: usize = 64 * 1024 * 1024;
/// stderr is kept up to this much, the newest part, and shown only when the process ends badly.
pub const STDERR_RING: usize = 64 * 1024;
/// How much of a line over [`LINE_CAP`] is kept at each end to find whose request it was.
const TOO_LARGE_KEPT: usize = 64 * 1024;
/// The reader's line buffer is given back past this after a long line (a `Write` request's).
const BUFFER_KEPT: usize = 1024 * 1024;

/// What a tab holds: [`Child`] for a real process, [`crate::fake::Fake`] in tests.
pub trait Link: Send {
    /// Queues a line for the process. Never blocks.
    fn send(&self, out: Outgoing);
    /// Every line read since the last call, oldest first.
    fn drain(&self) -> Vec<Incoming>;
    /// [`Link::drain`] with each line's size in bytes, for the protocol log.
    fn drain_sized(&self) -> Vec<(Incoming, usize)> {
        self.drain().into_iter().map(|l| (l, 0)).collect()
    }
    /// Lines (or the end of the stream) arrived since the last [`Link::drain`]: one atomic read,
    /// so the window can skip a tab with nothing new without touching its state.
    fn has_news(&self) -> bool;
    fn pid(&self) -> Option<u32>;
    fn running(&self) -> bool;
    /// The exit code once the process is gone (`None` while it runs, or when it had none).
    fn exit_code(&self) -> Option<i32>;
    /// Closes stdin: Claude Code finishes what is in flight and exits.
    fn leave(&self);
    /// Ends Claude Code, then what it started that has no window (never a program with one).
    /// Never blocks: what takes time runs on a thread of its own ([`ending`]).
    fn kill(&self);
    /// [`Link::kill`], returning only once it is done (for a thread that ends a tab).
    fn kill_and_wait(&self) {
        self.kill();
    }
    /// The newest part of stderr.
    fn stderr(&self) -> String;
    /// The reader reached the end of stdout and handed over every line before it: once the
    /// process is gone, a drain after this saw all it wrote.
    fn closed(&self) -> bool {
        true
    }
    /// When the process last wrote any line, a quiet one too (a keep-alive is dropped in the
    /// reader, never handed over, but shows the process is alive).
    fn heard(&self) -> Option<std::time::Instant> {
        None
    }
}

/// How to start the process: the app's launch, already resolved to the native `claude.exe`.
#[derive(Debug, Clone, Default)]
pub struct Spawn {
    pub program: PathBuf,
    /// Optional platform-pinned executable path (e.g. `/proc/self/fd/<n>` on Linux) to exec
    /// while preserving `program` as `argv[0]`.
    pub exec_program: Option<PathBuf>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<OsString>,
}

/// Called (from the reader thread) when a line arrived that can change what is shown. Wakes are
/// coalesced: one pending at a time until the host drains.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

struct Shared {
    lines: Mutex<Vec<(Incoming, usize)>>,
    wake_pending: AtomicBool,
    stdout_closed: AtomicBool,
    stderr: Mutex<VecDeque<u8>>,
    /// When the last line of any kind was read.
    heard: Mutex<Option<std::time::Instant>>,
}

pub struct Child {
    process: Mutex<std::process::Child>,
    pid: u32,
    writer: Mutex<Option<Sender<Outgoing>>>,
    shared: Arc<Shared>,
    exit: Mutex<Option<Option<i32>>>,
    #[cfg(windows)]
    job: Arc<job::Job>,
}

impl Child {
    /// Starts the process with `CREATE_NO_WINDOW`, inside a job object without kill-on-close.
    pub fn spawn(spawn: &Spawn, wake: Wake) -> std::io::Result<Child> {
        let mut command = Command::new(spawn.exec_program.as_deref().unwrap_or(&spawn.program));
        #[cfg(unix)]
        if spawn.exec_program.is_some() {
            std::os::unix::process::CommandExt::arg0(&mut command, &spawn.program);
        }
        command.args(&spawn.args);
        if let Some(cwd) = &spawn.cwd {
            command.current_dir(cwd);
        }
        for name in &spawn.env_remove {
            command.env_remove(name);
        }
        for (k, v) in &spawn.env {
            command.env(k, v);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        // A process group of its own, which what it starts joins: the job object's part here.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut process = command.spawn()?;
        #[cfg(windows)]
        let job = Arc::new(job::Job::new(&process));
        let pid = process.id();
        let stdin = process.stdin.take().expect("piped");
        let stdout = process.stdout.take().expect("piped");
        let stderr = process.stderr.take().expect("piped");
        let shared = Arc::new(Shared {
            lines: Mutex::new(Vec::new()),
            wake_pending: AtomicBool::new(false),
            stdout_closed: AtomicBool::new(false),
            stderr: Mutex::new(VecDeque::new()),
            heard: Mutex::new(None),
        });
        let reader_shared = shared.clone();
        let reader_wake = wake.clone();
        std::thread::Builder::new()
            .name("claude stream reader".into())
            .spawn(move || read_lines(stdout, &reader_shared, &reader_wake))?;
        let err_shared = shared.clone();
        std::thread::Builder::new()
            .name("claude stream stderr".into())
            .spawn(move || read_stderr(stderr, &err_shared))?;
        // The end of the process is news by itself: its stdout can close before it is gone (the
        // wake then finds it running), or stay open in a program it started (no end of stream at
        // all), and a tab at rest looks at nothing by itself (review, 2026-12-03).
        #[cfg(windows)]
        if let Some(exit) = job::Exit::open(&process) {
            let exit_shared = shared.clone();
            let exit_wake = wake.clone();
            std::thread::Builder::new().name("claude stream exit".into()).spawn(move || {
                exit.wait();
                exit_shared.wake_pending.store(true, Ordering::SeqCst);
                exit_wake();
            })?;
        }
        #[cfg(unix)]
        {
            let exit_shared = shared.clone();
            let exit_wake = wake.clone();
            std::thread::Builder::new().name("claude stream exit".into()).spawn(move || {
                group::wait_exit(pid);
                exit_shared.wake_pending.store(true, Ordering::SeqCst);
                exit_wake();
            })?;
        }
        let (tx, rx) = channel::<Outgoing>();
        std::thread::Builder::new().name("claude stream writer".into()).spawn(move || {
            let mut stdin = stdin;
            for out in rx {
                let mut line = encode(&out);
                line.push('\n');
                if stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_err() {
                    break;
                }
            }
            // The sender was dropped (leave) or the pipe broke: stdin closes here.
        })?;
        Ok(Child {
            process: Mutex::new(process),
            pid,
            writer: Mutex::new(Some(tx)),
            shared,
            exit: Mutex::new(None),
            #[cfg(windows)]
            job,
        })
    }

    fn poll_exit(&self) -> Option<Option<i32>> {
        let mut exit = self.exit.lock().expect("exit lock");
        if exit.is_none()
            && let Ok(mut p) = self.process.lock()
            && let Ok(Some(status)) = p.try_wait()
        {
            *exit = Some(status.code());
        }
        *exit
    }

    /// The pids in the job: Claude Code and everything it started (that did not break away).
    pub fn tree(&self) -> Vec<u32> {
        #[cfg(windows)]
        return self.job.pids();
        #[cfg(unix)]
        return group::list(self.pid).pids_or(self.pid);
        #[cfg(not(any(windows, unix)))]
        vec![self.pid]
    }
}

impl Link for Child {
    fn send(&self, out: Outgoing) {
        if let Some(tx) = self.writer.lock().expect("writer lock").as_ref() {
            let _ = tx.send(out);
        }
    }

    fn drain(&self) -> Vec<Incoming> {
        self.drain_sized().into_iter().map(|(l, _)| l).collect()
    }

    fn drain_sized(&self) -> Vec<(Incoming, usize)> {
        self.shared.wake_pending.store(false, Ordering::SeqCst);
        std::mem::take(&mut *self.shared.lines.lock().expect("lines lock"))
    }

    fn has_news(&self) -> bool {
        self.shared.wake_pending.load(Ordering::SeqCst)
    }

    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn running(&self) -> bool {
        self.poll_exit().is_none()
    }

    fn exit_code(&self) -> Option<i32> {
        self.poll_exit().flatten()
    }

    fn leave(&self) {
        // Dropping the sender ends the writer thread, which drops stdin after what was queued.
        self.writer.lock().expect("writer lock").take();
    }

    fn kill(&self) {
        self.leave();
        // Asked to end, not waited for: the caller may be the window's thread (review,
        // 2026-12-03). Its end is seen by `running`, and the exit thread wakes the window.
        if let Ok(mut p) = self.process.lock() {
            let _ = p.kill();
            // Everything in its group; a program that left it (a new session) is not touched.
            // Signalled under the lock, so the leader cannot be reaped in between.
            #[cfg(unix)]
            group::end(self.pid, group::unreaped(self.pid));
        }
        // What it started that has no window (`crate::spare`), on a thread of its own: the
        // window list is taken a moment after the process list. Quitting Switch waits for it.
        #[cfg(windows)]
        {
            let job = self.job.clone();
            let pid = self.pid;
            ending::spawn("claude stream end windowless", move || job.end_windowless(pid));
        }
        self.poll_exit();
    }

    fn kill_and_wait(&self) {
        self.leave();
        if let Ok(mut p) = self.process.lock() {
            let _ = p.kill();
            // The group is signalled before the leader is reaped: until then its number cannot
            // lead another program's group.
            #[cfg(unix)]
            group::end(self.pid, group::unreaped(self.pid));
            let _ = p.wait();
        }
        #[cfg(windows)]
        self.job.end_windowless(self.pid);
        #[cfg(unix)]
        group::wait_empty(self.pid, Duration::from_secs(5));
        self.poll_exit();
    }

    fn heard(&self) -> Option<std::time::Instant> {
        *self.shared.heard.lock().expect("heard lock")
    }

    fn closed(&self) -> bool {
        self.shared.stdout_closed.load(Ordering::SeqCst)
    }

    fn stderr(&self) -> String {
        let ring = self.shared.stderr.lock().expect("stderr lock");
        let (a, b) = ring.as_slices();
        let mut bytes = a.to_vec();
        bytes.extend_from_slice(b);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.leave();
    }
}

/// Whether a line can change what the window shows. Quiet lines are dropped in the reader.
fn wakes(line: &Incoming) -> bool {
    !matches!(line, Incoming::Quiet | Incoming::Unknown { .. })
}

fn read_lines(stdout: impl std::io::Read, shared: &Shared, wake: &Wake) {
    let mut reader = BufReader::with_capacity(1 << 16, stdout);
    let mut buf: Vec<u8> = Vec::new();
    // Of a line over the cap: its head, and its newest bytes, to find whose request it was.
    let mut tail: VecDeque<u8> = VecDeque::new();
    loop {
        if buf.capacity() > BUFFER_KEPT {
            buf = Vec::new();
        } else {
            buf.clear();
        }
        tail.clear();
        let mut too_large = false;
        let mut size = 0usize;
        // Reads one line, keeping at most LINE_CAP bytes of it.
        let done = loop {
            let chunk = match reader.fill_buf() {
                Ok([]) => break true,
                Ok(chunk) => chunk,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break true,
            };
            let (take, end) = match chunk.iter().position(|b| *b == b'\n') {
                Some(at) => (at + 1, true),
                None => (chunk.len(), false),
            };
            size += take;
            if !too_large && buf.len() + take > LINE_CAP {
                too_large = true;
                buf.truncate(TOO_LARGE_KEPT);
                buf.shrink_to_fit();
            }
            if too_large {
                tail.extend(&chunk[..take]);
                let over = tail.len().saturating_sub(TOO_LARGE_KEPT);
                tail.drain(..over);
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
            reader.consume(take);
            if end {
                break false;
            }
        };
        let line = if too_large {
            Some(too_large_line(&buf, tail.make_contiguous()))
        } else if buf.iter().all(u8::is_ascii_whitespace) {
            None
        } else {
            Some(parse(&String::from_utf8_lossy(&buf)))
        };
        if line.is_some() {
            *shared.heard.lock().expect("heard lock") = Some(std::time::Instant::now());
        }
        if let Some(line) = line
            && wakes(&line)
        {
            shared.lines.lock().expect("lines lock").push((line, size));
            if !shared.wake_pending.swap(true, Ordering::SeqCst) {
                wake();
            }
        }
        if done {
            break;
        }
    }
    shared.stdout_closed.store(true, Ordering::SeqCst);
    // The end of the stream is news: the host notices the exit.
    shared.wake_pending.store(true, Ordering::SeqCst);
    wake();
}

/// A line over [`LINE_CAP`], read from its kept ends: a request of the CLI's whose id can be found
/// is still one that waits for an answer (a permission request can only be denied, any other is
/// refused); a request without one is reported as unreadable (review, 2026-12-03: the turn waited
/// for an answer with no card and no word). Only the line's own keys count, by their depth: the
/// head is read from the line's start and the tail back from its end, so a `request_id` inside a
/// tool's input is never taken for the request's (review 2, 2026-12-03). Two different ids, or an
/// end that is not the line's, is no id: the request is said, never answered by a guess.
fn too_large_line(head: &[u8], tail: &[u8]) -> Incoming {
    let keys: Vec<Key> = keys_forward(head).into_iter().chain(keys_backward(tail)).collect();
    // The one value of a key at `depth`: `None` when it is missing or the ends disagree.
    let value = |name: &[u8], depth: usize| {
        let mut found = keys.iter().filter(|k| k.depth == depth && k.name == name).filter_map(|k| k.value);
        let first = found.next()?;
        found.all(|v| v == first).then(|| String::from_utf8_lossy(first).into_owned())
    };
    if value(b"type", 1).as_deref() != Some("control_request") {
        return Incoming::Malformed { name: "(line)".into(), why: "too large" };
    }
    // `request` is the request's only object, so its `subtype` is the one key of that name at
    // depth 2.
    match value(b"request_id", 1).filter(|id| !id.is_empty()) {
        Some(request_id) if value(b"subtype", 2).as_deref() == Some("can_use_tool") => {
            Incoming::Malformed { name: format!("control_request/can_use_tool {request_id}"), why: "too large" }
        }
        Some(request_id) => Incoming::Request { request_id, subtype: "(too large)".into(), server: None },
        None => Incoming::Malformed { name: "control_request".into(), why: "too large" },
    }
}

/// A key of a JSON object as found in a kept end of a line: its depth (1 for the line's own
/// object), its name as written, and its value when that is a string without escapes.
struct Key<'a> {
    depth: usize,
    name: &'a [u8],
    value: Option<&'a [u8]>,
}

/// The end of the string whose opening quote is at `open`: the index of its closing quote.
fn string_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut i = open + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// After the string that ends at `close`: a key's value, when the string is a key (`: "value"`).
/// `None` when it is no key; `Some(None)` for a key whose value is not a plain string.
fn key_value(bytes: &[u8], close: usize) -> Option<Option<&[u8]>> {
    let skip = |from: usize| (from..bytes.len()).find(|&i| !bytes[i].is_ascii_whitespace());
    let colon = skip(close + 1)?;
    if bytes[colon] != b':' {
        return None;
    }
    let Some(open) = skip(colon + 1).filter(|&i| bytes[i] == b'"') else { return Some(None) };
    let end = string_end(bytes, open);
    Some(end.map(|end| &bytes[open + 1..end]).filter(|v| !v.contains(&b'\\')))
}

/// The keys of a line's head, read from the line's first byte, until the head is cut.
fn keys_forward(bytes: &[u8]) -> Vec<Key<'_>> {
    let (mut keys, mut depth, mut i) = (Vec::new(), 0usize, 0usize);
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let Some(close) = string_end(bytes, i) else { break };
                if let Some(value) = key_value(bytes, close) {
                    keys.push(Key { depth, name: &bytes[i + 1..close], value });
                }
                i = close;
            }
            _ => {}
        }
        i += 1;
    }
    keys
}

/// Whether the quote at `at` closes or opens a string, not an escaped one, read backwards: an
/// even run of backslashes before it. `None` when the run reaches the cut start of the tail.
fn real_quote(bytes: &[u8], at: usize) -> Option<bool> {
    let run = bytes[..at].iter().rev().take_while(|&&b| b == b'\\').count();
    (run < at).then_some(run % 2 == 0)
}

/// The keys of a line's tail, read back from the line's end (its depth counted from there), until
/// the cut start. Nothing when the tail is not the end of an object (a line cut by the process's
/// end).
fn keys_backward(bytes: &[u8]) -> Vec<Key<'_>> {
    let mut keys = Vec::new();
    let Some(last) = bytes.iter().rposition(|b| !b.is_ascii_whitespace()) else { return keys };
    if bytes[last] != b'}' {
        return keys;
    }
    let (mut depth, mut i) = (0usize, last + 1);
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b'}' | b']' => depth += 1,
            b'{' | b'[' => depth = depth.saturating_sub(1),
            b'"' => {
                if !real_quote(bytes, i).unwrap_or(false) {
                    // An escaped quote outside a string cannot be; the cut start is not read.
                    break;
                }
                // The string's opening quote, back from its closing one.
                let close = i;
                let open = loop {
                    if i == 0 {
                        break None;
                    }
                    i -= 1;
                    if bytes[i] == b'"' {
                        match real_quote(bytes, i) {
                            Some(true) => break Some(i),
                            Some(false) => {}
                            None => break None,
                        }
                    }
                };
                let Some(open) = open else { break };
                if let Some(value) = key_value(bytes, close) {
                    keys.push(Key { depth, name: &bytes[open + 1..close], value });
                }
            }
            _ => {}
        }
    }
    keys
}

fn read_stderr(mut stderr: impl std::io::Read, shared: &Shared) {
    let mut chunk = [0u8; 4096];
    while let Ok(n) = stderr.read(&mut chunk) {
        if n == 0 {
            break;
        }
        let mut ring = shared.stderr.lock().expect("stderr lock");
        ring.extend(&chunk[..n]);
        while ring.len() > STDERR_RING {
            ring.pop_front();
        }
    }
}

#[cfg(windows)]
mod job {
    //! The job object: only the list of what the tab started. No kill-on-close, so closing Switch
    //! does not end a program a tool started with its own window. What a hang's end may take is
    //! decided by `crate::spare::to_end`; this module takes the lists it needs.
    use crate::spare::Proc;
    use std::collections::{HashMap, HashSet};
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOBOBJECT_BASIC_PROCESS_ID_LIST,
        JobObjectBasicProcessIdList, QueryInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        INFINITE, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};

    /// How long after the process list the window list is taken: a window a program was opening
    /// as the list was taken has this long to show.
    const WINDOW_GRACE: std::time::Duration = std::time::Duration::from_millis(300);
    /// How long [`Job::end_windowless`] waits, at most, for the processes it ended to be gone, as
    /// Unix waits for the group to empty.
    const END_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
    /// `ProcessConsoleHostProcess` of `NtQueryInformationProcess`: the pid of the process hosting
    /// a process's console (its low two bits are flags).
    const CONSOLE_HOST_CLASS: i32 = 49;
    /// The image subsystem of a console program (`IMAGE_SUBSYSTEM_WINDOWS_CUI`).
    const CONSOLE_SUBSYSTEM: u16 = 3;

    pub struct Job(HANDLE);

    /// A handle to wait on the process's end from a thread of its own.
    pub struct Exit(HANDLE);

    // SAFETY: a process handle may be waited on from any thread.
    unsafe impl Send for Exit {}

    impl Exit {
        pub fn open(process: &std::process::Child) -> Option<Exit> {
            open(process.id(), PROCESS_SYNCHRONIZE).map(|h| {
                let exit = Exit(h.0);
                std::mem::forget(h);
                exit
            })
        }

        /// Returns once the process is gone.
        pub fn wait(&self) {
            // SAFETY: the handle is open and ours.
            unsafe { WaitForSingleObject(self.0, INFINITE) };
        }
    }

    impl Drop for Exit {
        fn drop(&mut self) {
            // SAFETY: the handle is ours and open.
            unsafe { CloseHandle(self.0) };
        }
    }

    // SAFETY: a job handle may be used from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    /// An open process handle, closed on drop.
    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is ours and open.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(pid: u32, access: u32) -> Option<Handle> {
        // SAFETY: a plain open; a null handle is checked.
        let h = unsafe { OpenProcess(access, 0, pid) };
        (!h.is_null()).then_some(Handle(h))
    }

    impl Job {
        pub fn new(process: &std::process::Child) -> Job {
            // SAFETY: null attributes and name create an unnamed job; the handle is closed on drop.
            let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if !job.is_null() {
                // SAFETY: both handles are valid; a failure (the process is in a job that forbids
                // nesting) only leaves the list empty.
                unsafe { AssignProcessToJobObject(job, process.as_raw_handle() as HANDLE) };
            }
            Job(job)
        }

        pub fn pids(&self) -> Vec<u32> {
            if self.0.is_null() {
                return Vec::new();
            }
            const MAX: usize = 1024;
            #[repr(C)]
            struct List {
                head: JOBOBJECT_BASIC_PROCESS_ID_LIST,
                more: [usize; MAX],
            }
            // SAFETY: zeroed is a valid List; the size passed is its size.
            let mut list: List = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicProcessIdList,
                    (&mut list as *mut List).cast(),
                    std::mem::size_of::<List>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Vec::new();
            }
            let n = (list.head.NumberOfProcessIdsInList as usize).min(MAX + 1);
            let first = list.head.ProcessIdList.as_ptr();
            // SAFETY: the list holds n entries from `ProcessIdList` on, inside `List`.
            (0..n).map(|i| unsafe { *first.add(i) } as u32).collect()
        }

        /// Whether the process behind `h` is in this job (the pid may have been reused).
        fn holds(&self, h: &Handle) -> bool {
            let mut inside = 0;
            // SAFETY: both handles are open; `inside` is written on success.
            unsafe { IsProcessInJob(h.0, self.0, &mut inside) != 0 && inside != 0 }
        }

        /// Ends what `crate::spare::to_end` allows of the job, Claude Code (`claude`) being ended
        /// already: the process list first, the window list after a short wait, each process
        /// checked to be the job's on its own handle before it is ended. Blocks for the wait, and
        /// then until each process it ended is gone: `TerminateProcess` only starts the end, so a
        /// caller that returned at once could still find the process running (a loaded machine
        /// showed it, 2026-12-17). That second wait is bounded by [`END_LIMIT`].
        pub fn end_windowless(&self, claude: u32) {
            if self.0.is_null() {
                return;
            }
            let job: HashSet<u32> = self.pids().into_iter().collect();
            if job.iter().all(|&p| p == claude) {
                return;
            }
            let procs = processes();
            std::thread::sleep(WINDOW_GRACE);
            let windowed = windowed_pids();
            let mut ended = Vec::new();
            for pid in crate::spare::to_end(claude, &procs, &job, &windowed) {
                let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
                let Some(h) = open(pid, access) else { continue };
                // SAFETY: an open handle to a process of this job.
                if self.holds(&h) && unsafe { TerminateProcess(h.0, 1) } != 0 {
                    ended.push(h);
                }
            }
            let end = std::time::Instant::now() + END_LIMIT;
            for h in ended {
                let left = end.saturating_duration_since(std::time::Instant::now());
                // SAFETY: the handle is open and has SYNCHRONIZE access.
                unsafe { WaitForSingleObject(h.0, u32::try_from(left.as_millis()).unwrap_or(u32::MAX)) };
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the handle is ours. Without kill-on-close this ends nothing.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// Every process now, with what `to_end` needs of it. A process that cannot be opened is
    /// listed as neither a console program nor on a console: it is spared.
    fn processes() -> Vec<Proc> {
        let mut out = Vec::new();
        // SAFETY: a snapshot handle, checked and closed below.
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return out;
        }
        let snap = Handle(snap);
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut subsystems: HashMap<std::path::PathBuf, bool> = HashMap::new();
        // SAFETY: `entry` has its size set; the snapshot is open.
        let mut more = unsafe { Process32FirstW(snap.0, &mut entry) } != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            let pid = entry.th32ProcessID;
            let (console_program, console_host) = match open(pid, PROCESS_QUERY_LIMITED_INFORMATION) {
                Some(h) => {
                    let console = image(&h).is_some_and(|path| {
                        *subsystems.entry(path.clone()).or_insert_with(|| subsystem(&path) == Some(CONSOLE_SUBSYSTEM))
                    });
                    (console, console_host(&h))
                }
                None => (false, None),
            };
            out.push(Proc { pid, parent: entry.th32ParentProcessID, name, console_program, console_host });
            // SAFETY: as above.
            more = unsafe { Process32NextW(snap.0, &mut entry) } != 0;
        }
        out
    }

    /// The image file of an open process.
    fn image(h: &Handle) -> Option<std::path::PathBuf> {
        use std::os::windows::ffi::OsStringExt as _;
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` u16s; `len` is updated to what was written.
        let ok = unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
        (ok != 0).then(|| std::ffi::OsString::from_wide(&buf[..len as usize]).into())
    }

    /// The subsystem field of an executable's PE header.
    fn subsystem(path: &std::path::Path) -> Option<u16> {
        use std::io::{Read as _, Seek as _, SeekFrom};
        let mut f = std::fs::File::open(path).ok()?;
        let mut dos = [0u8; 64];
        f.read_exact(&mut dos).ok()?;
        if &dos[..2] != b"MZ" {
            return None;
        }
        let pe = u32::from_le_bytes(dos[60..64].try_into().ok()?) as u64;
        // "PE\0\0", the 20-byte file header, then the optional header, whose subsystem is at 68
        // in both PE32 and PE32+.
        let mut head = [0u8; 4 + 20 + 70];
        f.seek(SeekFrom::Start(pe)).ok()?;
        f.read_exact(&mut head).ok()?;
        if &head[..4] != b"PE\0\0" {
            return None;
        }
        Some(u16::from_le_bytes([head[24 + 68], head[24 + 69]]))
    }

    /// The pid of the process hosting an open process's console.
    fn console_host(h: &Handle) -> Option<u32> {
        let mut value: usize = 0;
        // SAFETY: `value` is a ULONG_PTR, the size this class writes.
        let status = unsafe {
            NtQueryInformationProcess(
                h.0,
                CONSOLE_HOST_CLASS,
                (&mut value as *mut usize).cast(),
                std::mem::size_of::<usize>() as u32,
                std::ptr::null_mut(),
            )
        };
        let pid = (value & !3) as u32;
        (status >= 0 && pid != 0).then_some(pid)
    }

    /// Pids that own a visible top-level window.
    pub fn windowed_pids() -> HashSet<u32> {
        unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> i32 {
            // SAFETY: `data` is the set passed below, alive for the call.
            unsafe {
                if IsWindowVisible(hwnd) != 0 {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(hwnd, &mut pid);
                    (*(data as *mut HashSet<u32>)).insert(pid);
                }
            }
            1
        }
        let mut pids: HashSet<u32> = HashSet::new();
        // SAFETY: the callback only touches `pids` during the call.
        unsafe { EnumWindows(Some(each), &mut pids as *mut HashSet<u32> as LPARAM) };
        pids
    }
}

/// The threads that end tabs' processes. Quitting Switch waits for them, so a process that did not
/// leave by itself is still ended as a closed tab's is, instead of being left running unseen when
/// Switch's own process goes (review, 2026-12-03). The job has no kill-on-close on purpose: a
/// program a tool started with its own window outlives Switch, as it outlives a closed tab.
/// Unix: Claude Code leads a process group of its own ([`Child::spawn`]), which everything it
/// starts joins unless it makes a session of its own. The group stands in for the job object;
/// there is no window to spare a program by, so ending it ends the whole group.
#[cfg(unix)]
mod group {
    use std::time::{Duration, Instant};

    /// What reading a group's members gave.
    #[derive(Debug, PartialEq, Eq)]
    pub enum Group {
        /// Its live processes (zombies left out); none for a group that is gone.
        Listed(Vec<u32>),
        /// The list could not be read (no `/proc`, a failed libproc call): whether the group is
        /// still there is not known.
        Unreadable,
    }

    impl Group {
        /// The pids, with `leader` standing for a group that could not be read (for
        /// [`super::Child::tree`], which only reports).
        pub fn pids_or(self, leader: u32) -> Vec<u32> {
            match self {
                Group::Listed(pids) => pids,
                Group::Unreadable => vec![leader],
            }
        }
    }

    /// Whether group `leader` may be signalled. A listed group that is not empty is there. One
    /// that could not be read may be signalled only while its leader is an unreaped child of
    /// ours: until it is reaped its pid, and so the group's number, cannot be given to another
    /// program. Otherwise nothing is sent.
    pub(super) fn may_signal(group: &Group, leader_unreaped: bool) -> bool {
        match group {
            Group::Listed(pids) => !pids.is_empty(),
            Group::Unreadable => leader_unreaped,
        }
    }

    /// The live processes in group `leader` (zombies left out), read from `/proc`.
    #[cfg(not(target_os = "macos"))]
    pub fn list(leader: u32) -> Group {
        let Ok(dir) = std::fs::read_dir("/proc") else { return Group::Unreadable };
        Group::Listed(
            dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
                .filter(|&pid| matches!(stat(pid), Some((state, group)) if group == leader && state != 'Z'))
                .collect(),
        )
    }

    /// State and process group of `pid`, from `/proc/<pid>/stat` (read after the name, which
    /// may hold spaces and parentheses).
    #[cfg(not(target_os = "macos"))]
    fn stat(pid: u32) -> Option<(char, u32)> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let mut rest = text.get(text.rfind(')')? + 1..)?.split_whitespace();
        let state = rest.next()?.chars().next()?;
        let _parent = rest.next()?;
        Some((state, rest.next()?.parse().ok()?))
    }

    /// macOS: the live processes in group `leader` (zombies left out), from libproc.
    #[cfg(target_os = "macos")]
    pub fn list(leader: u32) -> Group {
        let Ok(group) = libc::pid_t::try_from(leader) else { return Group::Unreadable };
        let size = std::mem::size_of::<libc::c_int>();
        let mut buf = vec![0 as libc::c_int; 256];
        let n = loop {
            let bytes = libc::c_int::try_from(buf.len() * size).unwrap_or(libc::c_int::MAX);
            // libproc gives 0 both for an empty group and for a failed call, which leaves errno
            // set; a successful call leaves it alone, so it is cleared first to tell them apart.
            // SAFETY: `__error` gives this thread's errno; `buf` is writable for `bytes` bytes
            // until the call returns.
            let (n, errno) = unsafe {
                *libc::__error() = 0;
                let n = libc::proc_listpgrppids(group, buf.as_mut_ptr().cast(), bytes);
                (n, *libc::__error())
            };
            match read(n, errno, buf.len()) {
                Read::Whole(n) => break n,
                Read::Grow => buf.resize(buf.len() * 4, 0),
                Read::Failed => return Group::Unreadable,
            }
        };
        buf.truncate(n);
        Group::Listed(
            buf.into_iter()
                .filter_map(|pid| u32::try_from(pid).ok().filter(|&p| p > 0))
                .filter(|&pid| live(pid))
                .collect(),
        )
    }

    /// The largest buffer, in pids, [`list`] asks libproc to fill. A group that fills even this
    /// is taken as read: it is not empty, which is all ending it needs.
    #[cfg(any(target_os = "macos", test))]
    const MOST: usize = 1 << 16;

    /// What one `proc_listpgrppids` call into a buffer of `len` pids gave.
    #[cfg(any(target_os = "macos", test))]
    #[derive(Debug, PartialEq, Eq)]
    enum Read {
        /// The first `n` slots hold the group (none for a group that is gone).
        Whole(usize),
        /// The call filled the buffer, so the list may have been cut short: ask with more room.
        Grow,
        /// The call failed: it gave a negative count, or 0 with errno set.
        Failed,
    }

    /// Reads the count `n` a `proc_listpgrppids` call gave into a buffer of `len` pids, with the
    /// errno it left (cleared before the call).
    #[cfg(any(target_os = "macos", test))]
    fn read(n: i32, errno: i32, len: usize) -> Read {
        match usize::try_from(n) {
            Err(_) => Read::Failed,
            Ok(0) if errno != 0 => Read::Failed,
            Ok(n) if n < len || len >= MOST => Read::Whole(n.min(len)),
            Ok(_) => Read::Grow,
        }
    }

    #[cfg(test)]
    #[test]
    fn a_failed_group_read_is_not_an_empty_group() {
        assert_eq!(read(0, 0, 256), Read::Whole(0));
        assert_eq!(read(3, 0, 256), Read::Whole(3));
        // libproc gives 0 for a failed call: errno is what tells it from an empty group.
        assert_eq!(read(0, libc::EPERM, 256), Read::Failed);
        assert_eq!(read(-1, 0, 256), Read::Failed);
        assert_eq!(read(256, 0, 256), Read::Grow);
        assert_eq!(read(1 << 16, 0, MOST), Read::Whole(MOST));
    }

    #[cfg(test)]
    #[test]
    fn an_unreadable_group_is_signalled_only_while_its_leader_is_unreaped() {
        assert!(may_signal(&Group::Listed(vec![7, 8]), false), "a listed group is there");
        assert!(may_signal(&Group::Listed(vec![7]), true));
        assert!(!may_signal(&Group::Listed(vec![]), true), "an empty group is gone");
        assert!(!may_signal(&Group::Listed(vec![]), false));
        // The pid may lead a stranger's group once reaped: fail closed.
        assert!(!may_signal(&Group::Unreadable, false));
        assert!(may_signal(&Group::Unreadable, true));
        assert_eq!(Group::Unreadable.pids_or(7), vec![7], "tree() still reports the leader");
        assert_eq!(Group::Listed(vec![]).pids_or(7), Vec::<u32>::new());
    }

    #[cfg(test)]
    #[test]
    fn a_child_is_unreaped_until_waited_for() {
        let mut child = std::process::Command::new("true").spawn().expect("spawn true");
        let pid = child.id();
        wait_exit(pid);
        assert!(unreaped(pid), "ended but not reaped: a zombie still holds its pid");
        child.wait().expect("wait");
        assert!(!unreaped(pid), "reaped");
    }

    /// macOS: `pid` is there and not a zombie.
    #[cfg(target_os = "macos")]
    fn live(pid: u32) -> bool {
        // SAFETY: proc_bsdinfo is plain data; all zeroes is a valid value.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is writable for `size` bytes until the call returns.
        let n =
            unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
        n == size && info.pbi_status != libc::SZOMB
    }

    /// Asks every process of the group to end at once. Never blocks. An empty group is left
    /// alone: once its leader is reaped the number may lead another program's group. So is one
    /// that could not be read, unless the caller vouches with `leader_unreaped` that the leader
    /// is a child of ours not yet reaped (see [`unreaped`]; the caller must hold off reaping it
    /// until this returns).
    pub fn end(leader: u32, leader_unreaped: bool) {
        if !may_signal(&list(leader), leader_unreaped) {
            return;
        }
        let Ok(group) = libc::pid_t::try_from(leader) else { return };
        // SAFETY: a plain system call; a group that is already gone gives ESRCH.
        unsafe { libc::killpg(group, libc::SIGKILL) };
    }

    /// Whether child `pid` has not been reaped yet: it runs, or has ended and waits as a zombie.
    /// Reaps nothing. Only stays true while no one else may reap it (the process lock).
    pub fn unreaped(pid: u32) -> bool {
        // SAFETY: `info` is written by the call; WNOWAIT leaves the child to be reaped and
        // WNOHANG returns at once. A child already reaped (or not ours) gives ECHILD.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) == 0 }
    }

    /// Until no live process is left in the group, or `limit`. A group that cannot be read is
    /// not waited for: there is nothing to see it empty by.
    pub fn wait_empty(leader: u32, limit: Duration) {
        let end = Instant::now() + limit;
        while matches!(list(leader), Group::Listed(p) if !p.is_empty()) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Returns once child `pid` has ended, without reaping it: `try_wait` still gets its status.
    pub fn wait_exit(pid: u32) {
        loop {
            // SAFETY: `info` is written by the call; WNOWAIT leaves the child to be reaped.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let r = unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
            if r == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return;
            }
        }
    }
}

pub mod ending {
    use super::{Duration, Instant};
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    static THREADS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

    /// Runs `f` on a named thread that [`wait`] waits for. Run at once on this thread when no
    /// thread can be made.
    pub fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
        let f = std::sync::Arc::new(Mutex::new(Some(f)));
        let run = f.clone();
        let started = std::thread::Builder::new().name(name.into()).spawn(move || {
            if let Some(f) = run.lock().ok().and_then(|mut f| f.take()) {
                f();
            }
        });
        match started {
            Ok(handle) => {
                let mut threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
                threads.retain(|t| !t.is_finished());
                threads.push(handle);
            }
            Err(_) => {
                if let Some(f) = f.lock().ok().and_then(|mut f| f.take()) {
                    f();
                }
            }
        }
    }

    /// Waits until every such thread is done, a thread one of them started too, or `limit` passed.
    /// Whether all were done.
    pub fn wait(limit: Duration) -> bool {
        let end = Instant::now() + limit;
        loop {
            let open = {
                let mut threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
                threads.retain(|t| !t.is_finished());
                threads.len()
            };
            if open == 0 {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line over the cap is still a request of the CLI's when its id can be found at either end:
    /// a permission request becomes one that can only be denied, another is refused, and one with
    /// no id is reported (review, 2026-12-03: its id was thrown away and the turn waited).
    #[test]
    fn a_line_too_large_keeps_whose_request_it_was() {
        let head = br#"{"type":"control_request","request_id":"abc-1","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"content":"xx"#;
        assert_eq!(
            too_large_line(head, b"xx\"}}}\n"),
            Incoming::Malformed { name: "control_request/can_use_tool abc-1".into(), why: "too large" }
        );
        // The id at the end, and a string inside the input that only looks like a key.
        let head = br#"{"request":{"subtype":"can_use_tool","input":{"content":"a \"request_id\":\"no\" b"#;
        let tail = br#"x"}},"type":"control_request","request_id" : "r-2"}"#;
        assert_eq!(too_large_line(head, tail).name(), "control_request/can_use_tool r-2");
        let other = br#"{"type":"control_request","request_id":"m1","request":{"subtype":"mcp_message","message":"#;
        assert_eq!(
            too_large_line(other, b"}}"),
            Incoming::Request { request_id: "m1".into(), subtype: "(too large)".into(), server: None }
        );
        let no_id = br#"{"type":"control_request","request":{"subtype":"can_use_tool","input":"#;
        assert_eq!(
            too_large_line(no_id, b"}}"),
            Incoming::Malformed { name: "control_request".into(), why: "too large" }
        );
        assert_eq!(
            too_large_line(br#"{"type":"assistant","message":"#, b"}"),
            Incoming::Malformed { name: "(line)".into(), why: "too large" }
        );
    }

    /// Only the line's own `request_id` is its id: one inside a tool's input is never taken for
    /// it, and when the line's own is in the dropped middle, or the ends disagree, or the tail is
    /// not the line's end, no id is guessed and the request is said (review 2, 2026-12-03).
    #[test]
    fn a_line_too_large_takes_only_its_own_request_id() {
        let unreadable = Incoming::Malformed { name: "control_request".into(), why: "too large" };
        let head = br#"{"type":"control_request","request":{"subtype":"can_use_tool","tool_name":"mcp__x__y","input":{"request_id":"inner","data":"xx"#;
        assert_eq!(
            too_large_line(head, br#"xx"}},"request_id":"outer"}"#).name(),
            "control_request/can_use_tool outer",
            "the nested key in the head is not the request's"
        );
        assert_eq!(too_large_line(head, b"xx\"}}}\n"), unreadable, "the line's own id was in the dropped middle");
        let tail = br#"x","request_id":"inner"},"tool_use_id":"t1"}}"#;
        assert_eq!(too_large_line(head, tail), unreadable, "a nested key in the tail is not the request's either");
        let head = br#"{"type":"control_request","request_id":"a","request":{"subtype":"can_use_tool","input":{"c":"#;
        assert_eq!(too_large_line(head, br#"x"}},"request_id":"b"}"#), unreadable, "two ids: none is guessed");
        assert_eq!(too_large_line(head, br#"x"}},"request_id":"a"}"#).name(), "control_request/can_use_tool a");
        let head = br#"{"type":"control_request","request":{"subtype":"can_use_tool","input":{"c":"#;
        assert_eq!(too_large_line(head, br#"x"}},"request_id":"r"#), unreadable, "a tail that is not the line's end");
        // Escaped quotes in the tail's cut string are read as text, not keys.
        let tail = br#"a \"request_id\":\"no\" b"}},"request_id":"r"}"#;
        assert_eq!(too_large_line(head, tail).name(), "control_request/can_use_tool r");
        // A subtype inside the request's message is not the request's.
        let head = br#"{"type":"control_request","request_id":"m","request":{"subtype":"mcp_message","message":{"subtype":"can_use_tool","x":"#;
        assert_eq!(
            too_large_line(head, b"x\"}}}"),
            Incoming::Request { request_id: "m".into(), subtype: "(too large)".into(), server: None }
        );
    }

    /// Quitting waits for the threads that end tabs, and for one started from such a thread, up to
    /// its limit.
    #[test]
    fn ending_threads_are_waited_for_up_to_a_limit() {
        let done = Arc::new(AtomicBool::new(false));
        let inner = done.clone();
        ending::spawn("test end", move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            ending::spawn("test end windowless", move || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                inner.store(true, Ordering::SeqCst);
            });
        });
        assert!(ending::wait(Duration::from_secs(5)));
        assert!(done.load(Ordering::SeqCst), "the thread it started too");
        ending::spawn("test end slow", || std::thread::sleep(std::time::Duration::from_secs(2)));
        assert!(!ending::wait(Duration::from_millis(50)), "bounded");
        assert!(ending::wait(Duration::from_secs(5)));
    }

    /// Each line handed over carries its size, for the protocol log (it said 0 bytes for every
    /// incoming line).
    #[test]
    fn lines_are_handed_over_with_their_size() {
        let shared = Shared {
            lines: Mutex::new(Vec::new()),
            wake_pending: AtomicBool::new(false),
            stdout_closed: AtomicBool::new(false),
            stderr: Mutex::new(VecDeque::new()),
            heard: Mutex::new(None),
        };
        let init = r#"{"type":"system","subtype":"init","session_id":"s1"}"#;
        let text = format!("{init}\n{{\"type\":\"keep_alive\"}}\n");
        read_lines(text.as_bytes(), &shared, &(Arc::new(|| {}) as Wake));
        let lines = shared.lines.lock().unwrap();
        assert_eq!(lines.len(), 1, "quiet lines are dropped");
        assert_eq!(lines[0].1, init.len() + 1);
    }
}
