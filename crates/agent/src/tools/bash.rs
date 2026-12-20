//! Bash: one shell command in the tab's folder. PowerShell on Windows (`pwsh` when found, else
//! Windows PowerShell), `bash` elsewhere (`sh` without it). The whole process tree is ended on a
//! timeout or when the turn is stopped: a process group on Unix, a Job Object on Windows.

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::{Context, Output, number, string};

pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const MAX_TIMEOUT_MS: u64 = 600_000;
pub const MAX_OUTPUT: usize = 30_000;

pub const NAME: &str = "Bash";
/// The input field that asks to run a command outside auto mode's sandbox.
pub const OUTSIDE: &str = "outside_sandbox";

/// Whether the call asks to run outside the sandbox: `true`, or anything but a plain no, so the
/// decision to ask and the run read it the same way and a doubtful value asks.
pub fn outside(input: &Value) -> bool {
    match &input[OUTSIDE] {
        Value::Bool(b) => *b,
        Value::String(s) => !matches!(s.trim().to_ascii_lowercase().as_str(), "" | "false" | "no" | "0"),
        Value::Null => false,
        _ => true,
    }
}

const SANDBOX_NOTE: &str = " When the user has the tab in auto mode, commands run in a sandbox without asking: \
     only the working folder and the temporary folders can be written, and the network is off unless the user \
     allowed it. If a command fails because of the sandbox, run it again with outside_sandbox set to true and \
     say why in description; the user is asked first.";

pub fn description() -> &'static str {
    static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TEXT.get_or_init(|| {
        let base = if cfg!(windows) {
            "Runs a PowerShell command on Windows in the working folder (the tool keeps the name Bash). \
             Use PowerShell syntax, not bash. timeout is in milliseconds (default 120000, at most 600000). \
             Output over 30000 characters is cut in the middle. Use Read, Grep and Glob, not commands, to \
             read and search files."
        } else {
            "Runs a bash command in the working folder. timeout is in milliseconds (default 120000, at most \
             600000). Output over 30000 characters is cut in the middle. Use Read, Grep and Glob, not \
             commands, to read and search files."
        };
        // Said where a sandbox exists, the same in and out of auto mode, so the tool list stays
        // the same when the user flips it.
        if crate::sandbox::available().is_ok() { format!("{base}{SANDBOX_NOTE}") } else { base.to_owned() }
    })
    .as_str()
}

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "The command to run"},
            "timeout": {"type": "integer", "description": "Milliseconds before it is ended (at most 600000)"},
            "description": {"type": "string", "description": "What the command does, in a few words"},
            "run_in_background": {
                "type": "boolean",
                "description": "Start it and answer at once with an ID; read its output with BashOutput, end it with KillShell"
            },
            "outside_sandbox": {
                "type": "boolean",
                "description": "In auto mode only: run outside the sandbox; the user is asked first"
            }
        },
        "required": ["command"],
        "additionalProperties": false
    })
}

/// Runs the command. Dropping the future ends the process tree.
pub async fn run(
    cx: &Context,
    request_id: &str,
    input: &serde_json::Map<String, Value>,
    env_remove: &[String],
) -> Output {
    let command = string(input, "command").ok_or("command is required.")?.to_string();
    let sandbox = cx.sandbox_for(request_id, input)?;
    if super::flag(input, "run_in_background") == Some(true) {
        return cx.shells.start(cx, &command, string(input, "description"), env_remove, sandbox.as_ref());
    }
    let timeout =
        Duration::from_millis(number(input, "timeout").unwrap_or(DEFAULT_TIMEOUT_MS).clamp(1_000, MAX_TIMEOUT_MS));
    let mut cmd = prepared(cx, &command, env_remove, sandbox.as_ref())?;
    let (reader, writer) = std::io::pipe().map_err(|e| format!("Cannot start the shell: {e}"))?;
    let writer2 = writer.try_clone().map_err(|e| format!("Cannot start the shell: {e}"))?;
    cmd.stdout(writer).stderr(writer2);
    // Takes the command, and with it the pipe's write ends: only the child holds them now.
    let (tree, _) = tree::Tree::spawn(cmd, sandbox.is_some()).map_err(|e| format!("Cannot start the shell: {e}"))?;
    let guard = Arc::new(tree);
    // Ends the tree when this future is dropped (the turn was stopped), though the waiter holds it too.
    let _end_on_drop = EndOnDrop(guard.clone());
    let output = Arc::new(Mutex::new(Vec::new()));
    let collect = {
        let output = output.clone();
        let mut reader = reader;
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                output.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        })
    };
    let waiter = {
        let guard = guard.clone();
        tokio::task::spawn_blocking(move || guard.wait())
    };
    let status = match tokio::time::timeout(timeout, waiter).await {
        Ok(Ok(status)) => Some(status),
        _ => None,
    };
    // Whatever the shell left running is ended with it, so the output pipe closes.
    guard.end();
    let _ = tokio::task::spawn_blocking(move || collect.join()).await;
    let bytes = std::mem::take(&mut *output.lock().unwrap());
    let text = middle_cut(String::from_utf8_lossy(&bytes).into_owned(), MAX_OUTPUT);
    match status {
        None => Err(format!("{text}\n\nThe command did not finish in {} seconds and was ended.", timeout.as_secs())),
        Some(Ok(0)) => Ok(if text.trim().is_empty() { "(no output)".into() } else { text }),
        Some(Ok(code)) => Err(format!("{text}\n\nExit code {code}")),
        Some(Err(e)) => Err(format!("{text}\n\nThe command could not be waited for: {e}")),
    }
}

