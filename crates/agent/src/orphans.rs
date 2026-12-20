//! Ending what the agent started when its process ends in any way, killed outright included: for
//! the headless binary, which another program may kill (docs/NATIVE-AGENT-HEADLESS.md). The window
//! does not turn it on.
//!
//! - **Windows:** the process puts itself in a Job Object that ends everything in it when its
//!   last handle closes, which is when the process is gone.
//! - **Unix:** a small second process (the helper) waits on a pipe only this process writes to. Every
//!   shell and MCP server leads a process group of its own and is put on the helper's list before
//!   it runs its program; one that cannot be put there is not started. Its owner
//!   (`tools::bash::tree::Tree`) takes it off the list before it reaps it, while the number is still
//!   its own. When the pipe closes, the groups still on the list are killed.

/// Turns it on. On Unix it forks, so it must be called before any thread is started. An error means
/// that nothing would be ended: do not start work then.
pub fn end_with_this_process() -> Result<(), String> {
    imp::start()
}

/// The process that started this one, taken hold of as early as possible: a later look could not
/// tell its end from another process with its number.
pub enum Parent {
    Running(imp::Parent),
    /// It had ended already.
    Gone,
    /// It cannot be watched, and why.
    Unknown(String),
}

impl Parent {
    /// Call it first thing.
    pub fn capture() -> Parent {
        imp::parent()
    }

    /// Calls `gone` once it has ended, at once when it already has.
    pub fn when_it_ends(self, gone: impl FnOnce() + Send + 'static) {
        match self {
            Parent::Running(parent) => {
                std::thread::spawn(move || {
                    if parent.wait() {
                        gone();
                    }
                });
            }
            Parent::Gone => gone(),
            Parent::Unknown(_) => {}
        }
    }
}

#[cfg(unix)]
pub(crate) use imp::Registration;
#[cfg(all(unix, any(test, feature = "fake")))]
pub use imp::{left, report_to};

#[cfg(unix)]
mod imp {
    use std::collections::BTreeMap;
    use std::io::Error;
    use std::os::unix::process::CommandExt as _;
    use std::process::Command;
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

    /// The pipe's write end; -1 while this is off.
    static REPORT: AtomicI32 = AtomicI32::new(-1);
    static NEXT: AtomicU32 = AtomicU32::new(1);
    const RECORD: usize = 9;
    type Record = [u8; RECORD];

    /// `+` (a group started) or `-` (it is over), the registration, the group.
    fn record(tag: u8, registration: u32, pgid: i32) -> Record {
        let mut r = [tag; RECORD];
        r[1..5].copy_from_slice(&registration.to_ne_bytes());
        r[5..].copy_from_slice(&pgid.to_ne_bytes());
        r
    }

    fn write(fd: i32, bytes: &Record) -> bool {
        // SAFETY: a plain write of a local buffer; nine bytes go into a pipe whole or not at all.
        unsafe { libc::write(fd, bytes.as_ptr().cast(), RECORD) == RECORD as isize }
    }

    /// A process's place on the helper's list, from before it starts until this is dropped. It
    /// goes by a number of its own, since a start that fails never tells its process id.
    pub(crate) struct Registration(u32);

    impl Registration {
        /// Makes `cmd`, which will lead a process group, register between the fork and its
        /// program. When it cannot, the program is not run.
        pub(crate) fn new(cmd: &mut Command) -> Registration {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let fd = REPORT.load(Ordering::Relaxed);
            if fd >= 0 {
                // SAFETY: the closure makes only async-signal-safe calls, on memory of its own.
                unsafe {
                    cmd.pre_exec(move || {
                        // A helper that is gone must be an error here, not a signal's silent end.
                        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
                        let told = write(fd, &record(b'+', id, libc::getpid()));
                        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                        if told { Ok(()) } else { Err(Error::from_raw_os_error(libc::EPIPE)) }
                    });
                }
            }
            Registration(id)
        }
    }

    impl Drop for Registration {
        fn drop(&mut self) {
            let fd = REPORT.load(Ordering::Relaxed);
            if fd >= 0 {
                // Without a helper there is no list to take it off.
                write(fd, &record(b'-', self.0, 0));
            }
        }
    }

    /// The helper's list.
    #[derive(Default)]
    struct List(BTreeMap<u32, i32>);

    impl List {
        fn read(&mut self, r: &Record) {
            let registration = u32::from_ne_bytes([r[1], r[2], r[3], r[4]]);
            let pgid = i32::from_ne_bytes([r[5], r[6], r[7], r[8]]);
            if r[0] == b'+' {
                self.0.insert(registration, pgid);
            } else {
                self.0.remove(&registration);
            }
        }
    }

    /// For tests: registers with `fd` in place of a helper.
    #[cfg(any(test, feature = "fake"))]
    pub fn report_to(fd: i32) {
        REPORT.store(fd, Ordering::Relaxed);
    }

    /// For tests: the groups a helper that read `bytes` would kill.
    #[cfg(any(test, feature = "fake"))]
    pub fn left(bytes: &[u8]) -> Vec<i32> {
        let mut list = List::default();
        for r in bytes.as_chunks::<RECORD>().0 {
            list.read(r);
        }
        list.0.into_values().collect()
    }

