//! Installing exactly one version with Claude Code's native installer (`claude install
//! <version>`), on a job, and whether Claude Code runs anywhere first.

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mdshared_app::job::{Cancel, Progress};
use mdshared_app::update::Version;

use super::list::Stamp;
use super::lookup;

/// The Claude Code processes running now, each named for the notice (empty: none). Injected for
/// tests.
pub type Running = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// How long the output's readers are waited for once the installer has ended: a process it left
/// behind may hold the pipes open, and the install is not held up for it.
const READERS: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Installed(Version),
    /// "Skip this time": the installer and everything it started were ended before it began
    /// replacing Claude Code.
    Skipped,
    /// Claude Code ran when the installer was to start (named for the notice); nothing ran.
    Busy(Vec<String>),
    Failed(String),
}

/// What the install shares with the window while it runs.
#[derive(Default)]
pub struct Shared {
    /// The installer's last line of output.
    pub line: Mutex<String>,
    /// The installer has begun replacing the program: from here on it is not ended (Skip is
    /// gone), as ending it then could leave no working Claude Code.
    pub writing: AtomicBool,
}

/// One install: `program install <version>`, with the running check made right before it starts.
pub struct Plan {
    pub program: PathBuf,
    pub version: Version,
    pub running: Running,
    pub counting: Counting,
    /// The program as the start's check read its version: a program changed since (Claude Code
    /// updated itself meanwhile, say) is not installed over, as that could be a downgrade.
    pub stamp: Option<Stamp>,
    pub own: Option<OwnPlan>,
    /// Held during publication (or when starting the system installer). False on a settings change.
    pub permit: Arc<Mutex<bool>>,
    /// Re-read the saved update settings before acting, in case another window saved them.
    pub settings_current: Arc<dyn Fn() -> bool + Send + Sync>,
}

pub struct OwnPlan {
    pub target: super::own::Own,
    pub before: super::own::Snapshot,
    pub good_current: bool,
    pub download: super::own::Download,
}

impl Plan {
    fn check_program(&self) -> Result<(), Outcome> {
        let busy = (self.running)();
        if !busy.is_empty() {
            return Err(Outcome::Busy(busy));
        }
        if self.stamp.is_none() || Stamp::of(&self.program) != self.stamp {
            return Err(Outcome::Failed("Claude Code changed since this start's check; nothing was installed".into()));
        }
        Ok(())
    }

    fn permitted(&self) -> std::sync::MutexGuard<'_, bool> {
        self.permit.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn confirm_settings(&self) -> std::sync::MutexGuard<'_, bool> {
        confirm_settings(&self.permit, self.settings_current.as_ref())
    }
}

fn confirm_settings<'a>(permit: &'a Mutex<bool>, current: &dyn Fn() -> bool) -> std::sync::MutexGuard<'a, bool> {
    let mut allowed = permit.lock().unwrap_or_else(|e| e.into_inner());
    *allowed = *allowed && current();
    allowed
}

fn run_own(plan: &Plan, own: &OwnPlan, cancel: &Cancel, progress: &Progress, shared: &Shared) -> Outcome {
    let cancelled = || cancel.cancelled() || !*plan.permitted();
    let install = || -> Result<(), String> {
        if !*plan.confirm_settings() {
            return Err("the update settings changed".into());
        }
        still_counts(&plan.version, &plan.counting)?;
        if cancelled() {
            return Err("the update was cancelled".into());
        }
        let _install_lock = own.target.install_lock()?;
        let stage = own.target.stage().map_err(|e| format!("could not make a staging folder ({e})"))?;
        let staged = super::own::Own::staged_program(&stage);
        *shared.line.lock().unwrap_or_else(|e| e.into_inner()) = "Downloading and verifying the release…".into();
        progress.report(1, 1);
        (own.download)(&plan.version, &staged, &cancelled)?;
        if cancelled() {
            return Err("the update was cancelled".into());
        }
        super::own::verify_version(&staged, &plan.version, lookup::VERSION_LIMIT).map_err(|e| e.to_string())?;
        still_counts(&plan.version, &plan.counting)?;
        let permission = plan.confirm_settings();
        if !*permission || cancel.cancelled() {
            return Err("the update was cancelled".into());
        }
        shared.writing.store(true, Ordering::Relaxed);
        own.target.publish(&own.before, own.good_current, stage, &plan.version)
    };
    let busy = (plan.running)();
    if !busy.is_empty() {
        return Outcome::Busy(busy);
    }
    match install() {
        Ok(()) => Outcome::Installed(plan.version.clone()),
        Err(_) if cancelled() => Outcome::Skipped,
        Err(why) => Outcome::Failed(why),
    }
}

