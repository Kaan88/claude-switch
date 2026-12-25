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

/// How a command goes on that the sandbox stopped: the cheapest way first.
const SANDBOX_WAY_ON: &str = " If the sandbox stops a command, do not retry it unchanged. First keep its output in the \
     working folder (most tools take a build or cache folder as a flag or variable). If it needs a cache or build \
     folder elsewhere, name that folder and ask the user to allow it in Settings › Native tabs › Permissions › \
     Folders that commands may also write to in Sandbox; then run the command again in the sandbox. Only what cannot run there, \
     such as git add and git commit, you run with outside_sandbox set to true, that command alone, and say why in \
     description; the user is asked first.";

#[cfg(not(windows))]
const SANDBOX_NOTE: &str = " When the user has the tab in auto mode, commands run in a sandbox without asking: \
     only the working folder and the temporary folders can be written, .git, Git hooks and project settings (such as \
     .claude, .mcp.json, .vscode, .cargo, .envrc) are read-only, and sockets of services such as Docker and \
     ssh-agent cannot be reached.";

#[cfg(windows)]
const SANDBOX_NOTE: &str = " When the user has the tab in auto mode, commands run in a sandbox without asking: \
     only the working folder and its temporary folder are writable, project metadata and config files (such as \
     .git, .claude, .mcp.json, .vscode, .cargo) are read-only, and listed credential, browser and Switch folders are \
     blocked.";

const NETWORK_NOTE: &str = if crate::sandbox::SITE_LIST {
    " Unless the user allowed the whole network, they reach only known package and Git sites, over the proxy in \
     HTTP_PROXY; what needs another site runs with outside_sandbox."
} else {
    " The network is off unless the user allowed it."
};

/// Where nobody approves commands (the headless binary), whose sandbox leaves `.git` writable on
/// Linux and macOS.
#[cfg(not(windows))]
const SANDBOX_NOTE_ALONE: &str = " When the user has the tab in auto mode, commands run in a sandbox without asking: \
     only the working folder and the temporary folders can be written, and the network is off unless the user \
     allowed it. If a command fails because of the sandbox, run it again with outside_sandbox set to true and \
     say why in description; the user is asked first.";

#[cfg(windows)]
const SANDBOX_NOTE_ALONE: &str = " When the user has the tab in auto mode, commands run in a sandbox without asking: \
     only the working folder and its temporary folder are writable, project metadata and config files (such as \
     .git, .claude, .mcp.json, .vscode, .cargo) are read-only, listed credential, browser and Switch folders are \
     blocked, and the network is off unless the user allowed it. If a command fails because of the sandbox (for \
     example git commit, a write outside the folder, or network off), do not retry it unchanged: run it again with \
     outside_sandbox set to true and say why in description; the user is asked first.";

/// Added where the model hears of the end of background work.
const WAKE_NOTE: &str = " A command still running at its timeout is not ended: it moves to the background. You are told \
     when a background command ends, with its output, so never wait for one by sleeping or by reading its output again \
     and again. Such a notice comes in <task-notification> tags: it is not the user speaking.";

pub(crate) const NO_INPUT: &str = "Commands run without interactive input. Pass any required values as arguments.";

/// `wake`: the model hears of the end of background work (`Config::wake`).
const APPROVAL_NOTE: &str = " Where commands need approval, plain commands joined by ; can be approved once for later.";

