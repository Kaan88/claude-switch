//! The sandbox on Windows. docs/NATIVE-WINDOWS-SANDBOX.md says what enforces each promise, what
//! does not hold, and what the setup changes.
//!
//! Three processes take part in a command: Switch starts the *launcher* (its own program, as the
//! user), which signs a local account of the sandbox's own in and starts the *helper* there, which
//! gives up every right it can and starts the command.

use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

mod accounts;
mod acl;
mod guard;
mod inside;
mod job;
mod launch;
mod probe;
mod setup;
mod state;
mod sys;
mod wfp;

pub use setup::{remove, set_up};
pub use state::use_instance;

use super::Sandbox;

/// The first argument that makes Claude Switch's program one of the sandbox's parts.
pub const FLAG: &str = "--native-sandbox";
/// What a command that never started answers, as shells do for one they cannot run.
const NOT_STARTED: i32 = 125;

static HELPER: OnceLock<PathBuf> = OnceLock::new();

/// The program that answers [`FLAG`]: this one, unless a test names another.
pub fn use_helper(path: PathBuf) {
    let _ = HELPER.set(path);
}

fn helper() -> Result<PathBuf, String> {
    match HELPER.get() {
        Some(p) => Ok(p.clone()),
        None => std::env::current_exe().map_err(|e| format!("this program cannot be found: {e}")),
    }
}

/// Answers the arguments after [`FLAG`] and gives the exit code.
pub fn entry(args: Vec<OsString>) -> i32 {
    guard::allowed().and_then(|()| part(&args)).unwrap_or_else(|why| {
        eprintln!("The command did not run: {why}.");
        NOT_STARTED
    })
}

fn part(args: &[OsString]) -> Result<i32, String> {
    let text = |i: usize| args.get(i).and_then(|a| a.to_str()).unwrap_or_default().to_owned();
    match text(0).as_str() {
        how @ ("run" | "trial") if args.len() > 4 => {
            use_instance(&text(1));
            launch::run(Path::new(&args[3]), text(2) == "network", &args[4..], how == "trial")
        }
        "inside" => inside::run(),
        "elevated" => setup::serve(&text(1)).map(|()| 0),
        _ => Err("these arguments are not the sandbox's".into()),
    }
}

pub fn available() -> Result<(), String> {
    guard::allowed()?;
    let setup = state::Setup::load(&state::Place::own()?)?;
    setup.is_ready()?;
    state::password(&setup.root, false).map(drop)
}

/// Whether anything of a setup is on this computer, finished or not: something to remove.
pub fn present() -> bool {
    let Ok(place) = state::Place::own() else { return false };
    place.root().is_ok_and(|r| r.exists())
        || [place.group(), place.account(false), place.account(true)].iter().any(|n| accounts::exists(n))
}

pub fn temp() -> Option<PathBuf> {
    Some(state::Place::own().ok()?.root().ok()?.join("tmp"))
}

pub fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
    launcher(sandbox, cmd, "run")
}

fn launcher(sandbox: &Sandbox, cmd: Command, how: &str) -> Result<Command, String> {
    guard::allowed()?;
    let folder = sandbox.writable.first().ok_or("The sandbox has no folder.")?;
    let mut out = Command::new(helper()?);
    out.arg(FLAG).arg(how).arg(state::instance()).arg(if sandbox.network { "network" } else { "offline" });
    out.arg(folder).arg(cmd.get_program()).args(cmd.get_args()).stdin(Stdio::null());
    if let Some(dir) = cmd.get_current_dir() {
        out.current_dir(dir);
    }
    for (k, v) in cmd.get_envs() {
        match v {
            Some(v) => out.env(k, v),
            None => out.env_remove(k),
        };
    }
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        out.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(out)
}

/// How long a first command may take: a machine where it takes longer has something wrong with it.
const TRIAL: Duration = Duration::from_secs(30);

/// One command in each of the two accounts, so that a setup that does not work is never offered.
fn try_out() -> Result<(), String> {
    let temp = temp().ok_or("the sandbox's folder cannot be found")?;
    for network in [false, true] {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "exit 7"]).current_dir(&temp);
        let sandbox = Sandbox { writable: vec![temp.clone()], network };
        let (code, said) = limited(launcher(&sandbox, cmd, "trial")?, TRIAL)?;
        if code != Some(7) {
            return Err(format!("a first command did not run in the sandbox: {}", said.trim()));
        }
    }
    Ok(())
}

/// Runs a command for no longer than `limit`, then ends it. Its exit code, and what it said on
/// standard error.
fn limited(mut cmd: Command, limit: Duration) -> Result<(Option<i32>, String), String> {
    let start = |e| format!("a first command did not start: {e}");
    let mut child = cmd.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(start)?;
    let mut errors = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(e) = &mut errors {
            let _ = e.read_to_string(&mut text);
        }
        text
    });
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok((status.code(), reader.join().unwrap_or_default())),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                // The launcher's end closes its job, which ends the rest.
                let _ = child.kill();
                return Err(format!("a first command did not finish in {} seconds", limit.as_secs()));
            }
            Err(e) => return Err(format!("a first command cannot be waited for: {e}")),
        }
    }
}
