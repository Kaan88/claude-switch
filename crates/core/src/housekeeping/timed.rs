//! A command with a time limit, ended together with everything it started: Git starts filters,
//! helpers and, on Windows, itself once more behind a wrapper.

use std::io::{self, Read as _};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long one Git command may take. The window waits for a removal, so this ends the wait.
pub(super) const GIT_LIMIT: Duration = Duration::from_secs(30);

/// More than any list Housekeeping asks for.
const MOST: u64 = 64 * 1024 * 1024;

pub(super) fn output(command: &mut Command, limit: Duration) -> io::Result<Output> {
    output_checked(command, limit, &|| false)
}

pub(super) fn output_checked(
    command: &mut Command,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Output> {
    let stopped = || io::Error::new(io::ErrorKind::Interrupted, "Git stopped because Housekeeping was cancelled");
    if cancelled() {
        return Err(stopped());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let deadline = Instant::now() + limit;
    let mut child = command.spawn()?;
    let tree = match Tree::new(&child) {
        Ok(tree) => tree,
        Err(e) => {
            let _ = child.kill();
            return Err(e);
        }
    };
    let (out, err) = (reader(child.stdout.take()), reader(child.stderr.take()));
    let mut interrupted = false;
    let ended = (|| {
        let left = || deadline.saturating_duration_since(Instant::now());
        // A child may keep either pipe open without writing until the full timeout.
        let mut receive = |pipe: &mpsc::Receiver<io::Result<Vec<u8>>>| loop {
            if cancelled() {
                interrupted = true;
                return None;
            }
            match pipe.recv_timeout(left().min(Duration::from_millis(25))) {
                Ok(bytes) => return Some(bytes),
                Err(mpsc::RecvTimeoutError::Timeout) if !left().is_zero() => {}
                Err(_) => return None,
            }
        };
        let stdout = receive(&out)?;
        let stderr = receive(&err)?;
        loop {
            if cancelled() {
                interrupted = true;
                return None;
            }
            if let Some(status) = child.try_wait().transpose() {
                return Some((stdout, stderr, status));
            }
            if left().is_zero() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    })();
    let Some((stdout, stderr, status)) = ended else {
        tree.end();
        let _ = child.kill();
        // Reaped elsewhere: a process stuck in the system may not end at once.
        std::thread::spawn(move || child.wait());
        if interrupted {
            return Err(stopped());
        }
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("Git did not answer in {} seconds and was stopped", limit.as_secs()),
        ));
    };
    Ok(Output { status: status?, stdout: stdout?, stderr: stderr? })
}

fn reader(pipe: Option<impl io::Read + Send + 'static>) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = pipe.map_or(Ok(0), |pipe| pipe.take(MOST + 1).read_to_end(&mut bytes));
        let whole = read.and_then(|_| {
            if bytes.len() as u64 > MOST { Err(io::Error::other("Git answered too much")) } else { Ok(bytes) }
        });
        let _ = send.send(whole);
    });
    receive
}

/// The command and what it started.
#[cfg(unix)]
struct Tree(libc::pid_t);

#[cfg(unix)]
impl Tree {
    fn new(child: &Child) -> io::Result<Self> {
        Ok(Self(child.id() as libc::pid_t))
    }

    fn end(&self) {
        // SAFETY: signals the group made for this child, which was not reaped yet.
        unsafe { libc::kill(-self.0, libc::SIGKILL) };
    }
}

/// A job that ends its processes when its handle closes, so also when Switch ends.
#[cfg(windows)]
struct Tree(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl Tree {
    fn new(child: &Child) -> io::Result<Self> {
        use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        // SAFETY: a new unnamed job; the handle is checked and then owned.
        let job = unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(raw)
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is the structure this class takes, with its size; both handles are live.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            ) != 0
                && AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) != 0
        };
        // One that ended already cannot join a job, and needs none.
        let error = io::Error::last_os_error();
        if set || ended(child) { Ok(Self(job)) } else { Err(error) }
    }

    fn end(&self) {
        use std::os::windows::io::AsRawHandle as _;
        // SAFETY: the job is live and holds only this command's processes.
        unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}

#[cfg(windows)]
fn ended(child: &Child) -> bool {
    use std::os::windows::io::AsRawHandle as _;
    // SAFETY: the child's handle is live.
    unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(child.as_raw_handle(), 0) == 0 }
}