struct EndOnDrop(Arc<tree::Tree>);

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// The shell for `command` in the tab's folder, with no input, the session's variables taken out,
/// and inside `sandbox` when there is one.
pub(crate) fn prepared(
    cx: &Context,
    command: &str,
    env_remove: &[String],
    sandbox: Option<&crate::sandbox::Sandbox>,
) -> Result<Command, String> {
    let mut cmd = shell(command);
    cmd.current_dir(&cx.cwd).stdin(Stdio::null());
    for key in env_remove {
        cmd.env_remove(key);
    }
    match sandbox {
        Some(s) => crate::sandbox::command(s, cmd),
        None => Ok(cmd),
    }
}

pub(crate) fn shell(command: &str) -> Command {
    #[cfg(windows)]
    {
        let program = if which("pwsh.exe") { "pwsh.exe" } else { "powershell.exe" };
        let mut c = Command::new(program);
        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8\n\
             {command}\n\
             if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}"
        );
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &script]);
        c
    }
    #[cfg(not(windows))]
    {
        let program = if which("bash") { "bash" } else { "sh" };
        let mut c = Command::new(program);
        c.args(["-c", command]);
        c
    }
}

/// The shell the Bash tool runs, as the system prompt names it.
pub fn shell_name() -> &'static str {
    if cfg!(windows) {
        if which("pwsh.exe") { "PowerShell 7 (pwsh)" } else { "Windows PowerShell 5.1" }
    } else if which("bash") {
        "bash"
    } else {
        "sh"
    }
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

/// Keeps the start and the end, which is where a command's useful output usually is.
pub fn middle_cut(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let half = max / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n\n[... {} characters cut ...]\n\n{}", &text[..head], tail - head, &text[tail..])
}

/// The ends of a started process's pipes, where it was given any.
pub(crate) struct Pipes {
    pub stdin: Option<std::process::ChildStdin>,
    pub stdout: Option<std::process::ChildStdout>,
    pub stderr: Option<std::process::ChildStderr>,
}

impl Pipes {
    fn of(child: &mut std::process::Child) -> Pipes {
        Pipes { stdin: child.stdin.take(), stdout: child.stdout.take(), stderr: child.stderr.take() }
    }
}

#[cfg(unix)]
pub(crate) mod tree {
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    use std::process::{Child, Command, ExitStatus};
    use std::sync::Mutex;

    use crate::orphans::Registration;

    /// A process and what it starts: it leads a process group of its own, and ending the group
    /// ends them. The group's number is the process's, which the system gives to nobody else until
    /// the process is reaped; so it is signalled, taken off the helper's list and only then
    /// reaped, once, under one lock.
    pub struct Tree {
        pgid: i32,
        owned: Mutex<Option<(Child, Registration)>>,
    }

    impl Tree {
        /// Starts `cmd` and what it starts in a process group of their own. The sandbox is MXC's
        /// on Windows only; here nothing is to be done for it.
        pub fn spawn(mut cmd: Command, _sandboxed: bool) -> std::io::Result<(Tree, super::Pipes)> {
            cmd.process_group(0);
            // Dropped, and so taken off the list, when the start fails.
            let registration = Registration::new(&mut cmd);
            let mut child = cmd.spawn()?;
            let pipes = super::Pipes::of(&mut child);
            Ok((Tree { pgid: child.id() as i32, owned: Mutex::new(Some((child, registration))) }, pipes))
        }

