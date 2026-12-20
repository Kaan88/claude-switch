//! Bash: one shell command in the tab's folder. PowerShell on Windows (`pwsh` when found, else
//! Windows PowerShell), `bash` elsewhere (`sh` without it). The whole process tree is ended when
//! the turn is stopped: a process group on Unix, a Job Object on Windows. At its time limit the
//! command moves to the background (`shells.rs`), or ends where nobody hears of its end.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::shells::Ending;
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

/// Added where the model hears of the end of background work.
const WAKE_NOTE: &str = " A command still running at its timeout is not ended: it moves to the background. You are told \
     when a background command ends, with its output, so never wait for one by sleeping or by reading its output again \
     and again. Such a notice comes in <task-notification> tags: it is not the user speaking.";

pub(crate) const NO_INPUT: &str = "Commands run without interactive input. Pass any required values as arguments.";

/// `wake`: the model hears of the end of background work (`Config::wake`).
pub fn description(wake: bool) -> String {
    let base = if cfg!(windows) {
        "Runs a PowerShell command on Windows in the working folder (the tool keeps the name Bash). \
             Use PowerShell syntax, not bash. timeout is in milliseconds (default 120000, at most 600000). \
             Output over 50 KiB or 2000 lines is saved to a file. Use Read, Grep and Glob, not commands, to \
             read and search files."
    } else {
        "Runs a bash command in the working folder. timeout is in milliseconds (default 120000, at most \
             600000). Output over 50 KiB or 2000 lines is saved to a file. Use Read, Grep and Glob, not \
             commands, to read and search files."
    };
    // Said where a sandbox exists, the same in and out of auto mode, so the tool list stays
    // the same when the user flips it.
    let sandbox = if crate::sandbox::available().is_ok() { SANDBOX_NOTE } else { "" };
    format!("{base} {NO_INPUT}{}{sandbox}", if wake { WAKE_NOTE } else { "" })
}

pub fn schema(wake: bool) -> Value {
    let at_timeout = if wake { "moves to the background" } else { "is ended" };
    json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "The command to run"},
            "timeout": {"type": "integer", "description": format!("Milliseconds before it {at_timeout} (at most 600000)")},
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
    let about = string(input, "description");
    if super::flag(input, "run_in_background") == Some(true) {
        return cx.shells.start(cx, request_id, &command, about, env_remove, sandbox.as_ref());
    }
    let timeout =
        Duration::from_millis(number(input, "timeout").unwrap_or(DEFAULT_TIMEOUT_MS).clamp(1_000, MAX_TIMEOUT_MS));
    let shell = super::shells::spawn(cx, request_id, &command, about, env_remove, sandbox.as_ref())?;
    // Ends the command when this future is dropped (the turn was stopped).
    let mut end_on_drop = EndOnDrop(Some(shell.clone()));
    let in_time = tokio::time::timeout(timeout, shell.wait()).await.is_ok();
    if !in_time && cx.wake {
        end_on_drop.0 = None;
        return Ok(cx.shells.take_over(&shell, timeout, super::shells::MOVED_LIMIT));
    }
    if !in_time {
        shell.kill();
        shell.wait().await;
    }
    let text = shell.output();
    match shell.ending() {
        _ if !in_time => {
            Err(format!("{text}\n\nThe command did not finish in {} seconds and was ended.", timeout.as_secs()))
        }
        Some(Ending::Exit(0)) => Ok(if text.trim().is_empty() { "(no output)".into() } else { text }),
        Some(Ending::Exit(code)) if text.trim().is_empty() => Err(format!("Exit code {code}. {NO_INPUT}")),
        Some(Ending::Exit(code)) => Err(format!("{text}\n\nExit code {code}")),
        Some(Ending::Failed(e)) => Err(format!("{text}\n\nThe command could not be waited for: {e}")),
        _ => Err(format!("{text}\n\nThe command was ended.")),
    }
}

struct EndOnDrop(Option<Arc<super::shells::Background>>);

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        if let Some(shell) = &self.0 {
            shell.kill();
        }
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
    // Detached shells cannot handle tools that expect a pager, editor or credential prompt.
    cmd.envs([
        ("PAGER", "cat"),
        ("GIT_PAGER", "cat"),
        ("SYSTEMD_PAGER", "cat"),
        ("AWS_PAGER", ""),
        ("EDITOR", "false"),
        ("VISUAL", "false"),
        ("GIT_EDITOR", "false"),
        ("GIT_SEQUENCE_EDITOR", "false"),
        ("GIT_MERGE_AUTOEDIT", "no"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ASKPASS", "false"),
        ("GCM_INTERACTIVE", "never"),
        ("GH_PROMPT_DISABLED", "1"),
        ("SSH_ASKPASS_REQUIRE", "never"),
        ("SSH_ASKPASS", "false"),
    ]);
    if let Some(ssh) = super::git_ssh::batch_command(env_remove) {
        cmd.env("GIT_SSH_COMMAND", ssh);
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
            $succeeded = $?\n\
             if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}\n\
             if (!$succeeded) {{ exit 1 }}"
        );
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &script]);
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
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
        pub fn spawn(mut cmd: Command) -> std::io::Result<(Tree, super::Pipes)> {
            // SAFETY: setsid is async-signal-safe. It also creates the process group used below
            // for cleanup, without giving the child a controlling terminal to prompt on.
            unsafe {
                cmd.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
            }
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

        pub(crate) fn has_exited(&self) -> bool {
            self.owned.lock().unwrap().is_none() || self.exited().unwrap_or(true)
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
            Tree::spawn(c).unwrap().0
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
    use std::os::windows::io::AsRawHandle as _;
    use std::process::{Child, Command};
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        TerminateJobObject,
    };

    /// The shell and everything it starts run in one Job Object, ended together.
    pub struct Tree {
        job: HANDLE,
        child: Mutex<Option<Child>>,
    }

    // SAFETY: the job handle is only used through the Job Object calls, which take any thread.
    unsafe impl Send for Tree {}
    unsafe impl Sync for Tree {}

    impl Tree {
        pub fn spawn(mut cmd: Command) -> std::io::Result<(Tree, super::Pipes)> {
            let mut child = cmd.spawn()?;
            let pipes = super::Pipes::of(&mut child);
            Ok((Tree::new(child)?, pipes))
        }

        fn new(child: Child) -> std::io::Result<Tree> {
            // SAFETY: plain Win32 calls on a handle this function owns; checked for failure.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    let mut child = child;
                    let _ = child.kill();
                    return Err(std::io::Error::other("no Job Object"));
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                // A process the shell starts before this call would be outside the job; PowerShell
                // starts none that early.
                AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE);
                Ok(Tree { job, child: Mutex::new(Some(child)) })
            }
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

        pub(crate) fn has_exited(&self) -> bool {
            self.child.lock().unwrap().as_mut().is_none_or(|child| !matches!(child.try_wait(), Ok(None)))
        }

        pub fn end(&self) {
            // SAFETY: the job handle is valid until drop.
            unsafe { TerminateJobObject(self.job, 1) };
            if let Some(mut child) = self.child.lock().unwrap().take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            self.end();
            // SAFETY: closed once, here.
            unsafe { CloseHandle(self.job) };
        }
    }
}