/// `asks`: somebody is there to approve commands.
pub fn description(wake: bool, asks: bool) -> String {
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
    // the same when the user flips it. On Windows this avoids probing MXC at startup.
    let sandbox = match (crate::sandbox::note_included(), asks) {
        (false, _) => String::new(),
        (true, true) if crate::sandbox::TOP_FOLDER_CLOSED => {
            format!(
                "{SANDBOX_NOTE}{NETWORK_NOTE} {} {}{SANDBOX_WAY_ON}",
                crate::sandbox::TOP_FOLDER_NOTE,
                crate::sandbox::SOCKET_NOTE
            )
        }
        (true, true) => format!("{SANDBOX_NOTE}{NETWORK_NOTE}{SANDBOX_WAY_ON}"),
        (true, false) => SANDBOX_NOTE_ALONE.to_owned(),
    };
    // The same in every permission mode, so the tool list stays the same when the user changes it.
    let approval = if asks { APPROVAL_NOTE } else { "" };
    format!("{base}{approval} {NO_INPUT}{}{sandbox}", if wake { WAKE_NOTE } else { "" })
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

fn command_timeout(local_command: bool, requested_ms: Option<u64>) -> Duration {
    Duration::from_millis(if local_command {
        MAX_TIMEOUT_MS
    } else {
        requested_ms.unwrap_or(DEFAULT_TIMEOUT_MS).clamp(1_000, MAX_TIMEOUT_MS)
    })
}

#[test]
fn typed_commands_get_ten_minutes_and_model_commands_keep_their_timeout_limits() {
    assert_eq!(command_timeout(true, None), Duration::from_secs(600));
    assert_eq!(command_timeout(false, None), Duration::from_secs(120));
    assert_eq!(command_timeout(false, Some(0)), Duration::from_secs(1));
    assert_eq!(command_timeout(false, Some(30_000)), Duration::from_secs(30));
    assert_eq!(command_timeout(false, Some(u64::MAX)), Duration::from_secs(600));
}

/// Runs the command. Dropping the future ends the process tree.
pub async fn run(
    cx: &Context,
    request_id: &str,
    input: &serde_json::Map<String, Value>,
    env_remove: &[String],
) -> Output {
    run_in_step(cx, request_id, input, env_remove, None, None, &mut None).await
}

pub(crate) async fn run_in_step(
    cx: &Context,
    request_id: &str,
    input: &serde_json::Map<String, Value>,
    env_remove: &[String],
    step: Option<&crate::store::Loaded>,
    cancel: Option<&tokio_util::sync::CancellationToken>,
    exit_code: &mut Option<i32>,
) -> Output {
    let command = string(input, "command").ok_or("command is required.")?.to_string();
    let spawn_epoch = cx.shells.stop_epoch();
    let child_info = cx.child_call();
    let undone_launch = child_info.as_ref().and_then(|(_, launch)| launch.as_deref());
    // It looks at the folder again, which may be on a network drive.
    let grant = super::shells::off_runtime(|| cx.bash_execution(request_id, input))?;
    let gate = super::shells::LaunchGate::new(cx, spawn_epoch, cancel, Some((&grant, input)), undone_launch);
    super::shells::off_runtime(|| gate.check())?;

    let cwd = grant.cwd.clone();
    let sandbox = grant.sandbox.clone();
    let background = super::flag(input, "run_in_background") == Some(true);
    // A typed command has no model waiting for a background report. Give it the
    // full foreground allowance, then stop it instead of promoting it.
    use oi_kit_agent::machine::MachineSession as _;
    let local_command = step.and_then(|s| s.conversation()).is_some_and(crate::session::command::command_turn);
    let timeout = command_timeout(local_command, number(input, "timeout"));
    let deadline = tokio::time::Instant::now() + timeout;

    // F21: acquire a slot from the application-wide sandbox budget (memory, processes, concurrency).
    let budget_lease = if sandbox.is_some() {
        if background {
            Some(super::sandbox_budget::global().try_acquire()?)
        } else {
            let acquire = super::sandbox_budget::global().acquire();
            let acquired = match cancel {
                Some(token) => tokio::select! {
                    biased;
                    () = token.cancelled() => return Err("The command was stopped.".into()),
                    res = tokio::time::timeout_at(deadline, acquire) => res,
                },
                None => tokio::time::timeout_at(deadline, acquire).await,
            }
            .map_err(|_| {
                format!(
                    "Timed out after {} seconds waiting for a free sandbox slot (all {} concurrent slots were busy).",
                    timeout.as_secs(),
                    super::sandbox_budget::global().limits().max_concurrent
                )
            })??;
            Some(acquired)
        }
    } else {
        None
    };

    // B6 + Stop/close: re-check effective policy and lifecycle state after waiting for a sandbox slot.
    super::shells::off_runtime(|| gate.check())?;
    let gate = gate.until(deadline.into_std());

    // F23: run blocking sandbox preparation off the shared Tokio runtime, inside the command's
    // single time limit, and cancellable when the future is dropped or Stop arrives.
    let prepared = match prepare_with_deadline(
        cwd.clone(),
        command.clone(),
        env_remove.to_vec(),
        sandbox.clone(),
        deadline,
        timeout,
        cancel,
    )
    .await
    {
        Ok(p) => p,
        Err(PrepareError::Stopped) => {
            return Err("The command was stopped.".into());
        }
        Err(PrepareError::TimedOut) => {
            return Err(format!(
                "Sandbox preparation did not finish within {} seconds and was cancelled.",
                timeout.as_secs()
            ));
        }
        Err(PrepareError::Refusal(refusal)) => {
            let repeated = cx.record_sandbox_refusal(&cwd, &command);
            let network = sandbox.as_ref().is_some_and(|s| s.network);
            return Err(refusal.render(crate::sandbox::SandboxPlatform::current(), network, cx.unattended, repeated));
        }
    };

    let sandbox_run = sandbox.as_ref().map(|s| super::shells::SandboxRun {
        platform: crate::sandbox::SandboxPlatform::current(),
        network: s.network,
        launcher_status: prepared.launcher_status,
        container_record: prepared.container_record,
        unattended: cx.unattended,
        cwd: cwd.clone(),
        command: command.clone(),
        budget_lease,
        proxy: prepared.proxy,
    });
    let about = string(input, "description");
    // Final unified pre-launch gate (closing, sealed, cancel, stop_epoch, undone child launch,
    // AND B6 policy recheck) runs inside `shells::spawn` before the process is made and again
    // before it runs.
    if background {
        return cx.shells.start(cx, request_id, &command, about, prepared.command, sandbox_run, &gate);
    }
    let shell = super::shells::spawn(cx, request_id, &command, about, prepared.command, sandbox_run, &gate)?;
    // Ends the command when this future is dropped (the turn was stopped).
    let mut end_on_drop = EndOnDrop(Some(shell.clone()));
    let wake = cx.wake && !local_command;
    let mut foreground =
        wake.then(|| cx.shells.foreground(super::shells::WaitingFor::Command, step.and_then(|s| s.conversation())));
    let (in_time, waited) = match &mut foreground {
        Some(wait) => tokio::select! {
            biased;
            () = shell.wait() => (true, None),
            Ok(()) = wait.changed() => (false, None),
            () = tokio::time::sleep_until(deadline) => (false, Some(timeout)),
        },
        None => (tokio::time::timeout_at(deadline, shell.wait()).await.is_ok(), None),
    };
    drop(foreground);
    if !in_time && wake {
        end_on_drop.0 = None;
        let moved = super::shells::MOVED_LIMIT;
        return Ok(super::shells::off_runtime(|| cx.shells.take_over(&shell, waited, moved, step, cancel)));
    }
    if !in_time {
        shell.kill();
        shell.wait().await;
    }
    let text = super::shells::off_runtime(|| shell.output());
    match shell.ending() {
        Some(Ending::Failed(e)) if !in_time => Err(format!(
            "{text}\n\nThe command did not finish in {} seconds and could not be cleanly ended: {e}",
            timeout.as_secs()
        )),
        _ if !in_time => {
            Err(format!("{text}\n\nThe command did not finish in {} seconds and was ended.", timeout.as_secs()))
        }
        Some(Ending::Exit(0)) => Ok(if text.trim().is_empty() { "(no output)".into() } else { text }),
        Some(Ending::Exit(code)) => {
            let note = shell.sandbox_refusal_note();
            if note.is_none() {
                *exit_code = Some(code);
            }
            match (text.trim().is_empty(), note) {
                (true, Some(note)) => Err(format!("Exit code {code}.\n\n{note}")),
                (true, None) => Err(format!("Exit code {code}. {NO_INPUT}")),
                (false, Some(note)) => Err(format!("{text}\n\nExit code {code}\n\n{note}")),
                (false, None) => Err(format!("{text}\n\nExit code {code}")),
            }
        }
        Some(Ending::Failed(e)) => Err(format!("{text}\n\nThe command could not be waited for: {e}")),
        _ => Err(format!("{text}\n\nThe command was ended.")),
    }
}

/// Classifies a sandboxed command's nonzero exit into a structured [`crate::sandbox::SandboxRefusal`].
///
/// Only a trusted launcher status record (`launcher_error`) produces [`SandboxRefusal::Launcher`].
/// Text printed by the command itself never establishes provenance and can only produce a careful
/// platform-specific [`SandboxRefusal::PossibleHint`] that never recommends widening permissions.
pub(crate) fn classify_sandbox_exit(
    platform: crate::sandbox::SandboxPlatform,
    network: bool,
    code: i32,
    text: &str,
    launcher_error: Option<String>,
) -> Option<crate::sandbox::SandboxRefusal> {
    use crate::sandbox::{SandboxHint, SandboxPlatform, SandboxRefusal};

    if code == 0 {
        return None;
    }
    if let Some(reason) = launcher_error.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) {
        return Some(SandboxRefusal::Launcher { reason });
    }
    let lower = text.to_ascii_lowercase();
    let access_denied = [
        "access is denied",
        "access to the path",
        "unauthorizedaccessexception",
        "permission denied",
        "read-only file system",
        "operation not permitted",
        "eperm",
        "eacces",
        "-2147024891",
        "0x80070005",
    ]
    .iter()
    .any(|needle| lower.contains(needle));

    // Only Windows has read-only project-metadata rules inside the writable working folder.
    if platform == SandboxPlatform::Windows && access_denied {
        let metadata_hit = [
            ".git",
            ".claude",
            ".mcp.json",
            ".vscode",
            ".cargo",
            ".codex",
            ".agents",
            ".husky",
            ".githooks",
            ".envrc",
            "index.lock",
        ]
        .iter()
        .any(|needle| lower.contains(needle));
        if metadata_hit {
            return Some(SandboxRefusal::PossibleHint { category: SandboxHint::ProtectedMetadata });
        }
    }

    if !network {
        let network_error = [
            "could not resolve",
            "no such host",
            "name or service not known",
            "temporary failure in name resolution",
            "failed to connect",
            "connection refused",
            "network is unreachable",
            "socketexception",
            "unable to connect",
            "curl: (6)",
            "curl: (7)",
            "winhttp",
            "access a socket in a way forbidden",
            "wsaeacces",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
            || (access_denied
                && ["socket", "tcp", "udp", "http://", "https://", "connect", "dns"]
                    .iter()
                    .any(|needle| lower.contains(needle)));
        if network_error {
            return Some(SandboxRefusal::PossibleHint { category: SandboxHint::NetworkOff });
        }
    }

    if access_denied {
        let folder = extract_denied_folder(text);
        return Some(SandboxRefusal::PossibleHint { category: SandboxHint::FilesystemAccess { folder } });
    }

    None
}

/// Extracts the parent folder of an absolute path mentioned in access-denied output so a
/// refusal hint can name the build-cache or output folder that failed (C1).
pub(crate) fn extract_denied_folder(text: &str) -> Option<String> {
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let relevant = [
            "access is denied",
            "access to the path",
            "unauthorizedaccessexception",
            "permission denied",
            "read-only file system",
            "operation not permitted",
            "eperm",
            "eacces",
            "0x80070005",
        ]
        .iter()
        .any(|needle| lower.contains(needle));
        if !relevant {
            continue;
        }
        if let Some(path) = find_path_in_line(line) {
            return Some(folder_from_mentioned_path(&path));
        }
    }
    None
}

fn find_path_in_line(line: &str) -> Option<String> {
    // Check quoted strings first so paths with spaces are captured whole.
    for quote in ['\'', '"'] {
        let mut rest = line;
        while let Some(start) = rest.find(quote) {
            let after = &rest[start + 1..];
            let Some(end) = after.find(quote) else { break };
            let candidate = after[..end].trim();
            if looks_like_abs_path(candidate) {
                return Some(candidate.to_owned());
            }
            rest = &after[end + 1..];
        }
    }
    for token in line.split_whitespace() {
        let cleaned =
            token.trim_matches(|c: char| matches!(c, '\'' | '"' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '.'));
        if looks_like_abs_path(cleaned) {
            return Some(cleaned.to_owned());
        }
    }
    None
}

fn looks_like_abs_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() >= 4 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/') {
        return true;
    }
    bytes.len() >= 2 && bytes[0] == b'/' && bytes[1] != b'/'
}

fn folder_from_mentioned_path(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(['\\', '/']);
    let Some((parent, name)) = trimmed.rsplit_once(['\\', '/']) else {
        return trimmed.to_owned();
    };
    let path = std::path::Path::new(trimmed);
    // If the final segment looks like a filename with an extension (or an existing file), name its parent folder.
    let is_file_like = path.is_file() || (!name.starts_with('.') && name.contains('.'));
    if is_file_like && parent.len() > 3 {
        return parent.to_owned();
    }
    trimmed.to_owned()
}

