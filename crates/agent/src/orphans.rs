//! Ending what the agent started when its process ends in any way, killed outright included: for
//! the headless binary, which another program may kill (docs/NATIVE-AGENT-HEADLESS.md). The window
//! does not turn it on.
//!
//! - **Windows:** the process puts itself in a Job Object that ends everything in it when its
//!   last handle closes, which is when the process is gone.
//! - **Unix:** a small second process waits on a pipe only this process writes to. Every shell and
//!   MCP server leads a process group of its own and reports it before it runs its program;
//!   when the pipe closes, the groups that were not reported ended are killed.

/// Turns it on. On Unix it forks, so it must be called before any thread is started.
pub fn end_with_this_process() -> Result<(), String> {
    imp::start()
}

/// Calls `gone` once the process that started this one has ended. Nothing is watched when that
/// cannot be told (it had already ended, say).
pub fn when_parent_ends(gone: impl FnOnce() + Send + 'static) {
    imp::watch_parent(gone);
}

#[cfg(unix)]
pub(crate) use imp::{ended, register};

#[cfg(unix)]
mod imp {
    use std::collections::BTreeSet;
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;
    use std::sync::atomic::{AtomicI32, Ordering};

    /// The pipe's write end; -1 while this is off.
    static REPORT: AtomicI32 = AtomicI32::new(-1);
    const RECORD: usize = 5;

    fn record(tag: u8, pgid: i32) -> [u8; RECORD] {
        let b = pgid.to_ne_bytes();
        [tag, b[0], b[1], b[2], b[3]]
    }

    fn write(fd: i32, bytes: &[u8; RECORD]) {
        // SAFETY: a plain write of a local buffer; five bytes go into a pipe whole or not at all.
        unsafe { libc::write(fd, bytes.as_ptr().cast(), RECORD) };
    }

    /// Makes `cmd`, which will lead a process group, report itself between the fork and its program.
    pub(crate) fn register(cmd: &mut Command) {
        let fd = REPORT.load(Ordering::Relaxed);
        if fd < 0 {
            return;
        }
        // SAFETY: the closure makes only async-signal-safe calls, on memory of its own.
        unsafe {
            cmd.pre_exec(move || {
                write(fd, &record(b'+', libc::getpid()));
                Ok(())
            });
        }
    }

    /// The group is gone; its number may be another's from now on.
    pub(crate) fn ended(pgid: i32) {
        let fd = REPORT.load(Ordering::Relaxed);
        if fd >= 0 {
            write(fd, &record(b'-', pgid));
        }
    }

    pub fn start() -> Result<(), String> {
        let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        let mut fds = [0i32; 2];
        // SAFETY: plain system calls; the process has one thread (the caller's promise), so the
        // forked copies may run ordinary code.
        unsafe {
            if libc::pipe(fds.as_mut_ptr()) != 0 {
                return Err(failed("Cannot make a pipe"));
            }
            for fd in fds {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            match libc::fork() {
                -1 => return Err(failed("Cannot start the helper process")),
                0 => {
                    // Twice, so the helper is no child of this process: whoever ends this
                    // process with all its children leaves the helper to do its work.
                    if libc::fork() == 0 {
                        libc::close(fds[1]);
                        reap(fds[0]);
                    }
                    libc::_exit(0);
                }
                first => {
                    let mut status = 0;
                    libc::waitpid(first, &mut status, 0);
                    libc::close(fds[0]);
                }
            }
        }
        REPORT.store(fds[1], Ordering::Relaxed);
        Ok(())
    }

    /// The helper: keeps the groups that run, and kills them when the pipe closes.
    fn reap(fd: i32) -> ! {
        // SAFETY: plain system calls in a process with one thread.
        unsafe {
            // A session of its own: no Ctrl+C from the terminal, no kill of the caller's group.
            libc::setsid();
            let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
            for std in 0..3 {
                if null >= 0 {
                    libc::dup2(null, std);
                } else {
                    libc::close(std);
                }
            }
            if null > 2 {
                libc::close(null);
            }
            libc::chdir(c"/".as_ptr());
        }
        let mut groups = BTreeSet::new();
        let mut buf = [0u8; RECORD];
        let mut have = 0;
        loop {
            // SAFETY: reads into the rest of a local buffer.
            let n = unsafe { libc::read(fd, buf[have..].as_mut_ptr().cast(), RECORD - have) };
            if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            if n <= 0 {
                break;
            }
            have += n as usize;
            if have < RECORD {
                continue;
            }
            have = 0;
            let pgid = i32::from_ne_bytes([buf[1], buf[2], buf[3], buf[4]]);
            if buf[0] == b'+' {
                groups.insert(pgid);
            } else {
                groups.remove(&pgid);
            }
        }
        for pgid in groups.into_iter().filter(|g| *g > 1) {
            // SAFETY: a group one of this program's commands led.
            unsafe { libc::killpg(pgid, libc::SIGKILL) };
        }
        // SAFETY: ends the helper without running this process's exit handlers.
        unsafe { libc::_exit(0) }
    }

    pub fn watch_parent(gone: impl FnOnce() + Send + 'static) {
        // SAFETY: getppid takes nothing and cannot fail.
        let parent = unsafe { libc::getppid() };
        if parent <= 1 {
            return;
        }
        std::thread::spawn(move || {
            // SAFETY: as above.
            while unsafe { libc::getppid() } == parent {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            gone();
        });
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    pub fn start() -> Result<(), String> {
        let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        // SAFETY: plain Win32 calls, each checked. The job's handle is left open on purpose: it
        // closes with the process, which is what ends the rest of the job.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(failed("Cannot make a Job Object"));
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 || AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
                let why = failed("Cannot use a Job Object");
                CloseHandle(job);
                return Err(why);
            }
        }
        Ok(())
    }

    /// When the process started, in the system's ticks.
    fn started(process: HANDLE) -> Option<u64> {
        let [mut created, mut a, mut b, mut c] = [FILETIME::default(); 4];
        // SAFETY: writes into four local values.
        let ok = unsafe { GetProcessTimes(process, &mut created, &mut a, &mut b, &mut c) };
        (ok != 0).then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    fn parent_id() -> Option<u32> {
        // SAFETY: a snapshot handle checked, read with a correctly sized entry, and closed.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut found = None;
            let mut more = Process32FirstW(snapshot, &mut entry) != 0;
            while more && found.is_none() {
                found = (entry.th32ProcessID == std::process::id()).then_some(entry.th32ParentProcessID);
                more = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            found.filter(|p| *p != 0)
        }
    }

    pub fn watch_parent(gone: impl FnOnce() + Send + 'static) {
        let Some(pid) = parent_id() else { return };
        // SAFETY: opened for waiting only; checked.
        let parent = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if parent.is_null() {
            return;
        }
        // A number used again: the process that has it now started after this one.
        // SAFETY: the pseudo handle of this process is always valid.
        let older =
            matches!((started(parent), started(unsafe { GetCurrentProcess() })), (Some(p), Some(me)) if p <= me);
        if !older {
            // SAFETY: closed once.
            unsafe { CloseHandle(parent) };
            return;
        }
        let parent = parent as usize;
        std::thread::spawn(move || {
            let parent = parent as HANDLE;
            // SAFETY: the handle is this thread's alone; closed once.
            let ended = unsafe { WaitForSingleObject(parent, INFINITE) } == WAIT_OBJECT_0;
            unsafe { CloseHandle(parent) };
            if ended {
                gone();
            }
        });
    }
}
