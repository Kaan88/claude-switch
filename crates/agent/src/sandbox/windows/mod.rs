//! The sandbox on Windows. docs/NATIVE-WINDOWS-SANDBOX.md says what enforces each promise, what
//! does not hold, and what the setup changes.
//!
//! Three processes take part in a command: Switch starts the *launcher* (its own program, as the
//! user), which signs a local account of the sandbox's own in and starts the *helper* there, which
//! gives up every right it can and starts the command.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

mod accounts;
mod acl;
mod inside;
mod job;
mod launch;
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
    let text = |i: usize| args.get(i).and_then(|a| a.to_str()).unwrap_or_default().to_owned();
    let done = match text(0).as_str() {
        "run" if args.len() > 4 => {
            use_instance(&text(1));
            launch::run(Path::new(&args[3]), text(2) == "network", &args[4..])
        }
        "inside" => inside::run(),
        "elevated" => setup::serve(&text(1)).map(|()| 0),
        _ => Err("these arguments are not the sandbox's".into()),
    };
    done.unwrap_or_else(|why| {
        eprintln!("The command did not run: {why}.");
        NOT_STARTED
    })
}

pub fn available() -> Result<(), String> {
    let place = state::Place::own()?;
    let setup = state::Setup::load(&place)?;
    state::password(&setup.root, false).map(drop)
}

pub fn temp() -> Option<PathBuf> {
    Some(state::Place::own().ok()?.root().ok()?.join("tmp"))
}

pub fn command(sandbox: &Sandbox, cmd: Command) -> Result<Command, String> {
    let folder = sandbox.writable.first().ok_or("The sandbox has no folder.")?;
    let mut out = Command::new(helper()?);
    out.arg(FLAG).arg("run").arg(state::instance()).arg(if sandbox.network { "network" } else { "offline" });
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

/// One command in each of the two accounts, so that a setup that does not work is never offered.
fn try_out() -> Result<(), String> {
    let temp = temp().ok_or("the sandbox's folder cannot be found")?;
    for network in [false, true] {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "exit 7"]).current_dir(&temp);
        let sandbox = Sandbox { writable: vec![temp.clone()], network };
        let out = command(&sandbox, cmd)?.output().map_err(|e| format!("a first command did not start: {e}"))?;
        if out.status.code() != Some(7) {
            let said = String::from_utf8_lossy(&out.stderr);
            return Err(format!("a first command did not run in the sandbox: {}", said.trim()));
        }
    }
    Ok(())
}