    fn pipe() -> Result<[i32; 2], String> {
        let mut fds = [0i32; 2];
        // SAFETY: plain system calls on a local array.
        unsafe {
            if libc::pipe(fds.as_mut_ptr()) != 0 {
                return Err(format!("Cannot make a pipe: {}", Error::last_os_error()));
            }
            for fd in fds {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        Ok(fds)
    }

    /// `read`, again after an interruption.
    fn read(fd: i32, buf: &mut [u8]) -> isize {
        loop {
            // SAFETY: reads into a buffer of the length given.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n >= 0 || Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return n;
            }
        }
    }

    pub fn start() -> Result<(), String> {
        // An inherited SIG_IGN would let the kernel reap children automatically. Tree needs
        // each group leader to stay waitable until it has ended the group and unregistered it.
        // SAFETY: this runs before threads or children exist, with a local action buffer.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = libc::SIG_DFL;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()) != 0 {
                return Err(format!("Cannot set child process handling: {}", Error::last_os_error()));
            }
        }
        let reports = pipe()?;
        let ready = pipe()?;
        // SAFETY: plain system calls; the process has one thread (the caller's promise), so the
        // forked copies may run ordinary code.
        let forked = unsafe {
            match libc::fork() {
                -1 => Err(Error::last_os_error().to_string()),
                0 => {
                    // Twice, so the helper is no child of this process: whoever ends this
                    // process with all its children leaves the helper to do its work.
                    match libc::fork() {
                        -1 => libc::_exit(1),
                        0 => {
                            libc::close(reports[1]);
                            libc::close(ready[0]);
                            reap(reports[0], ready[1])
                        }
                        _ => libc::_exit(0),
                    }
                }
                first => {
                    let mut status = 0;
                    while libc::waitpid(first, &mut status, 0) < 0
                        && Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                    {}
                    if status == 0 { Ok(()) } else { Err("it could not be forked".to_owned()) }
                }
            }
        };
        // SAFETY: closes this process's copies of the helper's ends.
        unsafe {
            libc::close(reports[0]);
            libc::close(ready[1]);
        }
        // The helper says when it is up; the pipe closes without a word when it is not.
        let up = forked.and_then(|()| match read(ready[0], &mut [0u8; 1]) {
            1 => Ok(()),
            _ => Err("it ended at once".to_owned()),
        });
        // SAFETY: closed once.
        unsafe { libc::close(ready[0]) };
        if let Err(why) = up {
            // SAFETY: closed once; there is nobody to read it.
            unsafe { libc::close(reports[1]) };
            return Err(format!("The helper process that ends this job's commands did not start: {why}"));
        }
        REPORT.store(reports[1], Ordering::Relaxed);
        Ok(())
    }

    /// The helper: keeps the list, and kills what is on it when the pipe closes.
    fn reap(fd: i32, ready: i32) -> ! {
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
            libc::write(ready, c"R".as_ptr().cast(), 1);
            libc::close(ready);
        }
        let mut list = List::default();
        let mut buf = [0u8; RECORD];
        let mut have = 0;
        loop {
            let n = read(fd, &mut buf[have..]);
            if n <= 0 {
                break;
            }
            have += n as usize;
            if have == RECORD {
                list.read(&buf);
                have = 0;
            }
        }
        for pgid in list.0.into_values().filter(|g| *g > 1) {
            // SAFETY: a group one of this program's commands led.
            unsafe { libc::killpg(pgid, libc::SIGKILL) };
        }
        // SAFETY: ends the helper without running this process's exit handlers.
        unsafe { libc::_exit(0) }
    }

    pub struct Parent(i32);

    fn parent_id() -> i32 {
        // SAFETY: getppid takes nothing and cannot fail.
        unsafe { libc::getppid() }
    }

    pub fn parent() -> super::Parent {
        match parent_id() {
            // The system's first process: what started this one, or who took it over when that
            // ended. Nothing tells the two apart.
            id if id <= 1 => super::Parent::Unknown("the system started it, or what did had ended".into()),
            id => super::Parent::Running(Parent(id)),
        }
    }

    impl Parent {
        pub fn wait(self) -> bool {
            // A process is given another parent the moment its own ends, so no number is confused.
            while parent_id() == self.0 {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            true
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io::Error;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    };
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
        let failed = |what: &str| format!("{what}: {}", Error::last_os_error());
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

    /// Its handle, held from the capture on: the number cannot become another's meanwhile.
    pub struct Parent(OwnedHandle);

    pub fn parent() -> super::Parent {
        let Some(id) = parent_id() else { return super::Parent::Unknown("the system does not name it".into()) };
        // SAFETY: opened for waiting only; checked, then owned here alone.
        let parent = unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
            if h.is_null() {
                let e = Error::last_os_error();
                return if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                    super::Parent::Gone
                } else {
                    super::Parent::Unknown(e.to_string())
                };
            }
            OwnedHandle::from_raw_handle(h)
        };
        // SAFETY: the pseudo handle of this process is always valid.
        let me = started(unsafe { GetCurrentProcess() });
        match (started(parent.as_raw_handle()), me) {
            (Some(p), Some(me)) if p <= me => super::Parent::Running(Parent(parent)),
            // The number was given again: what has it now started after this process.
            (Some(_), Some(_)) => super::Parent::Gone,
            _ => super::Parent::Unknown("its start time cannot be read".into()),
        }
    }

    impl Parent {
        pub fn wait(self) -> bool {
            // SAFETY: the handle is owned by `self`.
            unsafe { WaitForSingleObject(self.0.as_raw_handle(), INFINITE) == WAIT_OBJECT_0 }
        }
    }
}