/// Runs the install: nothing when Claude Code runs; else the installer in a job of its own (so
/// that Skip ends everything it started), its last line of output kept in `shared`, until it ends
/// or `cancel` is set while it has not begun replacing the program; then checks
/// `program --version`.
pub fn run(plan: &Plan, cancel: &Cancel, progress: &Progress, shared: &Shared) -> Outcome {
    if let Some(own) = &plan.own {
        return run_own(plan, own, cancel, progress, shared);
    }
    let (program, version) = (&plan.program, &plan.version);
    if let Err(outcome) = plan.check_program() {
        return outcome;
    }
    if let Err(why) = still_counts(version, &plan.counting) {
        return Outcome::Failed(why);
    }
    // The network read can take seconds: honour Skip and a program started or replaced meanwhile.
    if cancel.cancelled() {
        return Outcome::Skipped;
    }
    if let Err(outcome) = plan.check_program() {
        return outcome;
    }
    let original = plan.stamp.clone();
    let mut command = Command::new(program);
    command.arg("install").arg(version.to_string()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let permission = plan.confirm_settings();
    if !*permission || cancel.cancelled() {
        return Outcome::Skipped;
    }
    let spawned = tree::spawn(&mut command);
    drop(permission);
    let (mut child, job) = match spawned {
        Ok(spawned) => spawned,
        Err(e) => return Outcome::Failed(format!("the installer could not start ({e})")),
    };
    let lines = Arc::new(AtomicUsize::new(0));
    let ended = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(Mutex::new(String::new()));
    let pipes: Vec<Box<dyn std::io::Read + Send>> = [
        child.stdout.take().map(|o| Box::new(o) as Box<dyn std::io::Read + Send>),
        child.stderr.take().map(|e| Box::new(e) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    .collect();
    let readers = pipes.len();
    for pipe in pipes {
        let (lines, ended, last) = (lines.clone(), ended.clone(), last.clone());
        // Not joined: a process the installer left may hold the pipe open (`READERS`).
        std::thread::spawn(move || {
            for text in BufReader::new(pipe).lines().map_while(Result::ok) {
                let text = clean(&text);
                if !text.is_empty() {
                    *last.lock().unwrap_or_else(|e| e.into_inner()) = text;
                    lines.fetch_add(1, Ordering::Relaxed);
                }
            }
            ended.fetch_add(1, Ordering::Relaxed);
        });
    }
    let mut reported = 0;
    let mut show = |n: usize| {
        if n > 0 {
            let said = last.lock().unwrap_or_else(|e| e.into_inner()).clone();
            *shared.line.lock().unwrap_or_else(|e| e.into_inner()) = said;
        }
        reported += 1;
        progress.report(reported, reported);
    };
    let status = loop {
        let n = lines.load(Ordering::Relaxed);
        if !shared.writing.load(Ordering::Relaxed) && Stamp::of(program) != original {
            shared.writing.store(true, Ordering::Relaxed);
            show(n);
        } else if n > 0
            && *shared.line.lock().unwrap_or_else(|e| e.into_inner()) != *last.lock().unwrap_or_else(|e| e.into_inner())
        {
            show(n);
        }
        // Skip and the replacement are one decision: the installer's processes are held still,
        // then the program's file is looked at; unchanged, they are ended, else they go on and
        // Skip is refused. Processes not seen held still could still change it after the look,
        // so Skip is refused then too.
        if cancel.cancelled() && !shared.writing.load(Ordering::Relaxed) {
            let (frozen, held) = tree::freeze(job.as_ref(), child.id());
            if held && Stamp::of(program) == original {
                tree::end(&mut child, job.as_ref());
                frozen.release(false);
                return Outcome::Skipped;
            }
            frozen.release(true);
            shared.writing.store(true, Ordering::Relaxed);
            show(n);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                tree::end(&mut child, job.as_ref());
                return Outcome::Failed(format!("the installer could not be followed ({e})"));
            }
        }
    };
    let until = Instant::now() + READERS;
    while ended.load(Ordering::Relaxed) < readers && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    let last = last.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if !status.success() {
        let said = if last.is_empty() { String::new() } else { format!(": {last}") };
        return Outcome::Failed(format!("claude install {version} ended with {status}{said}"));
    }
    match lookup::read_version(program, lookup::VERSION_LIMIT) {
        Ok(now) if now == *version => Outcome::Installed(now),
        Ok(now) => Outcome::Failed(format!("after claude install {version}, claude --version says {now}")),
        Err(why) => Outcome::Failed(format!("after the install, {why}")),
    }
}

/// The installer and everything it starts, in a Windows job object: started suspended, put in
/// the job, then let go, so no process it starts is outside the job, and ending the job ends them
/// all. Closing the job ends nothing: after a normal end, what the installer left runs on.
///
/// On Unix the job is a process group the installer leads from its start, which what it starts
/// joins (unless it makes a session of its own); held still with SIGSTOP, ended with SIGKILL.
mod tree {
    use std::process::{Child, Command};

    #[cfg(windows)]
    pub struct Job(windows_sys::Win32::Foundation::HANDLE);

    /// The process group, by its leader's id.
    #[cfg(unix)]
    pub struct Job(libc::pid_t);

    #[cfg(not(any(windows, unix)))]
    pub struct Job;

    #[cfg(windows)]
    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle is ours, closed once; without kill-on-close this ends nothing.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }

    #[cfg(windows)]
    pub fn spawn(command: &mut Command) -> std::io::Result<(Child, Option<Job>)> {
        use std::os::windows::io::AsRawHandle as _;
        use std::os::windows::process::CommandExt as _;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_SUSPENDED: u32 = 0x0000_0004;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        let child = command.spawn()?;
        // SAFETY: a new unnamed job, checked below.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        let mut job = (!raw.is_null()).then_some(Job(raw));
        if let Some(held) = &job {
            // SAFETY: both handles are open. A failure leaves the process outside the job: then
            // there is no job to hold or end, only the installer itself (`freeze`, `end`).
            if unsafe { AssignProcessToJobObject(held.0, child.as_raw_handle() as _) } == 0 {
                job = None;
            }
        }
        // A process none of whose threads could be let go would wait suspended for ever.
        let mut child = child;
        if resume(child.id()) == 0 {
            end(&mut child, job.as_ref());
            return Err(std::io::Error::other("its threads could not be let go"));
        }
        Ok((child, job))
    }

    #[cfg(unix)]
    pub fn spawn(command: &mut Command) -> std::io::Result<(Child, Option<Job>)> {
        std::os::unix::process::CommandExt::process_group(command, 0);
        let child = command.spawn()?;
        let job = libc::pid_t::try_from(child.id()).ok().map(Job);
        Ok((child, job))
    }

    #[cfg(not(any(windows, unix)))]
    pub fn spawn(command: &mut Command) -> std::io::Result<(Child, Option<Job>)> {
        Ok((command.spawn()?, None))
    }

    /// Sends `signal` to the whole group.
    #[cfg(unix)]
    fn signal(job: &Job, signal: libc::c_int) {
        // SAFETY: a plain system call; a group that is gone gives ESRCH.
        unsafe { libc::killpg(job.0, signal) };
    }

    /// The live processes of the group and whether each is stopped (`procfs`); `None` when the
    /// process list cannot be read.
    #[cfg(unix)]
    pub(super) fn members(job: &Job) -> Option<Vec<(u32, bool)>> {
        let group = u32::try_from(job.0).ok()?;
        let all = claude_switch_core::procfs::all().ok()?;
        Some(
            all.into_iter()
                .filter(|s| s.group == group && !s.ended())
                .map(|s| (s.pid, matches!(s.state, 'T' | 't')))
                .collect(),
        )
    }

    /// Lets the suspended threads of `pid` run; how many were let go.
    #[cfg(windows)]
    pub(super) fn resume(pid: u32) -> usize {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
        // SAFETY: a snapshot of the threads, checked and closed; each thread handle is closed.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
                return 0;
            }
            let mut resumed = 0;
            let mut t = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut ok = Thread32First(snapshot, &mut t);
            while ok != 0 {
                if t.th32OwnerProcessID == pid {
                    let h = OpenThread(THREAD_SUSPEND_RESUME, 0, t.th32ThreadID);
                    if !h.is_null() {
                        if ResumeThread(h) != u32::MAX {
                            resumed += 1;
                        }
                        CloseHandle(h);
                    }
                }
                ok = Thread32Next(snapshot, &mut t);
            }
            CloseHandle(snapshot);
            resumed
        }
    }

    /// The threads of the job's processes (or the installer's alone, without a job), held still.
    /// On Unix: the group that was stopped.
    pub struct Frozen(
        #[cfg(windows)] pub(super) Vec<windows_sys::Win32::Foundation::HANDLE>,
        #[cfg(unix)] Option<libc::pid_t>,
    );

    impl Frozen {
        /// Lets the threads go on (`resume`), or only lets go of them (their processes ended).
        pub fn release(self, resume: bool) {
            #[cfg(windows)]
            for h in self.0 {
                // SAFETY: each handle is a thread handle this holds, closed once.
                unsafe {
                    if resume {
                        windows_sys::Win32::System::Threading::ResumeThread(h);
                    }
                    windows_sys::Win32::Foundation::CloseHandle(h);
                }
            }
            #[cfg(unix)]
            if let (Some(group), true) = (self.0, resume) {
                signal(&Job(group), libc::SIGCONT);
            }
            #[cfg(not(any(windows, unix)))]
            let _ = resume;
        }
    }

    /// The processes of the job (and `child` itself).
    #[cfg(windows)]
    pub(super) fn job_pids(job: Option<&Job>, child: u32) -> Vec<u32> {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList, QueryInformationJobObject,
        };
        let mut pids = vec![child];
        if let Some(job) = job {
            // Room for 512 processes, aligned as the list is.
            let mut buf = vec![0usize; 2 + 512];
            let list = buf.as_mut_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            let size = (buf.len() * std::mem::size_of::<usize>()) as u32;
            // SAFETY: `list` points at `size` writable bytes, aligned for the list.
            let ok = unsafe {
                QueryInformationJobObject(job.0, JobObjectBasicProcessIdList, list.cast(), size, std::ptr::null_mut())
            };
            if ok != 0 {
                // SAFETY: the call filled the list's header and that many ids after it.
                unsafe {
                    let count = (*list).NumberOfProcessIdsInList as usize;
                    let ids = std::ptr::addr_of!((*list).ProcessIdList).cast::<usize>();
                    for i in 0..count.min(512) {
                        let pid = *ids.add(i) as u32;
                        if !pids.contains(&pid) {
                            pids.push(pid);
                        }
                    }
                }
            }
        }
        pids
    }

    /// Holds every thread of the job's processes still. Passes repeat until one finds nothing
    /// new (a thread or process started while the last pass ran is held too). Always reported
    /// as held: each thread's stop is waited for where it can be.
    #[cfg(windows)]
    pub fn freeze(job: Option<&Job>, child: u32) -> (Frozen, bool) {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        };
        use windows_sys::Win32::System::Threading::{
            OpenThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
        };
        let mut held = Vec::new();
        let mut seen: Vec<u32> = Vec::new();
        // At most 32 passes: a process that starts threads without end is held as far as it got.
        for _ in 0..32 {
            let pids = job_pids(job, child);
            let mut found = false;
            // SAFETY: a snapshot of the threads, checked and closed; the handles kept are closed
            // by `release`.
            unsafe {
                let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
                if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
                    break;
                }
                let mut t = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
                let mut ok = Thread32First(snapshot, &mut t);
                while ok != 0 {
                    if pids.contains(&t.th32OwnerProcessID) && !seen.contains(&t.th32ThreadID) {
                        seen.push(t.th32ThreadID);
                        found = true;
                        let h = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, t.th32ThreadID);
                        if !h.is_null() {
                            if SuspendThread(h) != u32::MAX {
                                // `SuspendThread` only asks; reading the context waits until the
                                // thread has stopped, before the program's stamp is checked. A
                                // thread whose context cannot be read stays held all the same
                                // (its suspension was asked for).
                                let _confirmed = (0..3).any(|_| settled(h));
                                held.push(h);
                            } else {
                                CloseHandle(h);
                            }
                        }
                    }
                    ok = Thread32Next(snapshot, &mut t);
                }
                CloseHandle(snapshot);
            }
            if !found {
                break;
            }
        }
        (Frozen(held), true)
    }

    /// Waits until a suspended thread has really stopped: `GetThreadContext` returns only then.
    /// False when the context could not be read (then nothing was waited for).
    #[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
    pub(super) fn settled(thread: windows_sys::Win32::Foundation::HANDLE) -> bool {
        use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, GetThreadContext};
        #[cfg(target_arch = "x86_64")]
        const FLAGS: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_AMD64;
        #[cfg(target_arch = "aarch64")]
        const FLAGS: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_CONTROL_ARM64;
        // SAFETY: a zeroed CONTEXT is valid plain data; boxed for its alignment; the handle is
        // open with THREAD_GET_CONTEXT.
        unsafe {
            let mut context: Box<CONTEXT> = Box::new(std::mem::zeroed());
            context.ContextFlags = FLAGS;
            GetThreadContext(thread, &mut *context) != 0
        }
    }

    #[cfg(all(windows, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    pub(super) fn settled(_thread: windows_sys::Win32::Foundation::HANDLE) -> bool {
        true
    }

    /// Stops the whole group, and returns once every process in it is seen stopped, or after a
    /// second. The flag says whether they were seen stopped: a process still running (one in an
    /// uninterruptible wait, or one `/proc` could not show) could change the program after the
    /// look that follows, so the caller must not end the installer on that look. A group with no
    /// process left counts as held: nothing in it can change anything.
    #[cfg(unix)]
    pub fn freeze(job: Option<&Job>, _child: u32) -> (Frozen, bool) {
        let Some(job) = job else { return (Frozen(None), false) };
        signal(job, libc::SIGSTOP);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let held = loop {
            if members(job).is_some_and(|m| m.iter().all(|&(_, stopped)| stopped)) {
                break true;
            }
            if std::time::Instant::now() >= until {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        (Frozen(Some(job.0)), held)
    }

    #[cfg(not(any(windows, unix)))]
    pub fn freeze(_job: Option<&Job>, _child: u32) -> (Frozen, bool) {
        (Frozen(), false)
    }

    /// Ends the installer and every process of its job.
    pub fn end(child: &mut Child, job: Option<&Job>) {
        #[cfg(windows)]
        if let Some(job) = job {
            // SAFETY: the job handle is open.
            unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(job.0, 1) };
        }
        // SIGKILL ends a stopped process too; SIGCONT lets nothing run in between.
        #[cfg(unix)]
        if let Some(job) = job {
            signal(job, libc::SIGKILL);
        }
        #[cfg(not(any(windows, unix)))]
        let _ = job;
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// What to do when Claude Code's program is missing or broken and nothing can be put back: the
/// official installer, run by the owner.
pub const REINSTALL: &str = if cfg!(windows) {
    "irm https://claude.ai/install.ps1 | iex"
} else {
    "curl -fsSL https://claude.ai/install.sh | bash"
};
/// Where [`REINSTALL`] is run, for the notices.
pub const IN_SHELL: &str = if cfg!(windows) { "in PowerShell" } else { "in a terminal" };
/// The native program's file name (`~/.local/bin/claude.exe`; elsewhere a link to the kept version).
pub const PROGRAM: &str = if cfg!(windows) { "claude.exe" } else { "claude" };

/// The versions that count now, read from the address at the moment of asking (`Err`: it could
/// not be read, or Claude Workers holds the version). Injected for tests.
pub type Counting = Arc<dyn Fn() -> Result<Vec<Version>, Refused> + Send + Sync>;

/// Why [`Counting`] gave no versions.
#[derive(Debug)]
pub enum Refused {
    /// The list could not be read now.
    Unread(String),
    /// The list was read, but Claude Workers in CLI mode holds this version: the whole reason,
    /// said as it is (`cc_update/workers.rs`).
    Workers(String),
}

impl From<String> for Refused {
    fn from(why: String) -> Self {
        Self::Unread(why)
    }
}

impl From<&str> for Refused {
    fn from(why: &str) -> Self {
        Self::Unread(why.into())
    }
}

fn still_counts(version: &Version, counting: &Counting) -> Result<(), String> {
    match counting() {
        Ok(now) if now.contains(version) => Ok(()),
        Ok(_) => Err(format!("{version} is no longer a version the compatibility check passes")),
        Err(Refused::Unread(why)) => Err(format!("the list of checked versions could not be read now ({why})")),
        Err(Refused::Workers(why)) => Err(why),
    }
}

/// Puts back a missing native program, when the owner asks (the notice's button), from the
/// version the native installer kept: only while no native Claude Code runs, only while the
/// list read now still counts `version`, and only a copy that answers `--version` with it. The
/// copy is made beside the program and linked into its place last, which never replaces a file
/// that is there; anything that fails on the way leaves the folder as it was (the trial copy
/// removed).
pub fn put_back(
    native: &Path,
    versions: &Path,
    version: &Version,
    running: &Running,
    counting: &Counting,
    settings: (&Mutex<bool>, &dyn Fn() -> bool),
) -> Result<Version, String> {
    let busy = running();
    if !busy.is_empty() {
        return Err(format!("Claude Code runs ({})", busy.join(", ")));
    }
    let there_again = || format!("{} is there again; nothing was changed", native.display());
    match native.try_exists() {
        // A link whose program is gone reads as missing, but a link cannot be put in its place.
        Ok(false) if std::fs::symlink_metadata(native).is_ok() => {
            return Err(format!("{} is a link to a program that is gone; reinstall Claude Code", native.display()));
        }
        Ok(false) => {}
        Ok(true) => return Err(there_again()),
        Err(e) => return Err(format!("whether {} is there could not be told ({e})", native.display())),
    }
    still_counts(version, counting)?;
    let kept = versions.join(version.to_string());
    if !kept.is_file() {
        return Err(format!("the installer no longer keeps {version}"));
    }
    let dir = native.parent().ok_or("the program's folder is unknown")?;
    let confirm = || {
        let allowed = confirm_settings(settings.0, settings.1);
        if *allowed { Ok(allowed) } else { Err("the update settings changed".to_owned()) }
    };
    let allowed = confirm()?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{} could not be made ({e})", dir.display()))?;
    let stem = native.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = native.extension().map(|n| format!(".{}", n.to_string_lossy())).unwrap_or_default();
    let trial = dir.join(format!("{stem}-put-back-{}{ext}", claude_switch_core::usage::now_ms()));
    let result = (|| {
        std::fs::copy(&kept, &trial).map_err(|e| format!("the kept copy could not be copied ({e})"))?;
        drop(allowed);
        match lookup::read_version(&trial, lookup::VERSION_LIMIT) {
            Ok(got) if got == *version => {}
            Ok(got) => return Err(format!("the kept copy says it is {got}, not {version}")),
            Err(why) => return Err(format!("the kept copy does not start ({why})")),
        }
        // A link, not a rename: it fails when a program has come meanwhile, and never replaces it.
        let _allowed = confirm()?;
        match std::fs::hard_link(&trial, native) {
            Ok(()) => Ok(version.clone()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(there_again()),
            Err(e) => Err(format!("it could not be put in place ({e})")),
        }
    })();
    // Whatever happened, the trial copy goes (a program put in place is its other name).
    let _ = std::fs::remove_file(&trial);
    result
}

/// A line of output as shown: escape sequences and control characters taken out, at most 160
/// characters.
fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // CSI: ESC [ … final byte in @..~.
            if chars.peek() == Some(&'[') {
                chars.next();
                for f in chars.by_ref() {
                    if ('@'..='~').contains(&f) {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '\r' {
            out.clear();
            continue;
        }
        if !c.is_control() {
            out.push(c);
        }
    }
    out.trim().chars().take(160).collect()
}

/// Whether two paths name one file (by the file's identity, not by how the path is spelled).
pub fn same_file(a: &Path, b: &Path) -> bool {
    same_file::is_same_file(a, b).unwrap_or(false)
}

/// Whether a running `claude.exe` is of the native install: one of `programs` (the one first on
/// the PATH, `~/.local/bin/claude.exe`), by file identity, or a file of the versions folder, by
/// the canonical path.
pub fn is_native(image: &Path, programs: &[PathBuf], versions: &Path) -> bool {
    programs.iter().any(|p| same_file(image, p))
        || std::fs::canonicalize(image)
            .ok()
            .zip(std::fs::canonicalize(versions).ok())
            .is_some_and(|(image, versions)| image.starts_with(versions))
}

/// The processes of the native install that run now ([`is_native`]). The desktop app's own copy
/// (and the desktop app, also `claude.exe`) runs from elsewhere and does not count. A
/// `claude.exe` whose file cannot be read (another user's, an elevated one) counts: it may hold
/// the file. A scan that could not be made counts as one: what runs is not known.
pub fn native_running(programs: Vec<PathBuf>, versions: PathBuf) -> Vec<String> {
    native_of(processes(PROGRAM), &programs, &versions)
}

/// [`native_running`] for a scan's result; `None`, the scan failed.
fn native_of(found: Option<Vec<(u32, Option<PathBuf>)>>, programs: &[PathBuf], versions: &Path) -> Vec<String> {
    let Some(found) = found else { return vec![UNLISTED.to_string()] };
    found
        .into_iter()
        .filter(|(_, image)| image.as_deref().is_none_or(|image| is_native(image, programs, versions)))
        .map(|(pid, image)| match image {
            Some(_) => format!("process {pid}"),
            None => format!("process {pid}, whose file could not be read"),
        })
        .collect()
}

/// Shown for the running processes when they could not be listed.
pub const UNLISTED: &str = "processes that could not be listed";

/// Every process with this file name, with its image file when it can be read; `None` when the
/// processes could not be listed.
#[cfg(windows)]
pub(super) fn processes(name: &str) -> Option<Vec<(u32, Option<PathBuf>)>> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let mut out = Vec::new();
    // SAFETY: TH32CS_SNAPPROCESS ignores the second argument; the handle is checked and closed.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
        return None;
    }
    let mut p = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: the snapshot is open and `p` has its size set.
    let mut ok = unsafe { Process32FirstW(snapshot, &mut p) };
    while ok != 0 {
        let end = p.szExeFile.iter().position(|&c| c == 0).unwrap_or(p.szExeFile.len());
        if String::from_utf16_lossy(&p.szExeFile[..end]).eq_ignore_ascii_case(name) {
            let pid = p.th32ProcessID;
            // SAFETY: a query-only handle, closed below; the buffer holds `len` u16s.
            let image = unsafe {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if h.is_null() {
                    None
                } else {
                    let mut buf = vec![0u16; 32_768];
                    let mut len = buf.len() as u32;
                    let got = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
                    CloseHandle(h);
                    (got != 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize])))
                }
            };
            out.push((pid, image));
        }
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snapshot, &mut p) };
    }
    // SAFETY: the snapshot handle is ours, closed once.
    unsafe { CloseHandle(snapshot) };
    Some(out)
}