        /// Waits for the process, then ends what it left running.
        pub fn wait(&self) -> std::io::Result<i32> {
            loop {
                {
                    let mut owned = self.owned.lock().unwrap();
                    if owned.is_none() {
                        return Err(std::io::Error::other("ended"));
                    }
                    match self.exited() {
                        Ok(false) => {}
                        Ok(true) => {
                            let status =
                                self.finish(&mut owned).unwrap_or_else(|| Err(std::io::Error::other("ended")))?;
                            return Ok(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)));
                        }
                        Err(e) => {
                            // Reaped behind this program's back: the number may be another's now.
                            *owned = None;
                            return Err(e);
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        /// Whether the process has ended, leaving it unreaped.
        fn exited(&self) -> std::io::Result<bool> {
            // SAFETY: writes into a local value; a zeroed one reads as "nobody ended".
            unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
                if libc::waitid(libc::P_PID, self.pgid as libc::id_t, &mut info, options) != 0 {
                    let e = std::io::Error::last_os_error();
                    return if e.kind() == std::io::ErrorKind::Interrupted { Ok(false) } else { Err(e) };
                }
                Ok(info.si_pid() == self.pgid)
            }
        }

        fn finish(&self, owned: &mut Option<(Child, Registration)>) -> Option<std::io::Result<ExitStatus>> {
            let (mut child, registration) = owned.take()?;
            // SAFETY: the group of a child that is not reaped yet, so the number is still its own.
            unsafe { libc::killpg(self.pgid, libc::SIGKILL) };
            let _ = child.kill();
            drop(registration);
            Some(child.wait())
        }

        /// Ends the process and what it started. Again, or after [`Self::wait`], it does nothing.
        pub fn end(&self) {
            self.finish(&mut self.owned.lock().unwrap());
        }

        #[cfg(test)]
        pub fn owns(&self) -> bool {
            self.owned.lock().unwrap().is_some()
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            self.end();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn sh(script: &str) -> Tree {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            Tree::spawn(c, false).unwrap().0
        }

        /// The number of a group is signalled only while its leader is held: once waited for, a
        /// later end (or the drop) has nothing left to signal.
        #[test]
        fn a_finished_tree_is_let_go_of_once() {
            let tree = sh("exit 3");
            while !tree.exited().unwrap() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // SAFETY: signal 0 only asks. The ended process still holds its number.
            assert_eq!(unsafe { libc::kill(tree.pgid, 0) }, 0);
            assert!(tree.owns());
            assert_eq!(tree.wait().unwrap(), 3);
            assert!(!tree.owns());
            tree.end();
            assert!(tree.wait().is_err());
        }

        #[test]
        fn ending_tells_a_waiter() {
            let tree = sh("sleep 60");
            tree.end();
            assert!(!tree.owns() && tree.wait().is_err());
            assert_eq!(sh("kill -9 $$").wait().unwrap(), 137);
        }
    }
}

#[cfg(windows)]
pub(crate) mod tree {
    use std::io;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use std::os::windows::process::CommandExt as _;
    use std::process::{Child, Command};
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };

    /// The shell and everything it starts run in one Job Object, ended together.
    pub struct Tree {
        job: OwnedHandle,
        child: Mutex<Option<Child>>,
    }

    impl Tree {
        /// Starts `cmd` in the Job Object. A sandboxed command is MXC's launcher, which waits for one
        /// byte on its stdin before it starts its workload: the byte is written once the launcher is
        /// in the job, and the launcher does not run before it is.
        pub fn spawn(cmd: Command, sandboxed: bool) -> io::Result<(Tree, super::Pipes)> {
            let job = new_job()?;
            let mut child = spawn_assigned(cmd, job.as_raw_handle())?;
            let released = if sandboxed { crate::sandbox::windows::release_launcher(&mut child) } else { Ok(()) };
            if let Err(error) = released {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::other(format!("Cannot release the MXC launcher: {error}")));
            }
            let pipes = super::Pipes::of(&mut child);
            Ok((Tree { job, child: Mutex::new(Some(child)) }, pipes))
        }

        /// The started process's id, while this tree holds it.
        #[cfg(test)]
        pub fn id(&self) -> Option<u32> {
            self.child.lock().unwrap().as_ref().map(Child::id)
        }

        pub fn wait(&self) -> std::io::Result<i32> {
            loop {
                {
                    let mut slot = self.child.lock().unwrap();
                    let Some(child) = slot.as_mut() else { return Err(std::io::Error::other("ended")) };
                    if let Some(status) = child.try_wait()? {
                        return Ok(status.code().unwrap_or(1));
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        pub fn end(&self) {
            // SAFETY: the job handle is valid until drop.
            unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
            if let Some(mut child) = self.child.lock().unwrap().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn new_job() -> io::Result<OwnedHandle> {
        // SAFETY: the job is owned here and the information buffer has the required size and type.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(job);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                std::mem::size_of_val(&info) as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    fn spawn_assigned(mut cmd: Command, job: HANDLE) -> io::Result<Child> {
        let mut child = cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).spawn()?;
        // SAFETY: the caller owns the job handle and the child owns the live process handle.
        let assigned = unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) };
        let started = if assigned == 0 { Err(io::Error::last_os_error()) } else { resume(&child) };
        if let Err(error) = started {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(child)
    }

    fn resume(child: &Child) -> io::Result<()> {
        // std's stable API at our minimum Rust version only gives us the process handle.
        // The suspended child has one thread. Find it while the process id still belongs to it.
        // SAFETY: checked handles are owned here and the thread entry is initialized for ToolHelp.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let snapshot = OwnedHandle::from_raw_handle(snapshot);
            let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
            while found != 0 && entry.th32OwnerProcessID != child.id() {
                entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
                found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
            }
            if found == 0 {
                return Err(io::Error::last_os_error());
            }
            let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            let thread = OwnedHandle::from_raw_handle(thread);
            match ResumeThread(thread.as_raw_handle()) {
                1 => Ok(()),
                u32::MAX => Err(io::Error::last_os_error()),
                _ => Err(io::Error::other("Unexpected child thread suspend count")),
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            self.end();
        }
    }

    #[cfg(test)]
    #[test]
    fn a_process_cannot_start_if_job_assignment_fails() {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/D", "/C", "exit 0"]);
        let error = spawn_assigned(cmd, std::ptr::null_mut()).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE as i32));
    }
}