struct EndOnDrop(Option<Arc<super::shells::Background>>);

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        if let Some(shell) = &self.0 {
            shell.kill();
        }
    }
}

enum PrepareError {
    Stopped,
    TimedOut,
    Refusal(crate::sandbox::SandboxRefusal),
}

async fn prepare_with_deadline(
    cwd: std::path::PathBuf,
    command: String,
    env_remove: Vec<String>,
    sandbox: Option<crate::sandbox::Sandbox>,
    deadline: tokio::time::Instant,
    _timeout: Duration,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<crate::sandbox::PreparedCommand, PrepareError> {
    let task = tokio::task::spawn_blocking(move || prepared(&cwd, &command, &env_remove, sandbox.as_ref()));
    let waited = match cancel {
        Some(token) => tokio::select! {
            biased;
            () = token.cancelled() => return Err(PrepareError::Stopped),
            res = tokio::time::timeout_at(deadline, task) => res,
        },
        None => tokio::time::timeout_at(deadline, task).await,
    };
    match waited {
        Ok(Ok(Ok(cmd))) => Ok(cmd),
        Ok(Ok(Err(refusal))) => Err(PrepareError::Refusal(refusal)),
        // Without the panic's own words, which can hold the command.
        Ok(Err(_)) => Err(PrepareError::Refusal(crate::sandbox::SandboxRefusal::Preparation {
            reason: "Sandbox preparation worker failed".into(),
        })),
        Err(_) => Err(PrepareError::TimedOut),
    }
}

/// The shell for `command` in the tab's folder, with no input, the session's variables taken out,
/// and inside `sandbox` when there is one.
fn prepared(
    cwd: &std::path::Path,
    command: &str,
    env_remove: &[String],
    sandbox: Option<&crate::sandbox::Sandbox>,
) -> Result<crate::sandbox::PreparedCommand, crate::sandbox::SandboxRefusal> {
    let mut cmd = shell(command);
    cmd.current_dir(cwd).stdin(Stdio::null());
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
        Some(s) => crate::sandbox::prepare_command(s, cmd),
        None => Ok(crate::sandbox::PreparedCommand {
            command: cmd,
            launcher_status: None,
            container_record: None,
            proxy: None,
        }),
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

type Make = Box<dyn FnOnce() + Send>;

/// Makes a process on a thread of its own and hands it to `made`: the system can take long over it
/// (a scanner, a network drive), and whoever waits must be able to give up. A process that nobody
/// takes any more is ended before it runs, or on Unix as soon as it is there.
///
/// The threads never end, and one that is held up holds up nobody else: the system may tie a
/// process's life to the thread that made it (`PR_SET_PDEATHSIG`, see `mcp::transport`).
pub(crate) fn create_apart(
    command: Command,
    sandboxed: bool,
    made: impl FnOnce(std::io::Result<tree::Created>) + Send + 'static,
) -> std::io::Result<()> {
    use std::sync::mpsc;
    static IDLE: crate::panics::Mutex<Vec<mpsc::Sender<Make>>> = crate::panics::Mutex::new(Vec::new());
    #[cfg(test)]
    let hold = HOLD.with_borrow(Clone::clone);
    let make: Make = Box::new(move || {
        let created = tree::Tree::create(command, sandboxed);
        #[cfg(test)]
        if let Some(hold) = hold {
            hold();
        }
        made(created);
    });
    let idle = IDLE.lock().unwrap().pop();
    let thread = match idle {
        Some(thread) => thread,
        None => {
            let (thread, work) = mpsc::channel::<Make>();
            let own = thread.clone();
            std::thread::Builder::new().name("process-start".into()).spawn(move || {
                for make in work {
                    let _ = crate::panics::caught_now(make);
                    IDLE.lock().unwrap().push(own.clone());
                }
            })?;
            thread
        }
    };
    thread.send(make).map_err(|_| std::io::Error::other("the thread that starts processes is not running"))
}

#[cfg(test)]
type Hold = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
thread_local! {
    /// Runs between a process's making and its being handed over, for processes this thread asks for.
    pub(crate) static HOLD: std::cell::RefCell<Option<Hold>> = const { std::cell::RefCell::new(None) };
}

/// Outcome of terminating and draining a [`tree::Tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EndResult {
    Ended,
    TerminateFailed(String),
    CheckFailed(String),
    TimedOut { active_processes: Option<u32>, child_reaped: bool },
}

impl EndResult {
    pub(crate) fn error_message(&self) -> Option<String> {
        match self {
            Self::Ended => None,
            Self::TerminateFailed(e) => Some(format!("termination failed: {e}")),
            Self::CheckFailed(e) => Some(format!("could not confirm process tree exited: {e}")),
            Self::TimedOut { active_processes: Some(n), child_reaped } if *n > 0 => Some(format!(
                "timed out waiting for process tree to end ({n} active process(es) remaining{})",
                if *child_reaped { "" } else { "; main process did not exit" }
            )),
            Self::TimedOut { .. } => Some("timed out waiting for main process to exit".into()),
        }
    }
}

#[cfg(unix)]
pub(crate) mod tree {
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    use std::process::{Child, Command, ExitStatus};
    #[cfg(test)]
    use std::sync::atomic::AtomicU32;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use super::EndResult;
    use crate::orphans::Registration;

    struct TreeState {
        owned: Option<(Child, Registration)>,
        end_requested: Option<Result<(), String>>,
    }

    /// A process and what it starts: it leads a process group of its own, and ending the group
    /// ends them. The group's number is the process's, which the system gives to nobody else until
    /// the process is reaped; so it is signalled, taken off the helper's list and only then
    /// reaped, once, without holding the mutex across the blocking `child.wait()`.
    pub struct Tree {
        pgid: i32,
        state: Mutex<TreeState>,
        reaped: AtomicBool,
        drained: OnceLock<EndResult>,
        #[cfg(test)]
        terminate_calls: AtomicU32,
        #[cfg(test)]
        drain_calls: AtomicU32,
    }

    impl Tree {
        #[cfg(test)]
        pub fn spawn(cmd: Command, sandboxed: bool) -> std::io::Result<(Tree, super::Pipes)> {
            Self::create(cmd, sandboxed)?.resume()
        }

        /// Starts the process. It runs at once here: there is no way to make one that waits.
        pub(crate) fn create(mut cmd: Command, _sandboxed: bool) -> std::io::Result<Created> {
            // SAFETY: setsid is async-signal-safe. It also creates the process group used below
            // for cleanup, without giving the child a controlling terminal to prompt on.
            unsafe {
                cmd.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
            }
            // Dropped, and so taken off the list, when the start fails.
            let registration = Registration::new(&mut cmd);
            let mut child = cmd.spawn()?;
            let pipes = super::Pipes::of(&mut child);
            let tree = Tree {
                pgid: child.id() as i32,
                state: Mutex::new(TreeState { owned: Some((child, registration)), end_requested: None }),
                reaped: AtomicBool::new(false),
                drained: OnceLock::new(),
                #[cfg(test)]
                terminate_calls: AtomicU32::new(0),
                #[cfg(test)]
                drain_calls: AtomicU32::new(0),
            };
            Ok(Created(Some((tree, pipes))))
        }

        /// Waits for the process, then ends what it left running.
        pub fn wait(&self) -> std::io::Result<i32> {
            loop {
                let finished = {
                    let mut state = self.state.lock().unwrap();
                    if state.end_requested.is_some() || state.owned.is_none() {
                        return Err(std::io::Error::other("ended"));
                    }
                    match self.exited() {
                        Ok(false) => None,
                        Ok(true) => Some(self.finish_locked(&mut state)),
                        Err(e) => {
                            // Reaped behind this program's back: the number may be another's now.
                            state.owned = None;
                            self.reaped.store(true, Ordering::Release);
                            return Err(e);
                        }
                    }
                };
                match finished {
                    Some(Some(taken)) => {
                        let status = self.reap(taken)?;
                        return Ok(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)));
                    }
                    Some(None) => return Err(std::io::Error::other("ended")),
                    None => {}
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

        /// Never blocks on a stuck `end()` reaping the process: once `owned` is taken and not yet
        /// reaped, returns `false` immediately so close's bounded wait is never defeated.
        pub(crate) fn has_exited(&self) -> bool {
            if self.reaped.load(Ordering::Acquire) {
                return true;
            }
            let state = self.state.lock().unwrap();
            state.owned.is_some() && self.exited().unwrap_or(true)
        }

        fn finish_locked(&self, state: &mut TreeState) -> Option<(Child, Registration)> {
            let (mut child, registration) = state.owned.take()?;
            if state.end_requested.is_none() {
                #[cfg(test)]
                self.terminate_calls.fetch_add(1, Ordering::Relaxed);
                // SAFETY: the group of a child that is not reaped yet, so the number is still its own.
                unsafe { libc::killpg(self.pgid, libc::SIGKILL) };
                let _ = child.kill();
                state.end_requested = Some(Ok(()));
            }
            Some((child, registration))
        }

        fn reap(&self, (mut child, registration): (Child, Registration)) -> std::io::Result<ExitStatus> {
            drop(registration);
            let res = child.wait();
            self.reaped.store(true, Ordering::Release);
            res
        }

        /// Asks the process group to end without waiting. Idempotent.
        pub fn request_end(&self) -> Result<(), String> {
            let mut state = self.state.lock().unwrap();
            if let Some(res) = &state.end_requested {
                return res.clone();
            }
            #[cfg(test)]
            self.terminate_calls.fetch_add(1, Ordering::Relaxed);
            let res = if let Some((child, _)) = state.owned.as_mut() {
                // SAFETY: the group of a child that is not reaped yet, so the number is still its own.
                let rc = unsafe { libc::killpg(self.pgid, libc::SIGKILL) };
                let pg_err = if rc != 0 {
                    let err = std::io::Error::last_os_error();
                    let over = match err.raw_os_error() {
                        Some(libc::ESRCH) => true,
                        // macOS: nothing in the group can be signalled. The process, which is not
                        // reaped yet, ended by itself a moment before.
                        Some(libc::EPERM) => self.exited().is_ok_and(|exited| exited),
                        _ => false,
                    };
                    (!over).then(|| err.to_string())
                } else {
                    None
                };
                let _ = child.kill();
                match pg_err {
                    Some(err) => Err(err),
                    None => Ok(()),
                }
            } else {
                Ok(())
            };
            state.end_requested = Some(res.clone());
            res
        }

        /// Ends the process group and reaps the leader once within `timeout`. Idempotent.
        pub fn drain_end(&self, timeout: Duration) -> EndResult {
            self.drained
                .get_or_init(|| {
                    #[cfg(test)]
                    self.drain_calls.fetch_add(1, Ordering::Relaxed);
                    let term_res = self.request_end();
                    let Some((mut child, registration)) = self.state.lock().unwrap().owned.take() else {
                        return match term_res {
                            Ok(()) => EndResult::Ended,
                            Err(e) => EndResult::TerminateFailed(e),
                        };
                    };
                    drop(registration);
                    let deadline = Instant::now() + timeout;
                    loop {
                        match child.try_wait() {
                            Ok(Some(_)) => {
                                self.reaped.store(true, Ordering::Release);
                                return match term_res {
                                    Ok(()) => EndResult::Ended,
                                    Err(e) => EndResult::TerminateFailed(e),
                                };
                            }
                            Ok(None) => {
                                if Instant::now() >= deadline {
                                    return match term_res {
                                        Err(e) => EndResult::TerminateFailed(e),
                                        Ok(()) => {
                                            EndResult::TimedOut { active_processes: Some(1), child_reaped: false }
                                        }
                                    };
                                }
                                std::thread::sleep(Duration::from_millis(10));
                            }
                            Err(e) => return EndResult::CheckFailed(e.to_string()),
                        }
                    }
                })
                .clone()
        }

        /// Requests termination without blocking and hands reaping to a shared background
        /// reaper thread so owners without a waiter thread (such as MCP servers) never leave
        /// zombie processes on failed connect, replacement, or final drop (B2).
        pub(crate) fn reap_async(self) {
            let _ = self.request_end();
            let Some(owned) = self.state.lock().unwrap().owned.take() else {
                return;
            };
            static REAPER: OnceLock<std::sync::mpsc::Sender<(Child, Registration)>> = OnceLock::new();
            let tx = REAPER.get_or_init(|| {
                let (tx, rx) = std::sync::mpsc::channel::<(Child, Registration)>();
                let _ = std::thread::Builder::new().name("unix-tree-reaper".into()).spawn(move || {
                    let mut pending: Vec<(Child, Registration)> = Vec::new();
                    loop {
                        if pending.is_empty() {
                            match rx.recv() {
                                Ok(item) => pending.push(item),
                                Err(_) => break,
                            }
                        }
                        while let Ok(item) = rx.try_recv() {
                            pending.push(item);
                        }
                        pending.retain_mut(|(child, _)| matches!(child.try_wait(), Ok(None)));
                        if !pending.is_empty() {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                });
                tx
            });
            if let Err(std::sync::mpsc::SendError((mut child, registration))) = tx.send(owned) {
                drop(registration);
                let _ = child.try_wait();
            }
        }

        /// Ends the process and waits for it in tests.
        #[cfg(test)]
        pub fn end(&self) {
            let _ = self.drain_end(Duration::from_secs(2));
        }

        /// Whether the process still runs, leaving it unreaped.
        pub fn running(&self) -> bool {
            let state = self.state.lock().unwrap();
            state.end_requested.is_none() && state.owned.is_some() && self.exited().ok() == Some(false)
        }

        #[cfg(test)]
        pub fn owns(&self) -> bool {
            self.state.lock().unwrap().owned.is_some()
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = self.request_end();
        }
    }

    /// A process just made. Dropped before [`Self::resume`], it is ended and reaped.
    pub(crate) struct Created(Option<(Tree, super::Pipes)>);

    impl Created {
        pub fn resume(mut self) -> std::io::Result<(Tree, super::Pipes)> {
            Ok(self.0.take().unwrap())
        }
    }

    impl Drop for Created {
        fn drop(&mut self) {
            if let Some((tree, _)) = self.0.take() {
                tree.reap_async();
            }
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

        #[test]
        fn request_end_and_drain_end_are_idempotent_and_drop_never_drains() {
            let tree = sh("sleep 60");
            assert!(tree.request_end().is_ok());
            assert!(tree.request_end().is_ok());
            assert_eq!(tree.terminate_calls.load(Ordering::Relaxed), 1);
            assert_eq!(tree.drain_calls.load(Ordering::Relaxed), 0);

            assert_eq!(tree.drain_end(Duration::from_secs(2)), EndResult::Ended);
            assert_eq!(tree.drain_end(Duration::from_secs(2)), EndResult::Ended);
            assert_eq!(tree.drain_calls.load(Ordering::Relaxed), 1);
        }

        /// macOS refuses to signal a group in which only ended processes are left.
        #[test]
        fn ending_a_tree_that_just_ended_is_no_failure() {
            let tree = sh("exit 0");
            while !tree.exited().unwrap() {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(tree.request_end(), Ok(()));
            assert_eq!(tree.drain_end(Duration::from_secs(2)), EndResult::Ended);
        }

        /// B1: simultaneous natural exit (`wait`) and Stop (`request_end` + `drain_end`)
        /// must never deadlock; single-lock ordering guarantees one winner and bounded completion.
        #[test]
        fn concurrent_natural_exit_and_request_end_never_deadlock() {
            use std::sync::{Arc, Barrier, mpsc};

            for _ in 0..40 {
                let tree = Arc::new(sh("exit 0"));
                // Wait until the process has actually exited (unreaped) so `wait()` enters the
                // natural-exit path on the exact same instant `request_end()` runs.
                let exited_deadline = Instant::now() + Duration::from_secs(5);
                while !tree.exited().unwrap() {
                    assert!(Instant::now() < exited_deadline, "child did not exit");
                    std::thread::sleep(Duration::from_millis(1));
                }
                let barrier = Arc::new(Barrier::new(2));
                let (tx1, rx1) = mpsc::channel();
                let (tx2, rx2) = mpsc::channel();
                let t1 = {
                    let tree = tree.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        let waited = tree.wait();
                        let drained = tree.drain_end(Duration::from_secs(2));
                        let _ = tx1.send((waited.is_ok(), drained));
                    })
                };
                let t2 = {
                    let tree = tree.clone();
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        let res = tree.request_end();
                        let _ = tx2.send(res);
                    })
                };
                let (_, drained) = rx1.recv_timeout(Duration::from_secs(5)).expect("wait/drain deadlocked (B1)");
                let req_res = rx2.recv_timeout(Duration::from_secs(5)).expect("request_end deadlocked (B1)");
                t1.join().unwrap();
                t2.join().unwrap();
                assert!(req_res.is_ok(), "request_end failed: {req_res:?}");
                assert_eq!(drained, EndResult::Ended);
                assert!(!tree.owns(), "child must be reaped");
                assert_eq!(tree.terminate_calls.load(Ordering::Relaxed), 1);
            }
        }

        #[test]
        fn taken_unreaped_tree_does_not_block_has_exited() {
            // Simulate reaping having taken `owned` and still being stuck inside `child.wait()`:
            // `has_exited()` and `running()` must return `false` immediately without blocking.
            let tree = sh("sleep 60");
            let taken = {
                let mut state = tree.state.lock().unwrap();
                tree.finish_locked(&mut state)
            };
            assert!(taken.is_some());
            assert!(!tree.has_exited(), "unreaped in-flight end must not report draining");
            assert!(!tree.running());
            let _ = tree.reap(taken.unwrap());
            assert!(tree.has_exited(), "once reaped, has_exited reports true");
        }
    }
}

#[cfg(windows)]
pub(crate) mod tree {
    use std::io;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use std::os::windows::process::CommandExt as _;
    use std::process::{Child, Command};
    #[cfg(test)]
    use std::sync::atomic::AtomicU32;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use super::EndResult;
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME, WaitForSingleObject,
    };

    /// Maximum concurrent processes allowed in one sandboxed Windows command job, sized from the
    /// application-wide aggregate budget so concurrent commands never exhaust the host.
    #[cfg(test)]
    pub(crate) const SANDBOX_ACTIVE_PROCESS_LIMIT: u32 = super::super::sandbox_budget::SANDBOX_SLOT_PROCESS_LIMIT;
    #[cfg(test)]
    const GIB: u64 = 1024 * 1024 * 1024;
    #[cfg(test)]
    const MIB: u64 = 1024 * 1024;

    /// Whole-job resource limits enforced across the outer job and MXC's nested inner job.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct JobLimits {
        pub max_processes: u32,
        pub max_memory_bytes: usize,
    }

    impl JobLimits {
        /// Per-slot limits derived from the app-wide sandbox budget (preserving host headroom).
        pub(crate) fn for_sandbox() -> Self {
            let budget = super::super::sandbox_budget::global().limits();
            Self { max_processes: budget.per_slot_processes, max_memory_bytes: budget.per_slot_memory_bytes }
        }
    }

    /// Per-slot memory limit derived from the aggregate sandbox budget for `total_phys`.
    #[cfg(test)]
    pub(crate) fn sandbox_memory_limit_bytes(total_phys: u64) -> usize {
        super::super::sandbox_budget::BudgetLimits::for_physical_memory(total_phys).per_slot_memory_bytes
    }

    /// The shell and everything it starts run in one Job Object, ended together.
    pub struct Tree {
        job: OwnedHandle,
        child: Mutex<Option<Child>>,
        reaped: AtomicBool,
        end_requested: OnceLock<Result<(), String>>,
        drained: OnceLock<EndResult>,
        #[cfg(test)]
        terminate_calls: AtomicU32,
        #[cfg(test)]
        drain_calls: AtomicU32,
    }

    impl Tree {
        #[cfg(test)]
        pub fn spawn(cmd: Command, sandboxed: bool) -> io::Result<(Tree, super::Pipes)> {
            Self::create(cmd, sandboxed)?.resume()
        }

        #[cfg(test)]
        pub(crate) fn spawn_with_limits(
            cmd: Command,
            sandboxed: bool,
            limits: Option<JobLimits>,
        ) -> io::Result<(Tree, super::Pipes)> {
            Self::create_with_limits(cmd, sandboxed, limits)?.resume()
        }

        /// Makes the process, in its job and suspended: nothing of it runs before
        /// [`Created::resume`].
        pub(crate) fn create(cmd: Command, sandboxed: bool) -> io::Result<Created> {
            Self::create_with_limits(cmd, sandboxed, sandboxed.then(JobLimits::for_sandbox))
        }

        fn create_with_limits(cmd: Command, sandboxed: bool, limits: Option<JobLimits>) -> io::Result<Created> {
            let job = new_job(limits)?;
            let child = spawn_assigned(cmd, job.as_raw_handle())?;
            let tree = Tree {
                job,
                child: Mutex::new(Some(child)),
                reaped: AtomicBool::new(false),
                end_requested: OnceLock::new(),
                drained: OnceLock::new(),
                #[cfg(test)]
                terminate_calls: AtomicU32::new(0),
                #[cfg(test)]
                drain_calls: AtomicU32::new(0),
            };
            Ok(Created { tree: Some(tree), sandboxed })
        }

        /// The VM lifetime fixture records the launcher PID before the tree ends.
        #[cfg(test)]
        pub(crate) fn id(&self) -> u32 {
            self.child.lock().unwrap().as_ref().expect("live launcher").id()
        }

        #[cfg(test)]
        pub(crate) fn query_limits(&self) -> io::Result<(u32, usize)> {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // SAFETY: `self.job` is a live job handle and `info` matches the queried class.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_mut(&mut info).cast(),
                    std::mem::size_of_val(&info) as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok((info.BasicLimitInformation.ActiveProcessLimit, info.JobMemoryLimit))
        }

        #[cfg(test)]
        pub(crate) fn active_processes(&self) -> io::Result<u32> {
            job_active_processes(self.job.as_raw_handle())
        }

        pub fn wait(&self) -> std::io::Result<i32> {
            loop {
                if self.end_requested.get().is_some() {
                    return Err(std::io::Error::other("ended"));
                }
                {
                    let mut slot = self.child.lock().unwrap();
                    let Some(child) = slot.as_mut() else { return Err(std::io::Error::other("ended")) };
                    if let Some(status) = child.try_wait()? {
                        *slot = None;
                        self.reaped.store(true, Ordering::Release);
                        return Ok(status.code().unwrap_or(1));
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        /// Never blocks on a stuck `end()` reaping the process: `end()` drops the `child` mutex
        /// before calling `child.wait()`, and while `reaped` is still false this returns `false`.
        pub(crate) fn has_exited(&self) -> bool {
            if self.reaped.load(Ordering::Acquire) {
                return true;
            }
            let mut slot = self.child.lock().unwrap();
            slot.as_mut().is_some_and(|child| !matches!(child.try_wait(), Ok(None)))
        }

        /// Requests job termination without blocking. Idempotent and safe from Drop or the UI thread.
        pub fn request_end(&self) -> Result<(), String> {
            self.end_requested
                .get_or_init(|| {
                    #[cfg(test)]
                    self.terminate_calls.fetch_add(1, Ordering::Relaxed);
                    // SAFETY: the job handle is valid until drop.
                    let ok = unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
                    if ok == 0 {
                        let err = io::Error::last_os_error().to_string();
                        if let Ok(mut slot) = self.child.try_lock()
                            && let Some(child) = slot.as_mut()
                        {
                            let _ = child.kill();
                        }
                        return Err(err);
                    }
                    Ok(())
                })
                .clone()
        }

        /// Terminates the job if not already requested and waits once up to `timeout` for the
        /// child and every descendant in the job to exit. Must run only on the waiter thread.
        pub fn drain_end(&self, timeout: Duration) -> EndResult {
            self.drained
                .get_or_init(|| {
                    #[cfg(test)]
                    self.drain_calls.fetch_add(1, Ordering::Relaxed);
                    let job = self.job.as_raw_handle();
                    drain_with_ops(
                        timeout,
                        || self.request_end(),
                        |deadline| {
                            // Drop the child mutex before blocking in WaitForSingleObject so
                            // `has_exited()` never stalls on a stuck drain.
                            let Some(mut child) = self.child.lock().unwrap().take() else {
                                return Ok(true);
                            };
                            match reap_child_bounded(&mut child, deadline) {
                                Ok(true) => {
                                    self.reaped.store(true, Ordering::Release);
                                    Ok(true)
                                }
                                Ok(false) => {
                                    *self.child.lock().unwrap() = Some(child);
                                    Ok(false)
                                }
                                Err(e) => {
                                    *self.child.lock().unwrap() = Some(child);
                                    Err(e)
                                }
                            }
                        },
                        || job_active_processes(job),
                    )
                })
                .clone()
        }

        /// Requests termination without blocking and hands draining to a shared background
        /// reaper thread so owners without a waiter thread never block the UI thread (B2).
        pub(crate) fn reap_async(self) {
            let _ = self.request_end();
            static REAPER: OnceLock<std::sync::mpsc::Sender<Tree>> = OnceLock::new();
            let tx = REAPER.get_or_init(|| {
                let (tx, rx) = std::sync::mpsc::channel::<Tree>();
                let _ = std::thread::Builder::new().name("win-tree-reaper".into()).spawn(move || {
                    while let Ok(tree) = rx.recv() {
                        let _ = tree.drain_end(Duration::from_secs(2));
                    }
                });
                tx
            });
            let _ = tx.send(self);
        }

        /// Terminates and drains the tree in tests that drive `Tree` directly without a waiter thread.
        #[cfg(test)]
        pub fn end(&self) {
            let _ = self.drain_end(Duration::from_secs(2));
        }

        /// Whether the process still runs.
        pub fn running(&self) -> bool {
            self.end_requested.get().is_none()
                && self.child.lock().unwrap().as_mut().is_some_and(|c| c.try_wait().is_ok_and(|s| s.is_none()))
        }
    }

    fn reap_child_bounded(child: &mut Child, deadline: Instant) -> Result<bool, String> {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Ok(true);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let ms = u32::try_from(remaining.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: `child` owns a live Windows process handle for the duration of this wait.
        match unsafe { WaitForSingleObject(child.as_raw_handle(), ms) } {
            WAIT_OBJECT_0 => {
                let _ = child.try_wait().map_err(|e| e.to_string())?;
                Ok(true)
            }
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error().to_string()),
        }
    }

    fn drain_with_ops(
        timeout: Duration,
        terminate: impl FnOnce() -> Result<(), String>,
        mut reap_child: impl FnMut(Instant) -> Result<bool, String>,
        mut active_processes: impl FnMut() -> io::Result<u32>,
    ) -> EndResult {
        let deadline = Instant::now() + timeout;
        let term_result = terminate();
        let child_reaped = match reap_child(deadline) {
            Ok(reaped) => reaped,
            Err(e) => {
                return match term_result {
                    Err(te) => EndResult::TerminateFailed(te),
                    Ok(()) => EndResult::CheckFailed(e),
                };
            }
        };
        if let Err(te) = term_result {
            return EndResult::TerminateFailed(te);
        }
        loop {
            match active_processes() {
                Ok(0) => {
                    return if child_reaped {
                        EndResult::Ended
                    } else {
                        EndResult::TimedOut { active_processes: Some(0), child_reaped: false }
                    };
                }
                Ok(n) => {
                    if Instant::now() >= deadline {
                        return EndResult::TimedOut { active_processes: Some(n), child_reaped };
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return EndResult::CheckFailed(e.to_string()),
            }
        }
    }

    fn job_active_processes(job: HANDLE) -> io::Result<u32> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: `job` is a live job handle and `accounting` matches `JobObjectBasicAccountingInformation`.
        let ok = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut accounting).cast(),
                std::mem::size_of_val(&accounting) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(accounting.ActiveProcesses)
    }

    // MXC waits for the parent to secure the outer job before starting its workload.
    fn start_workload(child: &mut Child, sandboxed: bool) -> io::Result<()> {
        if sandboxed && let Err(error) = crate::sandbox::windows::release_launcher(child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(())
    }

    fn new_job(limits: Option<JobLimits>) -> io::Result<OwnedHandle> {
        // SAFETY: the job is owned here and the information buffer has the required size and type.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(job);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Some(limits) = limits {
                info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_JOB_MEMORY;
                info.BasicLimitInformation.ActiveProcessLimit = limits.max_processes;
                info.JobMemoryLimit = limits.max_memory_bytes;
            }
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
        if unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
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
            let _ = self.request_end();
        }
    }

    /// A process that is made and has not run yet. Dropped so, it is ended without having run.
    pub(crate) struct Created {
        tree: Option<Tree>,
        sandboxed: bool,
    }

    impl Created {
        /// Lets it run.
        pub fn resume(mut self) -> io::Result<(Tree, super::Pipes)> {
            let pipes = {
                let mut child = self.tree.as_ref().unwrap().child.lock().unwrap();
                let child = child.as_mut().unwrap();
                resume(child)?;
                start_workload(child, self.sandboxed)?;
                super::Pipes::of(child)
            };
            Ok((self.tree.take().unwrap(), pipes))
        }
    }

    impl Drop for Created {
        fn drop(&mut self) {
            if let Some(tree) = self.tree.take() {
                tree.reap_async();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::System::JobObjects::{
            JOB_OBJECT_UILIMIT_READCLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS, JobObjectBasicUIRestrictions,
        };

        #[test]
        fn a_process_cannot_start_if_job_assignment_fails() {
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/D", "/C", "exit 0"]);
            let error = spawn_assigned(cmd, std::ptr::null_mut()).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE as i32));
        }

        #[test]
        fn request_end_and_drain_end_are_idempotent_and_drop_never_drains() {
            let cmd = super::super::shell("Start-Sleep -Seconds 60");
            let (tree, _) = Tree::spawn(cmd, false).unwrap();
            let started = Instant::now();
            assert!(tree.request_end().is_ok());
            assert!(tree.request_end().is_ok());
            assert!(started.elapsed() < Duration::from_secs(1), "request_end must not block: {:?}", started.elapsed());
            assert_eq!(tree.terminate_calls.load(Ordering::Relaxed), 1);
            assert_eq!(tree.drain_calls.load(Ordering::Relaxed), 0);

            assert_eq!(tree.drain_end(Duration::from_secs(2)), EndResult::Ended);
            assert_eq!(tree.drain_end(Duration::from_secs(2)), EndResult::Ended);
            assert_eq!(tree.drain_calls.load(Ordering::Relaxed), 1);
            assert_eq!(tree.terminate_calls.load(Ordering::Relaxed), 1);

            // Dropping an un-drained tree only calls request_end and never waits.
            let cmd2 = super::super::shell("Start-Sleep -Seconds 60");
            let (tree2, _) = Tree::spawn(cmd2, false).unwrap();
            let drop_started = Instant::now();
            drop(tree2);
            assert!(
                drop_started.elapsed() < Duration::from_secs(1),
                "Drop must not block waiting on job drain: {:?}",
                drop_started.elapsed()
            );
        }

        #[test]
        fn drain_reports_terminate_failure_accounting_failure_and_timeout() {
            let term_err =
                drain_with_ops(Duration::from_millis(20), || Err("access denied".into()), |_| Ok(true), || Ok(0));
            assert_eq!(term_err, EndResult::TerminateFailed("access denied".into()));
            assert!(term_err.error_message().unwrap().contains("access denied"));

            let acct_err = drain_with_ops(
                Duration::from_millis(20),
                || Ok(()),
                |_| Ok(true),
                || Err(io::Error::other("query failed")),
            );
            assert_eq!(acct_err, EndResult::CheckFailed("query failed".into()));
            assert!(acct_err.error_message().unwrap().contains("query failed"));

            let active_timeout = drain_with_ops(Duration::from_millis(25), || Ok(()), |_| Ok(true), || Ok(2));
            assert_eq!(active_timeout, EndResult::TimedOut { active_processes: Some(2), child_reaped: true });
            assert!(active_timeout.error_message().unwrap().contains("2 active"));

            let child_timeout = drain_with_ops(Duration::from_millis(25), || Ok(()), |_| Ok(false), || Ok(0));
            assert_eq!(child_timeout, EndResult::TimedOut { active_processes: Some(0), child_reaped: false });
            assert!(child_timeout.error_message().unwrap().contains("timed out"));

            let ok = drain_with_ops(Duration::from_millis(25), || Ok(()), |_| Ok(true), || Ok(0));
            assert_eq!(ok, EndResult::Ended);
            assert!(ok.error_message().is_none());
        }

        #[test]
        fn sandbox_memory_limit_scales_with_physical_ram_and_caps_at_16_gib() {
            // 3 concurrent slots share the aggregate memory budget (with >=4 GiB / 25% host headroom),
            // aligned down to 1 MiB boundaries.
            assert_eq!(sandbox_memory_limit_bytes(4 * GIB), GIB as usize);
            assert_eq!(sandbox_memory_limit_bytes(8 * GIB), (((4 * GIB / 3) / MIB) * MIB) as usize);
            assert_eq!(sandbox_memory_limit_bytes(16 * GIB), 4 * GIB as usize);
            assert_eq!(sandbox_memory_limit_bytes(32 * GIB), (((16 * GIB / 3) / MIB) * MIB) as usize);
            assert_eq!(sandbox_memory_limit_bytes(64 * GIB), (((16 * GIB / 3) / MIB) * MIB) as usize);
        }

        #[test]
        fn limited_outer_job_stacks_with_nested_ui_job_and_enforces_process_cap() {
            let defaults = JobLimits::for_sandbox();
            assert_eq!(defaults.max_processes, SANDBOX_ACTIVE_PROCESS_LIMIT);
            assert!(defaults.max_memory_bytes >= 512 * 1024 * 1024);

            // Mirror MXC's nested UiJobObject inside Switch's limited outer job.
            let outer = new_job(Some(defaults)).unwrap();
            let inner = new_job(None).unwrap();
            let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: JOB_OBJECT_UILIMIT_READCLIPBOARD };
            // SAFETY: valid job handle and matching UI restrictions struct.
            assert_ne!(
                unsafe {
                    SetInformationJobObject(
                        inner.as_raw_handle(),
                        JobObjectBasicUIRestrictions,
                        std::ptr::from_ref(&ui).cast(),
                        std::mem::size_of_val(&ui) as u32,
                    )
                },
                0
            );
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/D", "/C", "exit 0"]);
            let mut child = cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).spawn().unwrap();
            // SAFETY: both job handles and child handle are live.
            assert_ne!(unsafe { AssignProcessToJobObject(outer.as_raw_handle(), child.as_raw_handle()) }, 0);
            assert_ne!(unsafe { AssignProcessToJobObject(inner.as_raw_handle(), child.as_raw_handle()) }, 0);
            resume(&child).unwrap();
            assert!(child.wait().unwrap().success());

            // Verify query_limits reports configured sandbox limits.
            let mut probe_cmd = Command::new("cmd.exe");
            probe_cmd.args(["/D", "/C", "exit 0"]);
            let (tree, _) = Tree::spawn_with_limits(probe_cmd, false, Some(defaults)).unwrap();
            assert_eq!(tree.query_limits().unwrap(), (defaults.max_processes, defaults.max_memory_bytes));
            assert_eq!(tree.wait().unwrap(), 0);

            // Verify ActiveProcessLimit = 1 prevents the shell from spawning any child process.
            let tight = JobLimits { max_processes: 1, max_memory_bytes: 512 * 1024 * 1024 };
            let mut fork_cmd = Command::new("cmd.exe");
            fork_cmd.args(["/D", "/C", "cmd.exe /D /C exit 0"]);
            let (tree, _) = Tree::spawn_with_limits(fork_cmd, false, Some(tight)).unwrap();
            assert_ne!(tree.wait().unwrap(), 0, "active process limit of 1 must block spawning a child");
        }

        #[test]
        fn ending_the_tree_terminates_all_descendants_and_drains_the_job() {
            use std::time::{Duration, Instant};
            use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
            use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

            let dir = tempfile::tempdir().unwrap();
            let script = concat!(
                r#"$inner = '$g = Start-Process powershell.exe -NoNewWindow -ArgumentList ''-NoProfile -Command Start-Sleep 90'' -PassThru; "#,
                r#"Set-Content -Encoding ascii grandchild.pid $g.Id; $g.WaitForExit()'; "#,
                r#"$c = Start-Process powershell.exe -NoNewWindow -ArgumentList @('-NoProfile', '-Command', $inner) -PassThru; "#,
                r#"Set-Content -Encoding ascii child.pid $c.Id; $c.WaitForExit()"#,
            );
            let mut cmd = super::super::shell(script);
            cmd.current_dir(dir.path());
            let (tree, _) = Tree::spawn(cmd, false).unwrap();
            let read_pid = |name: &str| {
                let deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    if let Ok(text) = std::fs::read_to_string(dir.path().join(name))
                        && let Ok(pid) = text.trim().parse::<u32>()
                    {
                        return pid;
                    }
                    assert!(Instant::now() < deadline, "timed out waiting for {name}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            };
            let child_pid = read_pid("child.pid");
            let grandchild_pid = read_pid("grandchild.pid");
            // SAFETY: synchronize-only handles to processes spawned by this test.
            unsafe {
                let child_h = OpenProcess(PROCESS_SYNCHRONIZE, 0, child_pid);
                let grand_h = OpenProcess(PROCESS_SYNCHRONIZE, 0, grandchild_pid);
                assert!(!child_h.is_null() && !grand_h.is_null());
                assert_eq!(WaitForSingleObject(child_h, 0), WAIT_TIMEOUT);
                assert_eq!(WaitForSingleObject(grand_h, 0), WAIT_TIMEOUT);
                assert_eq!(tree.drain_end(Duration::from_secs(2)), EndResult::Ended);
                assert_eq!(tree.active_processes().unwrap(), 0);
                assert_eq!(WaitForSingleObject(child_h, 2000), WAIT_OBJECT_0);
                assert_eq!(WaitForSingleObject(grand_h, 2000), WAIT_OBJECT_0);
                CloseHandle(child_h);
                CloseHandle(grand_h);
            }
        }
    }
}

#[cfg(test)]
mod failure_note_tests {
    use super::classify_sandbox_exit;
    use crate::sandbox::{SandboxHint, SandboxPlatform, SandboxRefusal};

    #[test]
    fn linux_unix_socket_limits_are_explained_even_with_network_access() {
        for network in [true, false] {
            let refusal =
                classify_sandbox_exit(SandboxPlatform::Linux, network, 1, "socket: Permission denied", None).unwrap();
            let note = refusal.render(SandboxPlatform::Linux, network, false, false);
            assert!(
                note.contains("Unix sockets")
                    && note.contains("multiprocessing")
                    && note.contains("psql")
                    && note.contains("Nix"),
                "{note}"
            );
            assert!(!refusal.render(SandboxPlatform::MacOs, network, false, false).contains("multiprocessing"));
        }
        #[cfg(target_os = "linux")]
        {
            let _sandbox = crate::sandbox::testing::SandboxOverride::availability(crate::sandbox::Availability::Ready);
            assert!(super::description(false, true).contains("Unix sockets"));
        }
    }

    #[test]
    fn linux_and_macos_do_not_claim_windows_protected_metadata_or_private_folders() {
        let git_err = "fatal: Unable to create '/work/.git/index.lock': Permission denied";
        for platform in [SandboxPlatform::Linux, SandboxPlatform::MacOs] {
            let refusal = classify_sandbox_exit(platform, false, 128, git_err, None).unwrap();
            assert_eq!(
                refusal,
                SandboxRefusal::PossibleHint {
                    category: SandboxHint::FilesystemAccess { folder: Some("/work/.git".into()) }
                }
            );
            let text = refusal.render(platform, false, false, false);
            assert!(!text.contains("project metadata"), "{platform:?} must not claim Windows metadata rules: {text}");
            assert!(!text.contains(".claude"), "{platform:?} must not claim Windows metadata rules: {text}");
            assert!(!text.contains("private"), "{platform:?} must not claim Windows private-folder rules: {text}");
            assert!(!text.contains("outside_sandbox"), "printed text must never recommend widening: {text}");
        }
        let win = classify_sandbox_exit(SandboxPlatform::Windows, false, 128, git_err, None).unwrap();
        assert_eq!(win, SandboxRefusal::PossibleHint { category: SandboxHint::ProtectedMetadata });
        let win_text = win.render(SandboxPlatform::Windows, false, false, false);
        assert!(win_text.contains("Windows sandbox") && win_text.contains(".git"), "{win_text}");
        assert!(!win_text.contains("outside_sandbox"), "printed text must never recommend widening: {win_text}");
    }

    #[test]
    fn printed_mxc_text_alone_never_forges_trusted_launcher_refusal() {
        // A command printing fake MXC launcher diagnostics must NOT become a trusted Launcher refusal.
        let fake = classify_sandbox_exit(
            SandboxPlatform::Windows,
            false,
            125,
            "MXC command failed: ProcessContainer could not start",
            None,
        );
        assert!(fake.is_none(), "spoofed stdout/stderr must not fabricate a launcher refusal: {fake:?}");

        // Only the trusted launcher sideband status produces SandboxRefusal::Launcher.
        let trusted = classify_sandbox_exit(
            SandboxPlatform::Windows,
            false,
            125,
            "",
            Some("ProcessContainer could not start".into()),
        )
        .unwrap();
        assert_eq!(trusted, SandboxRefusal::Launcher { reason: "ProcessContainer could not start".into() });
        let interactive = trusted.render(SandboxPlatform::Windows, false, false, false);
        assert!(interactive.contains("Windows sandbox launcher"), "{interactive}");
        let headless = trusted.render(SandboxPlatform::Windows, false, true, false);
        assert!(headless.contains("unattended") && headless.contains("do not retry"), "{headless}");
    }

    #[test]
    fn network_and_access_hints_respect_network_setting_and_never_flag_normal_errors() {
        for err in [
            "curl: (7) Failed to connect to 1.1.1.1 port 443",
            "SocketException: An attempt was made to access a socket in a way forbidden by its access permissions",
            "No such host is known",
        ] {
            let hint = classify_sandbox_exit(SandboxPlatform::Windows, false, 1, err, None).unwrap();
            assert_eq!(hint, SandboxRefusal::PossibleHint { category: SandboxHint::NetworkOff });
            let rendered = hint.render(SandboxPlatform::Windows, false, false, false);
            assert!(rendered.contains("network access off") && !rendered.contains("outside_sandbox"), "{rendered}");
        }
        assert!(
            classify_sandbox_exit(SandboxPlatform::Windows, true, 7, "curl: (7) Failed to connect", None).is_none()
        );
        assert!(
            classify_sandbox_exit(SandboxPlatform::Windows, false, 101, "error[E0425]: cannot find value `x`", None)
                .is_none()
        );
        assert!(classify_sandbox_exit(SandboxPlatform::Windows, false, 0, "Access is denied", None).is_none());
    }

    #[test]
    fn preparation_and_repeated_refusals_render_clearly_for_interactive_and_headless() {
        let prep = SandboxRefusal::Preparation { reason: "The working folder overlaps a private folder".into() };
        let first = prep.render(SandboxPlatform::Windows, false, false, false);
        assert!(first.contains("refused to prepare") && first.contains("Do not retry it unchanged"), "{first}");
        let again = prep.render(SandboxPlatform::Windows, false, false, true);
        assert!(again.contains("already reported"), "{again}");
        let headless = prep.render(SandboxPlatform::Windows, false, true, false);
        assert!(headless.contains("unattended") && headless.contains("do not retry"), "{headless}");
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_windows_shell_has_no_sandbox_temp_setup() {
        let cmd = super::shell("Write-Output hello");
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let joined = args.join(" ");
        assert!(!joined.contains("Packages\\sandbox."), "ordinary shell must not include MXC temp setup: {joined}");
        assert!(!joined.contains("$env:TMPDIR"), "ordinary shell must not touch TMPDIR: {joined}");
    }

    #[test]
    fn denied_build_cache_path_names_folder_in_refusal_hint() {
        let out = "UnauthorizedAccessException: Access to the path 'D:\\cargo-build\\registry\\cache.lock' is denied.";
        let refusal = classify_sandbox_exit(SandboxPlatform::Windows, false, 1, out, None).unwrap();
        assert_eq!(
            refusal,
            SandboxRefusal::PossibleHint {
                category: SandboxHint::FilesystemAccess { folder: Some(r"D:\cargo-build\registry".into()) }
            }
        );
        let text = refusal.render(SandboxPlatform::Windows, false, false, false);
        assert!(text.contains(r"D:\cargo-build\registry"), "refusal hint must name the denied folder: {text}");
        assert!(text.contains("Folders that commands may also write to in Sandbox"), "{text}");
        assert!(!text.contains("outside_sandbox"), "printed text must never recommend outside_sandbox: {text}");
    }

    #[test]
    fn preparation_runs_off_runtime_within_deadline_and_cancels_cleanly() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_time().build().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let main_thread = std::thread::current().id();
            // Told, not polled: on a loaded computer the worker may start after the deadline.
            let (ran, ran_on_blocking) = std::sync::mpsc::channel();

            // Inject a slow sandbox launcher to prove preparation runs off the runtime thread and obeys deadline.
            let _sb = crate::sandbox::testing::SandboxOverride::ready_with_launcher(move |_sb, cmd| {
                let _ = ran.send(std::thread::current().id() != main_thread);
                std::thread::sleep(std::time::Duration::from_millis(150));
                Ok(crate::sandbox::PreparedCommand {
                    command: cmd,
                    launcher_status: None,
                    container_record: None,
                    proxy: None,
                })
            });

            let sb = crate::sandbox::Sandbox::for_folder(dir.path(), false);
            let short = std::time::Duration::from_millis(30);
            let res = super::prepare_with_deadline(
                dir.path().to_path_buf(),
                "echo hi".into(),
                Vec::new(),
                Some(sb),
                tokio::time::Instant::now() + short,
                short,
                None,
            )
            .await;
            assert!(matches!(res, Err(super::PrepareError::TimedOut)), "slow prep must time out cleanly");
            assert!(
                ran_on_blocking.recv_timeout(std::time::Duration::from_secs(30)).unwrap(),
                "preparation must execute on a blocking worker thread, not the shared runtime thread"
            );
        });
    }

    /// B6: if settings change while waiting for a sandbox budget slot or during preparation,
    /// the final launch-time recheck must reject stale authorization and never spawn the command.
    #[test]
    fn policy_change_while_waiting_for_slot_or_preparing_refuses_launch() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_time().build().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let marker = dir.path().join("must-not-run.txt");
            let prep_entered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let prep_flag = prep_entered.clone();
            let _sb = crate::sandbox::testing::SandboxOverride::ready_with_launcher(move |_sb, cmd| {
                prep_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(120));
                Ok(crate::sandbox::PreparedCommand {
                    command: cmd,
                    launcher_status: None,
                    container_record: None,
                    proxy: None,
                })
            });

            let shared_rules = crate::rules::SharedRules::default();
            {
                let mut w = shared_rules.write().unwrap();
                w.auto = true;
                w.auto_network = true;
            }
            let mut cx = crate::tools::Context::new(dir.path().to_path_buf()).require_bash_approval();
            cx.bash_rules = Some(shared_rules.clone());

            let cmd_text = if cfg!(windows) {
                format!("[IO.File]::WriteAllText('{}', 'ran')", marker.display().to_string().replace('\'', "''"))
            } else {
                format!("echo ran > '{}'", marker.display())
            };
            let input_val = serde_json::json!({ "command": cmd_text });
            let input_map = input_val.as_object().unwrap().clone();
            let scope = {
                let guard = shared_rules.read().unwrap();
                crate::bash_approval::Scope::new_at(dir.path(), &guard, shared_rules.revision(), &input_val).unwrap()
            };
            cx.bash_approvals
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .ready
                .insert("req-b6".into(), crate::bash_approval::Ready::ByRule(scope));

            // Occupy all budget slots so `bash::run` genuinely waits for a slot, then flip
            // `auto_network = false` while waiting and release the slots.
            let budget = super::super::sandbox_budget::global();
            let max = budget.limits().max_concurrent;
            let mut held = Vec::new();
            for _ in 0..max {
                if let Ok(l) = budget.try_acquire() {
                    held.push(l);
                }
            }
            let rules_changer = shared_rules.clone();
            let changer = tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                rules_changer.write().unwrap().auto_network = false;
                drop(held);
            });

            let res = super::run(&cx, "req-b6", &input_map, &[]).await;
            changer.await.unwrap();
            let err = res.expect_err("changed policy during slot wait must refuse launch (B6)");
            assert!(err.contains("request approval again"), "{err}");
            assert!(!marker.exists(), "command must not have spawned after policy change");

            // Also verify change DURING preparation (after slot acquired) refuses launch.
            let scope2 = {
                let guard = shared_rules.read().unwrap();
                crate::bash_approval::Scope::new_at(dir.path(), &guard, shared_rules.revision(), &input_val).unwrap()
            };
            cx.bash_approvals
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .ready
                .insert("req-b6-prep".into(), crate::bash_approval::Ready::ByRule(scope2));
            prep_entered.store(false, std::sync::atomic::Ordering::SeqCst);
            let rules_changer2 = shared_rules.clone();
            let entered2 = prep_entered.clone();
            let changer2 = tokio::spawn(async move {
                while !entered2.load(std::sync::atomic::Ordering::SeqCst) {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                rules_changer2.write().unwrap().auto = false;
            });
            let res2 = super::run(&cx, "req-b6-prep", &input_map, &[]).await;
            changer2.await.unwrap();
            let err2 = res2.expect_err("changed policy during preparation must refuse launch (B6)");
            assert!(err2.contains("request approval again"), "{err2}");
            assert!(!marker.exists(), "command must not have spawned after mid-prep policy change");
        });
    }
}