/// Unix: every process whose program file is the native install's (its program file read, not
/// its name: started through `~/.local/bin/claude` a version file runs as `claude`, started
/// directly as its version), and, as `None`, those named `name` whose file cannot be read
/// (another user's). This process is left out. `None` when the process list cannot be read.
#[cfg(unix)]
pub(super) fn processes(name: &str) -> Option<Vec<(u32, Option<PathBuf>)>> {
    use claude_switch_core::procfs;
    let mine = std::process::id();
    let found = procfs::pids()
        .ok()?
        .into_iter()
        .filter(|&pid| pid != mine)
        .filter_map(|pid| match procfs::exe(pid) {
            Ok(image) => Some((pid, Some(image))),
            // A process that has ended but is not yet reaped has no file either, and holds none.
            Err(_) => {
                let stat = procfs::stat(pid).ok()?;
                (stat.name == name && !stat.ended()).then_some((pid, None))
            }
        })
        .collect();
    Some(found)
}

#[cfg(not(any(windows, unix)))]
pub(super) fn processes(_name: &str) -> Option<Vec<(u32, Option<PathBuf>)>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The count spawn's check rests on: no thread of a process that is not there is let go, so
    /// an installer none of whose threads could be resumed is ended, not left suspended.
    #[cfg(windows)]
    #[test]
    fn no_thread_is_let_go_of_a_process_that_is_not_there() {
        assert_eq!(tree::resume(u32::MAX - 3), 0);
    }

    #[test]
    fn an_output_line_is_shown_without_its_escapes_and_only_as_far_as_its_last_return() {
        assert_eq!(clean("\u{1b}[32m✔\u{1b}[0m Installed 2.1.335"), "✔ Installed 2.1.335");
        assert_eq!(clean("Downloading 10%\rDownloading 55%"), "Downloading 55%");
        assert_eq!(clean(&"x".repeat(400)).len(), 160);
    }

    #[cfg(unix)]
    #[test]
    fn a_frozen_installer_is_in_its_group_held_still_and_ended_with_it() {
        // sh starts sleep: the installer and a process of its own, both in the group.
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30; true"]);
        let (mut child, job) = tree::spawn(&mut command).unwrap();
        let job = job.expect("the installer leads its group");
        let until = Instant::now() + Duration::from_secs(10);
        let members = || tree::members(&job).expect("/proc is readable");
        while members().len() < 2 {
            assert!(Instant::now() < until, "sleep started in the group");
            std::thread::sleep(Duration::from_millis(20));
        }
        let (frozen, held) = tree::freeze(Some(&job), child.id());
        assert!(held, "seen held still");
        assert!(members().iter().all(|&(_, stopped)| stopped), "all held still");
        frozen.release(true);
        assert!(members().iter().all(|&(_, stopped)| !stopped), "all let go");
        tree::end(&mut child, Some(&job));
        assert!(child.try_wait().unwrap().is_some());
        let until = Instant::now() + Duration::from_secs(10);
        while !members().is_empty() {
            assert!(Instant::now() < until, "sleep ended with the group");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Processes that could not be listed may hold the file: the check refuses, as for a
    /// running one.
    #[test]
    fn a_process_list_that_could_not_be_read_counts_as_running() {
        let (programs, versions) = (vec![PathBuf::from("claude")], PathBuf::from("versions"));
        assert_eq!(native_of(None, &programs, &versions), vec![UNLISTED.to_string()]);
        assert!(native_of(Some(Vec::new()), &programs, &versions).is_empty());
    }

    /// A program of the versions folder runs, under its version's name: it is found by its file.
    #[cfg(unix)]
    #[test]
    fn a_running_kept_version_is_found_by_its_file_and_another_program_is_not() {
        let dir = crate::testing::Scratch::created("cs-cc-running");
        let versions = dir.join("versions");
        std::fs::create_dir_all(&versions).unwrap();
        let kept = versions.join("2.1.333");
        // dash, not sleep: Ubuntu 26.04's sleep is uutils' coreutils, one program for every
        // tool, which will not run under a name that is no tool's. dash runs under any name and
        // waits here on its input, which stays open until it is ended.
        // Copied by `cp`, not by this process: a file this process held open for writing can be
        // "text file busy" to start (see `testing::write_program`).
        assert!(Command::new("cp").arg("/bin/dash").arg(&kept).status().unwrap().success());
        let programs = vec![dir.join("bin").join(PROGRAM)];
        let mut running = Command::new(&kept).args(["-c", "read line"]).stdin(Stdio::piped()).spawn().unwrap();
        let mut other = Command::new("sleep").arg("30").spawn().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        // Waits for this process itself: other tests start and end programs named `claude` meanwhile.
        let mine = format!("process {}", running.id());
        let found = loop {
            let now = native_running(programs.clone(), versions.clone());
            if now.contains(&mine) || Instant::now() >= until {
                break now;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let _ = (running.kill(), other.kill(), running.wait(), other.wait());
        assert!(found.contains(&format!("process {}", running.id())), "{found:?}");
        assert!(!found.contains(&format!("process {}", other.id())), "{found:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_frozen_installer_is_in_its_job_held_still_and_ended_with_it() {
        use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread};
        // cmd starts ping: the installer and a process of its own, both in the job.
        let mut command = Command::new("cmd");
        command.args(["/c", "ping -n 30 127.0.0.1 >NUL"]);
        let (mut child, job) = tree::spawn(&mut command).unwrap();
        assert!(job.is_some(), "the installer was put in its job");
        let until = Instant::now() + Duration::from_secs(10);
        while tree::job_pids(job.as_ref(), child.id()).len() < 2 {
            assert!(Instant::now() < until, "ping started in the job");
            std::thread::sleep(Duration::from_millis(20));
        }
        let (frozen, _) = tree::freeze(job.as_ref(), child.id());
        assert!(frozen.0.len() >= 2, "the threads of both processes are held");
        for &h in &frozen.0 {
            // SAFETY: a thread handle the freeze holds. Suspending again returns the earlier
            // count: at least one, it was held; then the extra hold is taken back.
            let before = unsafe { SuspendThread(h) };
            unsafe { ResumeThread(h) };
            assert!(before != u32::MAX && before >= 1, "suspended ({before})");
            assert!(tree::settled(h), "its context reads (it has stopped)");
        }
        frozen.release(true);
        tree::end(&mut child, job.as_ref());
        assert!(child.try_wait().unwrap().is_some());
        let until = Instant::now() + Duration::from_secs(10);
        while tree::job_pids(job.as_ref(), child.id()).len() > 1 {
            assert!(Instant::now() < until, "ping ended with the job");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
