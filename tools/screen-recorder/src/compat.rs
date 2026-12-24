//! `recorder compat`: records every script in `scripts/` from the installed Claude Code, has
//! Chat's own readers check each recording against `expect/` (the app's ignored `cli_compat`
//! test), and writes a report. One worker does the work; the screen (`tui`) or plain lines show it.
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::record::{Abort, Helper, Launch, Recorder};

const USAGE: &str = "\
recorder compat [options]     (see README.md)
  --config-dir DIR        the account to record with (its CLAUDE_CONFIG_DIR); without it the
                          signed-in account that was used least recently
  --oauth-token-env NAME  record with the subscription token (`claude setup-token`) in this
                          variable and a scratch config folder; when it is empty or unset, the
                          API key of --api-key-env is used instead
  --api-key-env NAME      record with the API key in this variable and a scratch config folder
  --model NAME            default haiku
  --only a,b              only these scripts
  --out DIR               where recordings and the report go
  --retries N             record a script again when its states do not match (default 1)
  --only-if-new-version   do nothing when this Claude Code version was already checked
  --plain | --ci          plain lines instead of the screen (also when output is not a terminal)
  --repo DIR              the claude-switch checkout (default: the one this was built from)";

/// Dollars per million tokens (input, output) by model family; a cache write costs 1.25 times
/// the input price and a cache read a tenth of it. Rough on purpose: the estimate only counts
/// what the transcripts hold.
const PRICES: [(&str, f64, f64); 5] =
    [("haiku-5", 0.10, 0.50), ("haiku-4", 1.0, 5.0), ("sonnet", 2.0, 10.0), ("opus", 4.0, 20.0), ("", 0.10, 0.50)];
/// The variable Claude Code reads a subscription token from (`claude setup-token`).
pub const TOKEN_VAR: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// The variable Claude Code reads an API key from.
pub const KEY_VAR: &str = "ANTHROPIC_API_KEY";

/// How many run folders are kept under the default place.
const KEPT_RUNS: usize = 5;

pub struct Options {
    pub repo: PathBuf,
    pub config_dir: Option<PathBuf>,
    pub api_key_env: Option<String>,
    pub oauth_token_env: Option<String>,
    pub model: String,
    pub only: Vec<String>,
    pub out: Option<PathBuf>,
    pub retries: u32,
    pub only_if_new: bool,
    pub plain: bool,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        repo: Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        config_dir: None,
        api_key_env: None,
        oauth_token_env: None,
        model: "haiku".to_owned(),
        only: Vec::new(),
        out: None,
        retries: 1,
        only_if_new: false,
        plain: !std::io::stdout().is_terminal(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().cloned().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--config-dir" => o.config_dir = Some(value()?.into()),
            "--api-key-env" => o.api_key_env = Some(value()?),
            "--oauth-token-env" => o.oauth_token_env = Some(value()?),
            "--model" => o.model = value()?,
            "--only" => o.only = value()?.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect(),
            "--out" => o.out = Some(value()?.into()),
            "--retries" => o.retries = value()?.parse().map_err(|_| "--retries needs a number".to_owned())?,
            "--repo" => o.repo = value()?.into(),
            "--only-if-new-version" => o.only_if_new = true,
            "--plain" | "--ci" => o.plain = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(o)
}

/// One script with what its `#:` header lines say.
#[derive(Clone)]
pub struct Script {
    pub name: String,
    pub body: String,
    /// More arguments for `claude`; `{scripts}` is the scripts folder.
    pub args: Vec<String>,
    /// More variables for `claude` (`#: env NAME=value`, one per line).
    pub env: Vec<(String, String)>,
    /// `#: memory-root`: `claude` is told where its memory is, as Claude Switch tells a further
    /// account whose `projects` folder is a link (see `memory_root`).
    pub memory_root: bool,
    /// `#: write-junction`: make `work/linked` point to a sibling of the scratch work folder.
    pub write_junction: bool,
    pub cols: u16,
    pub rows: u16,
    /// About how long it takes, for the time left.
    pub seconds: u64,
}

fn scripts(dir: &Path) -> Result<Vec<Script>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .collect();
    files.sort();
    let folder = dir.to_string_lossy().replace('\\', "/");
    let mut out = Vec::new();
    for file in files {
        let body = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut script = Script {
            name: file.file_stem().unwrap().to_string_lossy().into_owned(),
            args: Vec::new(),
            env: Vec::new(),
            memory_root: false,
            write_junction: false,
            cols: 100,
            rows: 40,
            seconds: 45,
            body: String::new(),
        };
        for line in body.lines().filter_map(|l| l.strip_prefix("#:")) {
            let (key, value) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
            let number = |what: &str| value.trim().parse::<u64>().map_err(|_| format!("{}: {what}", file.display()));
            match key {
                "args" => script.args = value.split_whitespace().map(|a| a.replace("{scripts}", &folder)).collect(),
                "seconds" => script.seconds = number("#: seconds N")?,
                "memory-root" if value.trim().is_empty() => script.memory_root = true,
                "write-junction" if value.trim().is_empty() => script.write_junction = true,
                "env" => script.env.push(script_variable(value.trim()).ok_or(format!(
                    "{}: `#: env NAME=value`, NAME in capitals and not CLAUDE_CONFIG_DIR or ANTHROPIC_*",
                    file.display()
                ))?),
                "size" => {
                    let (cols, rows) =
                        value.trim().split_once(' ').ok_or(format!("{}: #: size C R", file.display()))?;
                    script.cols = cols.parse().map_err(|_| "columns".to_owned())?;
                    script.rows = rows.parse().map_err(|_| "rows".to_owned())?;
                }
                _ => return Err(format!("{}: unknown header `#: {key}`", file.display())),
            }
        }
        script.body = body;
        out.push(script);
    }
    Ok(out)
}

/// A script's variable for `claude`: a plain name in capitals, never the account's folder or a key.
fn script_variable(pair: &str) -> Option<(String, String)> {
    let (name, value) = pair.split_once('=')?;
    let plain = !name.is_empty() && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    let refused = name == "CLAUDE_CONFIG_DIR" || name == TOKEN_VAR || name.starts_with("ANTHROPIC_");
    (plain && !refused).then(|| (name.to_owned(), value.to_owned()))
}

#[derive(Clone, PartialEq)]
pub enum Status {
    Queued,
    Recording,
    Checking,
    Pass,
    Fail,
    Skipped(String),
    Error(String),
}

#[derive(Clone)]
pub struct Diff {
    pub key: String,
    pub expected: String,
    pub got: String,
}

#[derive(Clone)]
pub struct StateResult {
    pub name: String,
    pub diffs: Vec<Diff>,
}

pub struct Row {
    pub script: Script,
    pub status: Status,
    pub attempt: u32,
    pub started: Option<Instant>,
    pub took: Option<Duration>,
    pub states: Vec<StateResult>,
    /// Why the recording ended early, if it did.
    pub note: String,
}

impl Row {
    pub fn finished(&self) -> bool {
        !matches!(self.status, Status::Queued | Status::Recording | Status::Checking)
    }

    pub fn failed(&self) -> Vec<&StateResult> {
        self.states.iter().filter(|s| !s.diffs.is_empty()).collect()
    }
}

#[derive(Clone, Default)]
pub struct Cost {
    pub requests: usize,
    pub dollars: f64,
}

pub struct Shared {
    pub rows: Vec<Row>,
    pub queue: VecDeque<usize>,
    /// What the worker is doing, for the header.
    pub phase: String,
    pub version: String,
    pub last_tested: Option<String>,
    pub account: String,
    pub model: String,
    pub started: Instant,
    /// How long the run took once every script was done.
    pub took: Option<Duration>,
    pub cost: Cost,
    /// Record types in the run's transcripts that Switch has not classified.
    pub records: crate::records::Unknown,
    pub out: PathBuf,
    pub report: Option<PathBuf>,
    /// Why nothing (more) can run.
    pub fatal: Option<String>,
    /// Nothing queued and nothing running: the report is written.
    pub done: bool,
    /// Lines for the plain output.
    pub lines: Vec<String>,
    /// The app's test program, once built.
    pub check: Option<PathBuf>,
}

impl Shared {
    pub fn counts(&self) -> (usize, usize, usize) {
        let count = |f: fn(&Status) -> bool| self.rows.iter().filter(|r| f(&r.status)).count();
        (
            count(|s| *s == Status::Pass),
            count(|s| matches!(s, Status::Fail | Status::Error(_))),
            count(|s| matches!(s, Status::Skipped(_))),
        )
    }

    /// Seconds the queued and running scripts are expected to take still.
    pub fn left(&self) -> u64 {
        self.rows
            .iter()
            .map(|row| match row.status {
                Status::Queued => row.script.seconds,
                Status::Recording | Status::Checking => {
                    row.script.seconds.saturating_sub(row.started.map_or(0, |s| s.elapsed().as_secs()))
                }
                _ => 0,
            })
            .sum()
    }
}

/// The lock, also after a thread panicked while it held it: the run's state is only shown and
/// reported, and the screen and the clean-up must still get to it.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct Run {
    pub shared: Arc<Mutex<Shared>>,
    pub live: Arc<Mutex<Vec<String>>>,
    /// Ends the script being recorded.
    pub stop: Arc<AtomicBool>,
    /// Ends the worker once it is idle.
    pub quit: Arc<AtomicBool>,
}

/// Where everything of one run lives, and how `claude` is started.
struct Setup {
    options: Options,
    /// `%TEMP%\cs-compat`: the work folder and, with an API key, the config folder.
    scratch: PathBuf,
    work: PathBuf,
    /// The transcripts of the work folder, under the account's `projects`.
    project: PathBuf,
    env: Vec<(String, String)>,
    base: PathBuf,
}

pub fn mmss(time: Duration) -> String {
    format!("{}:{:02}", time.as_secs() / 60, time.as_secs() % 60)
}

/// The work folder as Claude Code spells it: `%TEMP%` can be an 8.3 path
/// (`C:\Users\LONGUS~1\AppData\Local\Temp`), while Claude Code names the project folder after
/// the long one. `canonicalize` gives the long names (as the app's own path checks use it); its
/// `\?\` prefix is dropped, as in `core::share::plain_path`. A path that cannot be resolved, or
/// is not on a drive letter, is kept as given.
fn long_path(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let Ok(canonical) = std::fs::canonicalize(path) else { return path.to_path_buf() };
    let mut parts = canonical.components();
    let mut out = match parts.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) | Prefix::Disk(drive) => PathBuf::from(format!("{}:", char::from(drive))),
            _ => return path.to_path_buf(),
        },
        Some(root @ Component::RootDir) => PathBuf::from(root.as_os_str()),
        _ => return path.to_path_buf(),
    };
    out.extend(parts);
    out
}

/// The folder Claude Code keeps a work folder's transcripts in: every character that is not a
/// letter or digit becomes `-`. `work` is the long path ([`long_path`]).
fn project_name(work: &Path) -> String {
    work.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The variable Claude Switch sets for a session of a further account whose `projects` folder is a
/// link to the first account's (`core::launch::MEMORY_VAR`): Claude Code then keeps a project's
/// memory in `<its value>/projects/<project>/memory`. It is internal to Claude Code, so the script
/// `memory-write` checks that it still works.
const MEMORY_VAR: &str = "CLAUDE_CODE_REMOTE_MEMORY_DIR";

/// Prepare the symlink permission check without sending keys to Claude Code or passing `mklink`
/// through Git Bash (which can rewrite `/J` as a path). Both paths stay in the recorder's scratch
/// folder. Check the resolved destination before spending a model request.
fn write_junction(work: &Path) -> Result<(), String> {
    let target = work.with_file_name("linked-target");
    // A failed or stopped attempt may have written note.md. The prompt must be for a new file.
    match std::fs::remove_dir_all(&target) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
    let output = crate::record::without_secrets(&mut Command::new("cmd.exe"))
        .current_dir(work)
        .args(["/D", "/C", "mklink", "/J", "linked", r"..\linked-target"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("mklink {}: {}", output.status, String::from_utf8_lossy(&output.stderr).trim()));
    }
    let linked = work.join("linked").canonicalize().map_err(|e| e.to_string())?;
    let target = target.canonicalize().map_err(|e| e.to_string())?;
    if linked != target {
        return Err("linked does not resolve to the scratch target".to_owned());
    }
    Ok(())
}

/// For `#: memory-root`: the folder `claude` is told its memory is under, and in a few words
/// which one. With an account whose `projects` is a link to the first account's, it is the folder
/// Claude Switch names (its own rule, through the check's test program `cli_memory_root`), so the
/// memory is the real one of the scratch project and goes with it. With any other account (the
/// first, one with a `projects` folder of its own, an API key) it is a `.claude` folder in the
/// scratch folder: the same thing as far as Claude Code sees, a memory folder outside the work
/// folder, under a `.claude` folder, that is not in its config folder.
fn memory_root(
    setup: &Setup,
    helper: Option<&Helper>,
    out: &Path,
    stop: &Arc<AtomicBool>,
) -> Result<(PathBuf, &'static str), String> {
    let config = setup.env.iter().find(|(name, _)| name == "CLAUDE_CONFIG_DIR").map(|(_, value)| PathBuf::from(value));
    if let (Some(helper), Some(config)) = (helper, config) {
        let linked = crate::record::linked_memory_root(helper, &config, out, stop.clone())
            .map_err(|why| format!("memory-root: {why}"))?;
        if let Some(root) = linked {
            return Ok((root, "the account's projects folder is a link: the folder Claude Switch names"));
        }
    }
    let root = setup.scratch.join("memory-root").join(".claude");
    std::fs::create_dir_all(root.join("projects")).map_err(|e| format!("{}: {e}", root.display()))?;
    // As it is on disk and spelled plainly: Claude Code compares paths as text.
    let real = std::fs::canonicalize(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    Ok((plain_path(&real), "a scratch folder: the account's projects folder is not a link"))
}

/// Windows' long-path prefix, which `canonicalize` gives and other programs do not spell.
const LONG_PATH: &str = r"\\?\";

/// A canonical path without Windows' long-path prefix.
fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_prefix(LONG_PATH).unwrap_or(&text))
}

fn local_data() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("claude-switch-cli-compat")
}

/// `YYYYMMDD-HHMMSS` (UTC) from the clock.
fn stamp() -> String {
    let secs = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = (secs / 86400, secs % 86400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

fn claude_version() -> Result<String, String> {
    let output = if cfg!(windows) {
        crate::record::without_secrets(&mut Command::new("cmd")).args(["/c", "claude", "--version"]).output()
    } else {
        crate::record::without_secrets(&mut Command::new("claude")).arg("--version").output()
    };
    let output = output.map_err(|e| format!("claude --version: {e}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.split_whitespace().next().unwrap_or_default();
    if version.is_empty() {
        Err("claude --version printed nothing: is Claude Code installed?".to_owned())
    } else {
        Ok(version.to_owned())
    }
}

/// The signed-in accounts on this machine: `~/.claude` and `~/.claude-accounts/<name>/cli`, each
/// with when its `projects` folder was last written.
fn accounts() -> Vec<(PathBuf, SystemTime)> {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from) else {
        return Vec::new();
    };
    let mut dirs = vec![home.join(".claude")];
    if let Ok(entries) = std::fs::read_dir(home.join(".claude-accounts")) {
        dirs.extend(entries.filter_map(Result::ok).map(|e| e.path().join("cli")));
    }
    dirs.into_iter()
        .filter(|dir| dir.join(".credentials.json").is_file())
        .map(|dir| {
            let newest = std::fs::read_dir(dir.join("projects"))
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter_map(|e| e.metadata().and_then(|m| m.modified()).ok())
                .max()
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (dir, newest)
        })
        .collect()
}

/// "idiot" for `…\.claude-accounts\idiot\cli`, else the folder's own name.
fn account_name(dir: &Path) -> String {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match dir.parent() {
        Some(parent) if name(dir) == "cli" => name(parent),
        _ => name(dir),
    }
}

fn setup(options: Options) -> Result<(Setup, String), String> {
    let scratch = std::env::temp_dir().join("cs-compat");
    let work = scratch.join("work");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    // Claude Code runs in, and names its project folder after, the long path.
    let work = long_path(&work);
    let (config, account, mut env) = if let Some((var, secret, account)) = credential(&options)? {
        // A config folder of its own that says: the first-run screens are done, and (for an API
        // key) this key may be used, Claude Code keeping its last 20 characters. Without it the
        // CLI asks. A subscription token needs no approval: the variable alone signs in, and
        // since the child gets no ANTHROPIC_* variable (`record::removed_vars`) the token is used.
        let config = scratch.join("config");
        std::fs::create_dir_all(&config).map_err(|e| e.to_string())?;
        std::fs::write(config.join(".claude.json"), scratch_config(var, &secret).to_string())
            .map_err(|e| e.to_string())?;
        (config, account.to_owned(), vec![(var.to_owned(), secret)])
    } else {
        let config = match &options.config_dir {
            Some(dir) => dir.clone(),
            None => {
                let mut found = accounts();
                found.sort_by_key(|(_, used)| *used);
                found.into_iter().next().map(|(dir, _)| dir).ok_or("no signed-in account found: pass --config-dir")?
            }
        };
        if !config.is_dir() {
            return Err(format!("{} is not a folder", config.display()));
        }
        let name = account_name(&config);
        (config, name, Vec::new())
    };
    env.push(("CLAUDE_CONFIG_DIR".to_owned(), config.to_string_lossy().into_owned()));
    let project = config.join("projects").join(project_name(&work));
    let base = local_data();
    Ok((Setup { options, scratch, work, project, env, base }, account))
}

/// What the run signs in with, when not with an account's folder: the subscription token of
/// `--oauth-token-env` when that variable holds one, else the API key of `--api-key-env` (the
/// variable Claude Code reads, the value trimmed, and how the account is named on screen).
/// `None` without either option.
fn credential(options: &Options) -> Result<Option<(&'static str, String, &'static str)>, String> {
    credential_from(options, |name| std::env::var(name).ok())
}

fn credential_from(
    options: &Options,
    var: impl Fn(&str) -> Option<String>,
) -> Result<Option<(&'static str, String, &'static str)>, String> {
    let read = |name: &str| var(name).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    if let Some(name) = &options.oauth_token_env {
        if let Some(token) = read(name) {
            return Ok(Some((TOKEN_VAR, token, "subscription token")));
        }
        if options.api_key_env.is_none() {
            return Err(format!("{name} is not set"));
        }
    }
    match &options.api_key_env {
        Some(name) => Ok(Some((KEY_VAR, read(name).ok_or(format!("{name} is not set"))?, "API key"))),
        None => Ok(None),
    }
}

/// The scratch config folder's `.claude.json`: the first-run screens done (the theme, the
/// sign-in), and an API key approved by its last 20 characters.
fn scratch_config(var: &str, secret: &str) -> serde_json::Value {
    if var == KEY_VAR {
        let tail: String = secret.chars().skip(secret.chars().count().saturating_sub(20)).collect();
        serde_json::json!({
            "hasCompletedOnboarding": true,
            "customApiKeyResponses": { "approved": [tail], "rejected": [] },
        })
    } else {
        serde_json::json!({ "hasCompletedOnboarding": true })
    }
}

/// The variables that may hold a secret: Claude Code's own two, `REC_ENV` and the names given.
fn secret_vars(options: &Options) -> Vec<String> {
    let given = options.api_key_env.iter().chain(&options.oauth_token_env).cloned();
    let mut all: Vec<String> =
        [KEY_VAR.to_owned(), TOKEN_VAR.to_owned(), "REC_ENV".to_owned()].into_iter().chain(given).collect();
    all.sort();
    all.dedup();
    all
}

/// Folders of an account in which Claude Code keeps files named after a session.
const SESSION_FOLDERS: [&str; 5] = ["plans", "session-env", "file-history", "todos", "tasks"];

/// Removes the scratch folder and what the run left in the account's folder: the transcripts
/// (only the `projects` folder named after the scratch work folder) and the files named after
/// those sessions (a plan, a session's environment and file history).
fn clean(setup: &Setup) {
    if setup.project.file_name().is_some_and(|n| n.to_string_lossy().ends_with("-cs-compat-work")) {
        let sessions: Vec<String> = std::fs::read_dir(&setup.project)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
            .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .filter(|id| id.len() == 36)
            .collect();
        if let Some(config) = setup.project.parent().and_then(Path::parent) {
            for folder in SESSION_FOLDERS {
                for entry in std::fs::read_dir(config.join(folder)).into_iter().flatten().filter_map(Result::ok) {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if sessions.iter().any(|id| name.contains(id.as_str())) {
                        let path = entry.path();
                        let _ =
                            if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&setup.project);
    }
    let _ = std::fs::remove_dir_all(&setup.scratch);
}

/// What the transcripts of the scratch project say the run used.
fn cost(project: &Path) -> Cost {
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "jsonl") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(project, &mut files);
    // A message is written once per content block, each time with its usage so far: the last wins.
    let mut messages: HashMap<String, f64> = HashMap::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        for line in text.lines() {
            let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else { continue };
            let message = &entry["message"];
            let (Some(id), Some(usage)) = (message["id"].as_str(), message["usage"].as_object()) else { continue };
            let model = message["model"].as_str().unwrap_or_default();
            let (_, input, output) = PRICES.iter().find(|(family, ..)| model.contains(family)).unwrap();
            let tokens = |key: &str| usage.get(key).and_then(serde_json::Value::as_f64).unwrap_or(0.0);
            let dollars = (tokens("input_tokens") * input
                + tokens("cache_creation_input_tokens") * input * 1.25
                + tokens("cache_read_input_tokens") * input * 0.1
                + tokens("output_tokens") * output)
                / 1e6;
            messages.insert(id.to_owned(), dollars);
        }
    }
    Cost { requests: messages.len(), dollars: messages.values().sum::<f64>().max(0.0) }
}

/// Runs a command to its end with its output in `log` (its standard output in `out` when one is
/// given), unless asked to stop.
fn run_logged(mut command: Command, log: &Path, out: Option<&Path>, stop: &AtomicBool) -> Result<bool, String> {
    let create = |path: &Path| std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()));
    let errors = create(log)?;
    let output = match out {
        Some(path) => create(path)?,
        None => errors.try_clone().map_err(|e| e.to_string())?,
    };
    let name = command.get_program().to_string_lossy().into_owned();
    let mut child =
        command.stdin(Stdio::null()).stdout(output).stderr(errors).spawn().map_err(|e| format!("{name}: {e}"))?;
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status.success());
        }
        if stop.load(Ordering::Relaxed) {
            // The whole tree, before the scrub that follows: no writer left to append after it.
            crate::record::end_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err("stopped".to_owned());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The API key or the subscription token goes to `claude` alone: never to cargo, the build
/// scripts and proc macros it runs, or the check's test program.
fn without_key(command: &mut Command, setup: &Setup) {
    for name in secret_vars(&setup.options) {
        command.env_remove(name);
    }
}

/// `cargo test --no-run` for the app, with the lock file as it is and without the API key.
fn build_command(setup: &Setup) -> Command {
    let mut command = Command::new("cargo");
    command.arg("test").arg("--locked").arg("--manifest-path").arg(setup.options.repo.join("Cargo.toml"));
    command.args(["-p", "claude-switch", "--no-run", "--message-format=json-render-diagnostics"]);
    without_key(&mut command, setup);
    command
}

/// Builds the app's tests and gives the test program: the check runs it directly, so each check
/// takes a moment and a source file changed meanwhile cannot break a run half way.
fn build_check(setup: &Setup, out: &Path, stop: &AtomicBool) -> Result<PathBuf, String> {
    let command = build_command(setup);
    let (log, messages) = (out.join("build.log"), out.join("build.json"));
    let failed = || format!("the check does not build (see {}):\n{}", log.display(), tail(&log, 8));
    if !run_logged(command, &log, Some(&messages), stop)? {
        return Err(failed());
    }
    let text = std::fs::read_to_string(&messages).unwrap_or_default();
    let _ = std::fs::remove_file(&messages);
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["profile"]["test"] == true)
        .filter(|m| m["target"]["name"] == "claude-switch")
        .filter_map(|m| m["executable"].as_str().map(PathBuf::from))
        .next_back()
        .ok_or_else(failed)
}

fn tail(log: &Path, lines: usize) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Chat's readers over one script's recordings: the app's `cli_compat` test, and its summary.
fn check(setup: &Setup, run: &Run, out: &Path, script: &str) -> Result<Vec<StateResult>, String> {
    let summary = out.join(script).join("check.json");
    let log = out.join(script).join("check.log");
    let _ = std::fs::remove_file(&summary);
    let program = lock(&run.shared).check.clone().ok_or("the check was not built")?;
    let mut command = Command::new(program);
    without_key(&mut command, setup);
    command.args(["cli_compat", "--ignored", "--nocapture"]);
    command.env("CS_COMPAT_RECORDINGS", out);
    command.env("CS_COMPAT_EXPECT", setup.options.repo.join("tools/screen-recorder/expect"));
    command.env("CS_COMPAT_ONLY", script).env("CS_COMPAT_SUMMARY", &summary);
    run_logged(command, &log, None, &run.stop)?;
    let text = std::fs::read_to_string(&summary)
        .map_err(|_| format!("the check did not run (see {}):\n{}", log.display(), tail(&log, 6)))?;
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", summary.display()))?;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    Ok(json["states"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|state| StateResult {
            name: text(&state["state"]),
            diffs: state["diffs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| Diff { key: text(&d["key"]), expected: text(&d["expected"]), got: text(&d["got"]) })
                .collect(),
        })
        .collect())
}

fn say(run: &Run, line: String) {
    lock(&run.shared).lines.push(line);
}

/// The secret values the run signs in with (none with an account's folder).
fn secrets(setup: &Setup) -> Vec<&str> {
    setup.env.iter().filter(|(name, _)| name == KEY_VAR || name == TOKEN_VAR).map(|(_, value)| value.as_str()).collect()
}

/// Takes any copy of the run's secret out of what is under `dir` (`record::scrub`), saying so.
fn scrub(setup: &Setup, run: &Run, dir: &Path) {
    let done = crate::record::scrub(dir, &secrets(setup));
    if done.changed > 0 {
        let changed = done.changed;
        say(run, format!("          the sign-in secret was found in {changed} file(s) and replaced with [secret]"));
    }
    for why in done.failed {
        say(run, format!("          not scrubbed: {why}"));
    }
}

/// Records one script and checks it; the row holds the result. Whatever it wrote is scrubbed of
/// the run's secret however it ended.
fn run_script(setup: &Setup, run: &Run, i: usize) {
    record_and_check(setup, run, i);
    let (out, name) = {
        let shared = lock(&run.shared);
        (shared.out.clone(), shared.rows[i].script.name.clone())
    };
    scrub(setup, run, &out.join(name));
}

/// Moves the recordings of a try that did not read as expected to `<script>.try<attempt>` beside
/// the script's folder, which the next try then writes afresh: the uploaded run keeps what the
/// misread screens showed, not only the try that passed (a flaky `blocked` on 2.1.351 read its idle
/// screens as `unknown` once and its recording was gone). The check reads only the folder named
/// after the script, so a kept try changes no result. It was scrubbed when its try ended
/// (`run_script`). Says what it did, for the run's lines.
pub(crate) fn keep_failed_try(out: &Path, name: &str, attempt: u32) -> String {
    keep_failed_try_by(out, name, attempt, &mut |from, to| std::fs::rename(from, to), &mut || {
        std::thread::sleep(Duration::from_millis(100))
    })
}

/// How often the rename is tried before the folder is copied instead.
const KEEP_TRIES: u32 = 10;

/// [`keep_failed_try`] with the rename and the pause between tries given. On Windows a rename
/// fails while a file inside is still open (the scrub has just read every file, and a virus
/// scanner may hold one), and the next try would then wipe the folder: so the rename is tried
/// for about a second, and then the folder is copied and the original removed.
fn keep_failed_try_by(
    out: &Path,
    name: &str,
    attempt: u32,
    rename: &mut dyn FnMut(&Path, &Path) -> std::io::Result<()>,
    pause: &mut dyn FnMut(),
) -> String {
    let from = out.join(name);
    if !from.is_dir() {
        return "nothing recorded to keep".to_owned();
    }
    let kept = format!("{name}.try{attempt}");
    let to = out.join(&kept);
    let _ = std::fs::remove_dir_all(&to);
    for n in 1..=KEEP_TRIES {
        if rename(&from, &to).is_ok() {
            return format!("this try kept in {kept}");
        }
        if n < KEEP_TRIES {
            pause();
        }
    }
    match copy_dir(&from, &to) {
        Ok(()) => {
            // The next try removes what is left of the original, if anything.
            let _ = std::fs::remove_dir_all(&from);
            format!("this try kept in {kept} (copied)")
        }
        Err(e) => format!("this try could not be kept whole in {kept}: {e}"),
    }
}

/// Copies the folder `from` to `to`: folders and plain files only, never following a link (a
/// recording holds none; the scrub refuses them).
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Removes the kept tries of `name` (`<name>.try<N>`) an earlier run into the same `--out` left,
/// so that a kept try is always one of this run's.
fn forget_old_tries(out: &Path, name: &str) {
    let prefix = format!("{name}.try");
    for entry in std::fs::read_dir(out).into_iter().flatten().filter_map(Result::ok) {
        let file = entry.file_name().to_string_lossy().into_owned();
        let number = file.strip_prefix(&prefix).unwrap_or_default();
        if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn record_and_check(setup: &Setup, run: &Run, i: usize) {
    let (script, out, n, total, attempt) = {
        let mut shared = lock(&run.shared);
        shared.phase = "Recording".to_owned();
        let row = &mut shared.rows[i];
        row.status = Status::Recording;
        row.attempt += 1;
        row.started = Some(Instant::now());
        row.took = None;
        row.states.clear();
        row.note.clear();
        let script = row.script.clone();
        // Its place among the scripts this run records.
        let wanted = |r: &Row| !matches!(&r.status, Status::Skipped(why) if why == "not selected");
        let n = shared.rows[..=i].iter().filter(|r| wanted(r)).count();
        let attempt = shared.rows[i].attempt;
        (script, shared.out.clone(), n, shared.rows.iter().filter(|r| wanted(r)).count(), attempt)
    };
    let name = script.name.clone();
    say(run, format!("[{n}/{total}] {name}: recording"));
    lock(&run.live).clear();
    let finish = |status: Status, states: Vec<StateResult>, note: String| {
        let mut shared = lock(&run.shared);
        let row = &mut shared.rows[i];
        row.took = row.started.map(|s| s.elapsed());
        (row.status, row.states, row.note) = (status, states, note);
    };
    // An empty work folder and an empty folder for the recordings, each time.
    let _ = std::fs::remove_dir_all(&setup.work);
    let dir = out.join(&name);
    let _ = std::fs::remove_dir_all(&dir);
    if attempt == 1 {
        forget_old_tries(&out, &name);
    }
    if let Err(e) = std::fs::create_dir_all(&setup.work).and_then(|()| std::fs::create_dir_all(&dir)) {
        return finish(Status::Error(format!("scratch folders: {e}")), Vec::new(), String::new());
    }
    if script.write_junction
        && let Err(why) = write_junction(&setup.work)
    {
        let why = format!("could not make the scratch junction: {why}");
        say(run, format!("[{n}/{total}] {name}: skipped: {why}"));
        return finish(Status::Skipped(why), Vec::new(), String::new());
    }
    let mut args = vec!["--model".to_owned(), setup.options.model.clone()];
    args.extend(script.args.iter().cloned());
    let mut env: Vec<(String, String)> = setup.env.iter().chain(&script.env).cloned().collect();
    // The app's own code for a branch: its test program, which never sees the key.
    let remove = secret_vars(&setup.options);
    let helper = lock(&run.shared).check.clone().map(|program| Helper { program, remove });
    let memory = if script.memory_root {
        match memory_root(setup, helper.as_ref(), &dir, &run.stop) {
            Ok((root, how)) => {
                say(run, format!("          {name}: memory under {} ({how})", root.display()));
                let project = project_name(&setup.work);
                let memory = root.join("projects").join(&project).join("memory");
                // What an earlier script or attempt of this run left: only ever the scratch work
                // folder's memory, since the folder named may be a real account's.
                if project.ends_with("-cs-compat-work") {
                    let _ = std::fs::remove_dir_all(&memory);
                }
                env.push((MEMORY_VAR.to_owned(), root.to_string_lossy().into_owned()));
                Some(memory)
            }
            Err(why) => return finish(Status::Error(why), Vec::new(), String::new()),
        }
    } else {
        None
    };
    let launch = Launch {
        program: "claude",
        cwd: &setup.work,
        cols: script.cols,
        rows: script.rows,
        args: &args,
        env: &env,
        plain: false,
    };
    let mut recorder = match Recorder::spawn(&launch, dir) {
        Ok(recorder) => recorder,
        Err(e) => return finish(Status::Error(format!("could not start claude: {e}")), Vec::new(), String::new()),
    };
    recorder.strict = true;
    recorder.stop = Some(run.stop.clone());
    recorder.live = Some(run.live.clone());
    recorder.project = Some(setup.project.clone());
    recorder.memory = memory;
    recorder.helper = helper;
    let note = match recorder.run(&script.body) {
        Ok(()) => String::new(),
        Err(Abort::Stopped) => return finish(Status::Skipped("stopped".to_owned()), Vec::new(), String::new()),
        Err(why @ (Abort::Start(_) | Abort::Script(_) | Abort::Io(_) | Abort::Refused(_))) => {
            return finish(Status::Error(why.to_string()), Vec::new(), String::new());
        }
        Err(why @ Abort::Timeout(_)) => why.to_string(),
    };
    {
        let mut shared = lock(&run.shared);
        shared.rows[i].status = Status::Checking;
        shared.phase = "Checking".to_owned();
        shared.cost = cost(&setup.project);
    }
    match check(setup, run, &out, &name) {
        Ok(states) => {
            let bad = states.iter().filter(|s| !s.diffs.is_empty()).count();
            for state in &states {
                if state.diffs.is_empty() {
                    say(run, format!("ok        {name}/{}", state.name));
                }
                for d in &state.diffs {
                    say(
                        run,
                        format!(
                            "MISMATCH  {name}/{}  {}: expected {:?}, got {:?}",
                            state.name, d.key, d.expected, d.got
                        ),
                    );
                }
            }
            if !note.is_empty() {
                say(run, format!("          {name}: {note}"));
            }
            say(run, format!("[{n}/{total}] {name}: {} of {} states as expected", states.len() - bad, states.len()));
            finish(if bad == 0 { Status::Pass } else { Status::Fail }, states, note);
        }
        Err(why) if why == "stopped" => finish(Status::Skipped(why), Vec::new(), note),
        Err(why) => {
            say(run, format!("[{n}/{total}] {name}: {why}"));
            finish(Status::Error(why), Vec::new(), note);
        }
    }
}

/// The report goes into an issue and the run's summary on GitHub, and what it quotes comes from
/// outside (the screens read, error text, log tails): none of it may end a code span or block,
/// start Markdown of its own or mention anyone.
mod markdown {
    /// The longest run of backticks in `text`.
    fn ticks(text: &str) -> usize {
        text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
    }

    /// `text` as inline code that nothing in it can end: a fence longer than any backtick run in
    /// it, and its line breaks shown as ⏎. GitHub mentions no one inside code.
    pub fn code(text: &str) -> String {
        if text.is_empty() {
            return "(nothing)".to_owned();
        }
        let text = text.replace("\r\n", "⏎").replace(['\n', '\r'], "⏎");
        let fence = "`".repeat(ticks(&text) + 1);
        // Padded on both sides: CommonMark takes one space off each, so text that starts or
        // ends with a backtick or a space stays as it is.
        format!("{fence} {text} {fence}")
    }

    /// `text` as a fenced block, each line indented by `indent` (to sit under a list item).
    pub fn block(text: &str, indent: &str) -> String {
        let fence = "`".repeat(ticks(text).max(2) + 1);
        let mut s = format!("{indent}{fence}text\n");
        for line in text.lines() {
            s.push_str(indent);
            s.push_str(line);
            s.push('\n');
        }
        s.push_str(indent);
        s.push_str(&fence);
        s.push('\n');
        s
    }

    /// `text` as plain words on one line: Markdown's marks escaped and every `@` kept from
    /// mentioning anyone.
    pub fn plain(text: &str) -> String {
        let mut s = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '\n' | '\r' => s.push(' '),
                '@' => s.push_str("@\u{200b}"),
                '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' | '#' | '!' | '~' | '&' => {
                    s.push('\\');
                    s.push(c);
                }
                c => s.push(c),
            }
        }
        s
    }
}

/// The run's outcome in one line, as plain text.
fn verdict(shared: &Shared) -> String {
    let mut s = screens_verdict(shared);
    if !shared.records.is_empty() {
        let _ = write!(s, " Switch does not know {} record type(s) in the transcripts.", shared.records.len());
    }
    s
}

fn screens_verdict(shared: &Shared) -> String {
    let (_, fail, skipped) = shared.counts();
    let states: usize = shared.rows.iter().map(|r| r.states.len()).sum();
    let bad: usize = shared.rows.iter().map(|r| r.failed().len()).sum();
    match (&shared.fatal, fail) {
        (Some(why), _) => format!("The check could not run: {}", why.lines().next().unwrap_or_default()),
        (None, 0) if skipped == 0 => format!("All {states} states read as expected."),
        (None, 0) => format!("{states} states read as expected; {skipped} scripts were skipped."),
        (None, _) => {
            format!("{bad} of {states} states do not read as expected ({fail} of {} scripts).", shared.rows.len())
        }
    }
}

fn report(shared: &Shared) -> String {
    use markdown::{block, code, plain};
    let (pass, fail, skipped) = shared.counts();
    let bad: usize = shared.rows.iter().map(|r| r.failed().len()).sum();
    let mut s = format!("# Chat and Claude Code {}\n\n", plain(&shared.version));
    let _ = writeln!(s, "**{}**\n", plain(&verdict(shared)));
    if let Some(why) = shared.fatal.as_ref().filter(|why| why.lines().count() > 1) {
        let _ = writeln!(s, "{}", block(why, ""));
    }
    let _ = writeln!(
        s,
        "- Claude Code: {} (last checked: {})",
        plain(&shared.version),
        plain(shared.last_tested.as_deref().unwrap_or("never"))
    );
    let _ = writeln!(s, "- Account: {} · model: {}", plain(&shared.account), plain(&shared.model));
    let took = shared.took.unwrap_or_else(|| shared.started.elapsed());
    let _ = writeln!(
        s,
        "- Time: {} · model requests in the transcripts: {} · estimated cost: ${:.3}",
        mmss(took),
        shared.cost.requests,
        shared.cost.dollars
    );
    let _ = writeln!(s, "- Scripts: {pass} passed, {fail} failed, {skipped} skipped");
    let _ = writeln!(s, "- Recordings: {}", code(&shared.out.display().to_string()));
    if bad > 0 || shared.rows.iter().any(|r| matches!(r.status, Status::Error(_))) {
        s.push_str("\n## What no longer matches\n\n");
        for row in &shared.rows {
            let name = &row.script.name;
            if let Status::Error(why) = &row.status {
                let _ = write!(s, "- {}: could not record or check it\n\n{}", code(name), block(why, "  "));
            }
            for state in row.failed() {
                let (at, screen) = (format!("{name}/{}", state.name), format!("{name}/{}.txt", state.name));
                let _ = writeln!(s, "- {} (screen: {})", code(&at), code(&screen));
                for d in &state.diffs {
                    let _ = writeln!(s, "  - {}: expected {}, read {}", code(&d.key), code(&d.expected), code(&d.got));
                }
            }
            if !row.note.is_empty() {
                let screen = format!("{name}/aborted.txt");
                let _ = write!(
                    s,
                    "- {}: ended early (screen: {})\n\n{}",
                    code(name),
                    code(&screen),
                    block(&row.note, "  ")
                );
            }
        }
    }
    if !shared.records.is_empty() {
        s.push_str("\n## Transcript record types Switch does not know\n\n");
        s.push_str(
            "Until they are classified, a session holding one after its last turn counts as changed: its handover ",
        );
        s.push_str("summary is judged stale, and it is not cleaned up.\n\n");
        for (name, count) in &shared.records {
            let _ = writeln!(s, "- {} ({count})", code(name));
        }
        let _ = writeln!(s, "\n{}", crate::records::WHAT_TO_DO);
    }
    s.push_str("\n## Scripts\n\n| Script | Result | States | Tries | Time |\n| --- | --- | --- | --- | --- |\n");
    for row in &shared.rows {
        let result = match &row.status {
            Status::Pass => "pass".to_owned(),
            Status::Fail => "FAIL".to_owned(),
            Status::Skipped(why) => format!("skipped ({})", plain(why)),
            Status::Error(_) => "ERROR".to_owned(),
            _ => "not run".to_owned(),
        };
        let ok = row.states.len() - row.failed().len();
        let time = row.took.map(mmss).unwrap_or_default();
        let name = plain(&row.script.name);
        let _ = writeln!(s, "| {name} | {result} | {ok}/{} | {} | {time} |", row.states.len(), row.attempt);
    }
    s.push_str(
        "\nHow to read this and what to do next: `tools/screen-recorder/README.md`, \"After a Claude Code update\".\n",
    );
    s
}

fn summary(shared: &Shared) -> serde_json::Value {
    let (pass, fail, skipped) = shared.counts();
    let states: Vec<_> = shared
        .rows
        .iter()
        .flat_map(|row| {
            row.states.iter().map(|state| {
                let diffs: Vec<_> = state
                    .diffs
                    .iter()
                    .map(|d| serde_json::json!({ "key": d.key, "expected": d.expected, "got": d.got }))
                    .collect();
                serde_json::json!({ "script": row.script.name, "state": state.name, "ok": diffs.is_empty(), "diffs": diffs })
            })
        })
        .collect();
    serde_json::json!({
        "claude_code": shared.version,
        "last_checked": shared.last_tested,
        "scripts": { "passed": pass, "failed": fail, "skipped": skipped },
        "fatal": shared.fatal,
        "unclassified_records": shared.records,
        "requests": shared.cost.requests,
        "estimated_cost_usd": shared.cost.dollars,
        "states": states,
    })
}

/// Everything queued is done: the report, the summary, and the version as checked when the whole
/// set ran.
fn wrap_up(setup: &Setup, run: &Run) {
    let mut shared = lock(&run.shared);
    shared.cost = cost(&setup.project);
    match crate::records::transcripts(&setup.project).and_then(|files| crate::records::unclassified(&files)) {
        Ok(records) => shared.records = records,
        Err(why) => {
            shared.lines.push(format!("ERROR     {why}"));
            if let Some(fatal) = &mut shared.fatal {
                let _ = write!(fatal, "\n{why}");
            } else {
                shared.fatal = Some(why);
            }
        }
    }
    let unknown: Vec<String> =
        shared.records.iter().map(|(name, n)| format!("UNKNOWN   transcript record type {name:?} ({n})")).collect();
    shared.lines.extend(unknown);
    shared.took = Some(shared.started.elapsed());
    shared.phase = "Done".to_owned();
    let path = shared.out.join("report.md");
    let _ = std::fs::write(&path, report(&shared));
    let _ = std::fs::write(shared.out.join("summary.json"), serde_json::to_string_pretty(&summary(&shared)).unwrap());
    shared.report = Some(path);
    let out = shared.out.clone();
    let done = crate::record::scrub(&out, &secrets(setup));
    if done.changed > 0 {
        let changed = done.changed;
        shared.lines.push(format!("the sign-in secret was found in {changed} file(s) and replaced with [secret]"));
    }
    for why in done.failed {
        shared.lines.push(format!("not scrubbed: {why}"));
    }
    let (_, fail, skipped) = shared.counts();
    if shared.fatal.is_none() && skipped == 0 && !run.stop.load(Ordering::Relaxed) {
        let _ = std::fs::create_dir_all(&setup.base);
        let line = format!("{}\n{} failed, checked {} UTC\n", shared.version, fail, stamp());
        let _ = std::fs::write(setup.base.join("last-checked.txt"), line);
    }
    shared.done = true;
}

fn worker(setup: &Setup, run: &Run) {
    // The check's test program first: a build error is found before any model request is made.
    {
        lock(&run.shared).phase = "Building the check (cargo test --no-run)".to_owned();
        say(run, "building the check".to_owned());
        let out = lock(&run.shared).out.clone();
        let built = build_check(setup, &out, &run.stop);
        let mut shared = lock(&run.shared);
        match built {
            Ok(program) => shared.check = Some(program),
            Err(why) => {
                shared.queue.clear();
                for row in shared.rows.iter_mut().filter(|r| r.status == Status::Queued) {
                    row.status = Status::Skipped("the check did not build".to_owned());
                }
                shared.fatal = Some(why);
            }
        }
    }
    let mut started = false;
    loop {
        let next = lock(&run.shared).queue.pop_front();
        let Some(i) = next else {
            if !lock(&run.shared).done {
                wrap_up(setup, run);
            }
            if run.quit.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        if run.stop.load(Ordering::Relaxed) {
            lock(&run.shared).rows[i].status = Status::Skipped("stopped".to_owned());
            continue;
        }
        run_script(setup, run, i);
        let mut shared = lock(&run.shared);
        match shared.rows[i].status.clone() {
            // Claude Code that does not start for the first script will not start for the rest.
            Status::Error(why) if !started => {
                for row in shared.rows.iter_mut().filter(|r| r.status == Status::Queued) {
                    row.status = Status::Skipped("Claude Code did not start".to_owned());
                }
                shared.queue.clear();
                shared.fatal = Some(why);
            }
            Status::Fail if shared.rows[i].attempt <= setup.options.retries => {
                // The model does not always do what a prompt asks: once more before it counts.
                shared.rows[i].status = Status::Queued;
                shared.queue.push_front(i);
                let name = shared.rows[i].script.name.clone();
                let kept = keep_failed_try(&shared.out, &name, shared.rows[i].attempt);
                shared.lines.push(format!("          {name}: recording it once more ({kept})"));
                started = true;
            }
            _ => started = true,
        }
    }
    clean(setup);
}

/// 0: every state as expected (or nothing to do); 1: something does not match, or a transcript
/// holds a record type Switch does not know; 2: could not run.
pub fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return 0;
    }
    let options = match options(args) {
        Ok(options) => options,
        Err(why) => {
            eprintln!("{why}\n{USAGE}");
            return 2;
        }
    };
    let fail = |why: String| {
        eprintln!("{why}");
        2
    };
    // No helper it starts (a shell, PowerShell, `claude --version`) gets the variables named.
    crate::record::forbid_vars(options.api_key_env.iter().chain(&options.oauth_token_env).cloned().collect());
    let version = match claude_version() {
        Ok(version) => version,
        Err(why) => return fail(why),
    };
    let last_tested = std::fs::read_to_string(local_data().join("last-checked.txt"))
        .ok()
        .and_then(|text| text.lines().next().map(str::to_owned));
    if options.only_if_new && last_tested.as_deref() == Some(version.as_str()) {
        println!("Claude Code {version} was already checked: nothing to do.");
        return 0;
    }
    let dir = options.repo.join("tools/screen-recorder/scripts");
    let all = match scripts(&dir) {
        Ok(all) => all,
        Err(why) => return fail(why),
    };
    if let Some(unknown) = options.only.iter().find(|name| all.iter().all(|s| &s.name != *name)) {
        return fail(format!("no script named {unknown} in {}", dir.display()));
    }
    // A script that does not read ends the run before any model request.
    for script in &all {
        if let Err(why) = crate::record::script_reads(&script.body) {
            return fail(format!("{}: {why}", script.name));
        }
    }
    let (plain, model, only) = (options.plain, options.model.clone(), options.only.clone());
    let out = options.out.clone();
    let (setup, account) = match setup(options) {
        Ok(found) => found,
        Err(why) => return fail(why),
    };
    let out = out.unwrap_or_else(|| {
        // Under the default place only the newest runs are kept.
        let runs = setup.base.join("runs");
        let mut old: Vec<PathBuf> =
            std::fs::read_dir(&runs).into_iter().flatten().filter_map(Result::ok).map(|e| e.path()).collect();
        old.sort();
        for dir in old.iter().rev().skip(KEPT_RUNS - 1) {
            let _ = std::fs::remove_dir_all(dir);
        }
        runs.join(stamp())
    });
    if let Err(e) = std::fs::create_dir_all(&out) {
        return fail(format!("{}: {e}", out.display()));
    }
    let rows: Vec<Row> = all
        .into_iter()
        .map(|script| {
            let wanted = only.is_empty() || only.contains(&script.name);
            let status = if wanted { Status::Queued } else { Status::Skipped("not selected".to_owned()) };
            Row { script, status, attempt: 0, started: None, took: None, states: Vec::new(), note: String::new() }
        })
        .collect();
    let queue = (0..rows.len()).filter(|&i| rows[i].status == Status::Queued).collect();
    let header = format!(
        "Claude Code {version} (last checked: {}) · account {account} · model {model}",
        last_tested.as_deref().unwrap_or("never")
    );
    let run = Run {
        shared: Arc::new(Mutex::new(Shared {
            rows,
            queue,
            phase: "Starting".to_owned(),
            version,
            last_tested,
            account,
            model,
            started: Instant::now(),
            took: None,
            cost: Cost::default(),
            records: Default::default(),
            out,
            report: None,
            fatal: None,
            done: false,
            lines: vec![header],
            check: None,
        })),
        live: Arc::new(Mutex::new(Vec::new())),
        stop: Arc::new(AtomicBool::new(false)),
        quit: Arc::new(AtomicBool::new(plain)),
    };
    let worked = std::thread::scope(|scope| {
        let work = scope.spawn(|| worker(&setup, &run));
        if plain {
            let mut printed = 0;
            while !work.is_finished() {
                let lines: Vec<String> = lock(&run.shared).lines[printed..].to_vec();
                printed += lines.len();
                lines.iter().for_each(|line| println!("{line}"));
                std::thread::sleep(Duration::from_millis(100));
            }
            lock(&run.shared).lines[printed..].iter().for_each(|line| println!("{line}"));
        } else if let Err(e) = crate::tui::run(&run, || work.is_finished()) {
            eprintln!("the screen failed: {e}");
            run.stop.store(true, Ordering::Relaxed);
            run.quit.store(true, Ordering::Relaxed);
        }
        work.join()
    });
    if let Err(panic) = worked {
        // The worker stopped half way (its panic is printed above): the scratch folder and the
        // account's transcripts of the run still go, and nothing counts as checked.
        clean(&setup);
        let why =
            panic.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| panic.downcast_ref::<String>().cloned());
        eprintln!("The recorder stopped unexpectedly: {}", why.unwrap_or_default());
        return 2;
    }
    let shared = lock(&run.shared);
    let (pass, fail, skipped) = shared.counts();
    if plain {
        println!();
    }
    println!("{}", verdict(&shared));
    println!(
        "{pass} passed, {fail} failed, {skipped} skipped · {} · about ${:.3}",
        mmss(shared.took.unwrap_or_default()),
        shared.cost.dollars
    );
    if let Some(path) = &shared.report {
        println!("Report: {}", path.display());
    }
    match (&shared.fatal, fail) {
        (Some(_), _) => 2,
        (None, 0) if shared.records.is_empty() => 0,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_work_folder_names_its_transcript_folder_as_claude_code_does() {
        let work = Path::new(r"C:\Users\some.one\AppData\Local\Temp\cs-compat\work");
        assert_eq!(project_name(work), "C--Users-some-one-AppData-Local-Temp-cs-compat-work");
    }

    /// `%TEMP%` given in its 8.3 form names the same project folder as its long form.
    #[cfg(windows)]
    #[test]
    fn an_8_3_temp_path_names_the_same_transcript_folder_as_its_long_form() {
        let long = std::env::temp_dir().join("cs-compat-test long folder name").join("work");
        std::fs::create_dir_all(&long).unwrap();
        let long = long_path(&long);
        assert!(long.is_absolute() && !long.to_string_lossy().starts_with(r"\?\"), "{}", long.display());
        // The short form as Windows gives it (`%~sI`), when the volume makes 8.3 names.
        // Passed as written: cmd does not read the `\"` that quoting an argument would give.
        use std::os::windows::process::CommandExt as _;
        let out = std::process::Command::new("cmd")
            .raw_arg(format!("/d /c for %I in (\"{}\") do @echo %~sI", long.display()))
            .output()
            .unwrap();
        let short = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        if short.is_dir() && short != long {
            assert!(short.to_string_lossy().contains('~'), "{}", short.display());
            assert_ne!(project_name(&short), project_name(&long), "the short form alone would miss it");
            assert_eq!(project_name(&long_path(&short)), project_name(&long));
        } else {
            eprintln!("8.3 names are not made on this volume; only the long form was checked");
        }
        assert_eq!(project_name(&long_path(&long)), project_name(&long));
        let _ = std::fs::remove_dir_all(long.parent().unwrap());
    }

    #[test]
    fn an_account_is_named_by_its_folder() {
        assert_eq!(account_name(Path::new("C:/Users/u/.claude-accounts/work/cli")), "work");
        assert_eq!(account_name(Path::new("C:/Users/u/.claude")), ".claude");
    }

    #[test]
    fn every_script_has_its_expectations_and_a_header_that_reads() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let all = scripts(&here.join("scripts")).expect("the scripts");
        assert!(all.len() >= 11);
        for script in &all {
            assert!(here.join("expect").join(format!("{}.expect", script.name)).is_file(), "{}", script.name);
            assert!(script.body.lines().any(|l| l == "start"), "{}", script.name);
            crate::record::script_reads(&script.body).unwrap_or_else(|why| panic!("{}: {why}", script.name));
            assert!(script.args.iter().all(|a| !a.contains("{scripts}")), "{}", script.name);
        }
        let task = all.iter().find(|s| s.name == "rewind-task").expect("rewind-task");
        assert_eq!(task.env, [("CLAUDE_CODE_ENABLE_TODO_TOOLS".to_owned(), "1".to_owned())]);
        let deny = all.iter().find(|s| s.name == "deny").expect("deny");
        let settings = deny.args.last().expect("its settings file");
        assert!(Path::new(settings).is_file(), "{settings}");
        let junctions: Vec<_> = all.iter().filter(|s| s.write_junction).collect();
        assert_eq!(junctions.len(), 1);
        assert_eq!(junctions[0].name, "symlink-write");
        assert_eq!(junctions[0].args, ["--permission-mode", "default"]);
        // Only the script about memory is told where memory is, and it looks at what was written.
        let told: Vec<&str> = all.iter().filter(|s| s.memory_root).map(|s| s.name.as_str()).collect();
        assert_eq!(told, ["memory-write"]);
        for script in &all {
            let looks = script.body.lines().any(|l| l.starts_with("memfiles "));
            assert_eq!(looks, script.memory_root, "{}: memfiles needs `#: memory-root`", script.name);
        }
    }

    /// A failed try's recordings stay beside the script's folder, named per try, and the next try
    /// starts from an empty folder; a stale kept try of an earlier run into the same folder goes.
    #[test]
    fn a_failed_try_is_kept_beside_the_next_one() {
        let out = std::env::temp_dir().join(format!("cs-recorder-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(out.join("blocked")).unwrap();
        std::fs::create_dir_all(out.join("blocked.try2")).unwrap();
        std::fs::write(out.join("blocked.try2/stale.ansi"), "earlier run").unwrap();
        std::fs::write(out.join("blocked/refused.ansi"), "first try").unwrap();
        assert_eq!(keep_failed_try(&out, "blocked", 1), "this try kept in blocked.try1");
        assert_eq!(std::fs::read_to_string(out.join("blocked.try1/refused.ansi")).unwrap(), "first try");
        assert!(!out.join("blocked").exists());
        // The second try failed too.
        std::fs::create_dir_all(out.join("blocked")).unwrap();
        std::fs::write(out.join("blocked/refused.ansi"), "second try").unwrap();
        assert_eq!(keep_failed_try(&out, "blocked", 2), "this try kept in blocked.try2");
        assert_eq!(std::fs::read_to_string(out.join("blocked.try2/refused.ansi")).unwrap(), "second try");
        assert!(!out.join("blocked.try2/stale.ansi").exists());
        assert!(out.join("blocked.try1/refused.ansi").is_file());
        // A try that recorded nothing leaves nothing to keep.
        assert_eq!(keep_failed_try(&out, "blocked", 3), "nothing recorded to keep");
        let _ = std::fs::remove_dir_all(&out);
    }

    /// A rename that keeps failing (a file inside held open) is tried a few times with a pause
    /// between, then the folder is copied whole and the original removed; one that works on a
    /// later try needs no copy.
    #[test]
    fn a_failed_try_that_cannot_be_renamed_is_copied() {
        let out = std::env::temp_dir().join(format!("cs-recorder-copied-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        std::fs::create_dir_all(out.join("blocked/refused.tasks")).unwrap();
        std::fs::write(out.join("blocked/refused.ansi"), "first try").unwrap();
        std::fs::write(out.join("blocked/refused.tasks/1.json"), "{}").unwrap();
        let (mut renames, mut pauses) = (0, 0);
        let mut held = |_: &Path, _: &Path| {
            renames += 1;
            Err(std::io::Error::other("held open"))
        };
        let said = keep_failed_try_by(&out, "blocked", 1, &mut held, &mut || pauses += 1);
        assert_eq!(said, "this try kept in blocked.try1 (copied)");
        assert_eq!((renames, pauses), (KEEP_TRIES, KEEP_TRIES - 1));
        assert_eq!(std::fs::read_to_string(out.join("blocked.try1/refused.ansi")).unwrap(), "first try");
        assert!(out.join("blocked.try1/refused.tasks/1.json").is_file());
        assert!(!out.join("blocked").exists());
        // Free on the third try: renamed, not copied.
        std::fs::create_dir_all(out.join("blocked")).unwrap();
        std::fs::write(out.join("blocked/refused.ansi"), "second try").unwrap();
        let mut calls = 0;
        let mut freed = |from: &Path, to: &Path| {
            calls += 1;
            if calls < 3 { Err(std::io::Error::other("held open")) } else { std::fs::rename(from, to) }
        };
        assert_eq!(keep_failed_try_by(&out, "blocked", 2, &mut freed, &mut || {}), "this try kept in blocked.try2");
        assert_eq!(std::fs::read_to_string(out.join("blocked.try2/refused.ansi")).unwrap(), "second try");
        let _ = std::fs::remove_dir_all(&out);
    }

    /// A script's first try in a run removes the tries an earlier run into the same folder kept,
    /// and only its own (`agent.try1`, not `agent-message.try1` or `agent.tryout`).
    #[test]
    fn old_kept_tries_go_on_a_scripts_first_try() {
        let out = std::env::temp_dir().join(format!("cs-recorder-old-tries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        for folder in ["agent.try1", "agent.try12", "agent-message.try1", "agent.tryout", "agent"] {
            std::fs::create_dir_all(out.join(folder)).unwrap();
        }
        forget_old_tries(&out, "agent");
        for (folder, stays) in [
            ("agent.try1", false),
            ("agent.try12", false),
            ("agent-message.try1", true),
            ("agent.tryout", true),
            ("agent", true),
        ] {
            assert_eq!(out.join(folder).exists(), stays, "{folder}");
        }
        let _ = std::fs::remove_dir_all(&out);
    }

    #[cfg(windows)]
    #[test]
    fn the_write_junction_resolves_outside_the_work_folder() {
        let scratch = std::env::temp_dir().join(format!("cs-recorder-junction-{}", std::process::id()));
        let work = scratch.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let result = write_junction(&work).and_then(|()| {
            std::fs::write(work.join("linked/note.md"), "left from an attempt").unwrap();
            assert!(scratch.join("linked-target/note.md").is_file());
            std::fs::remove_dir_all(&work).unwrap();
            std::fs::create_dir_all(&work).unwrap();
            write_junction(&work)?;
            assert!(!work.join("linked/note.md").exists());
            Ok(())
        });
        std::fs::remove_dir_all(&scratch).unwrap();
        result.unwrap();
    }

    #[test]
    fn without_a_linked_account_memory_goes_to_a_claude_folder_in_the_scratch_folder() {
        let scratch = std::env::temp_dir().join(format!("cs-recorder-memory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let mut setup = api_setup("CS_RECORDER_TEST_KEY");
        setup.scratch = scratch.clone();
        let stop = Arc::new(AtomicBool::new(false));
        // No test program (and so no account to ask about): the scratch folder.
        let (root, how) = memory_root(&setup, None, &scratch, &stop).unwrap();
        assert!(how.starts_with("a scratch folder"));
        assert!(root.join("projects").is_dir());
        assert!(root.ends_with(Path::new("memory-root").join(".claude")), "{}", root.display());
        let text = root.to_string_lossy();
        assert!(!text.starts_with(LONG_PATH), "plainly spelled: {text}");
        assert_eq!(plain_path(Path::new(r"\\?\C:\x\.claude")), Path::new(r"C:\x\.claude"));
        assert_eq!(plain_path(Path::new(r"C:\x\.claude")), Path::new(r"C:\x\.claude"));
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_scripts_variable_is_a_plain_name_and_never_the_account_folder_or_a_key() {
        let pair = |name: &str, value: &str| Some((name.to_owned(), value.to_owned()));
        assert_eq!(script_variable("CLAUDE_CODE_ENABLE_TODO_TOOLS=1"), pair("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1"));
        assert_eq!(script_variable("EMPTY="), pair("EMPTY", ""));
        for bad in ["CLAUDE_CONFIG_DIR=x", "ANTHROPIC_API_KEY=x", "lower=x", "=x", "NO_EQUALS", "A B=x"] {
            assert_eq!(script_variable(bad), None, "{bad}");
        }
    }

    fn api_setup(name: &str) -> Setup {
        let mut options = options(&["--api-key-env".to_owned(), name.to_owned()]).unwrap();
        options.repo = PathBuf::from("repo");
        let none = PathBuf::new();
        Setup { options, scratch: none.clone(), work: none.clone(), project: none.clone(), env: Vec::new(), base: none }
    }

    fn parsed(args: &[&str]) -> Options {
        options(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn a_subscription_token_is_used_when_set_and_the_api_key_otherwise() {
        let both = parsed(&["--oauth-token-env", "TOKEN", "--api-key-env", "KEY"]);
        let vars = |token: Option<&str>, key: Option<&str>| {
            let (token, key) = (token.map(str::to_owned), key.map(str::to_owned));
            move |name: &str| match name {
                "TOKEN" => token.clone(),
                "KEY" => key.clone(),
                _ => None,
            }
        };
        let got = |options: &Options, token, key| credential_from(options, vars(token, key));
        let token = "sk-ant-oat01-token-value-for-the-test";
        let key = "sk-ant-api03-key-value-for-the-test";
        // The token wins, trimmed, and goes to `claude` as CLAUDE_CODE_OAUTH_TOKEN.
        let padded = format!(" {token}\n");
        assert_eq!(got(&both, Some(&padded), Some(key)), Ok(Some((TOKEN_VAR, token.to_owned(), "subscription token"))));
        // Empty or unset: the API key, as before.
        for empty in [None, Some(""), Some("  ")] {
            assert_eq!(got(&both, empty, Some(key)), Ok(Some((KEY_VAR, key.to_owned(), "API key"))));
        }
        assert_eq!(got(&both, None, None), Err("KEY is not set".to_owned()));
        // The token alone, unset: an error that names the variable, never a value.
        let alone = parsed(&["--oauth-token-env", "TOKEN"]);
        assert_eq!(got(&alone, None, Some(key)), Err("TOKEN is not set".to_owned()));
        assert_eq!(got(&alone, Some(token), None), Ok(Some((TOKEN_VAR, token.to_owned(), "subscription token"))));
        // Neither option: an account's folder.
        assert_eq!(got(&parsed(&[]), Some(token), Some(key)), Ok(None));
    }

    #[test]
    fn the_scratch_config_skips_the_first_run_screens_and_never_holds_the_token() {
        let token = "sk-ant-oat01-token-value-for-the-test";
        let config = scratch_config(TOKEN_VAR, token);
        assert_eq!(config, serde_json::json!({ "hasCompletedOnboarding": true }));
        assert!(!config.to_string().contains("token-value"));
        let key = "sk-ant-api03-0123456789abcdefghijklmnop";
        let config = scratch_config(KEY_VAR, key);
        assert_eq!(config["hasCompletedOnboarding"], true);
        assert_eq!(config["customApiKeyResponses"]["approved"], serde_json::json!([&key[key.len() - 20..]]));
    }

    #[test]
    fn neither_secret_reaches_cargo_or_the_check_and_a_script_cannot_set_one() {
        let mut setup = api_setup("KEY_NAME");
        setup.options.oauth_token_env = Some("TOKEN_NAME".to_owned());
        let removed = |command: &Command| -> Vec<String> {
            let envs = command.get_envs().filter(|(_, value)| value.is_none());
            envs.map(|(key, _)| key.to_string_lossy().to_ascii_uppercase()).collect()
        };
        let wanted = ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "KEY_NAME", "REC_ENV", "TOKEN_NAME"];
        assert_eq!(secret_vars(&setup.options), wanted);
        let build = removed(&build_command(&setup));
        let mut check = Command::new("check");
        without_key(&mut check, &setup);
        for name in wanted {
            assert!(build.contains(&name.to_owned()), "cargo keeps {name}");
            assert!(removed(&check).contains(&name.to_owned()), "the check keeps {name}");
        }
        assert_eq!(script_variable("CLAUDE_CODE_OAUTH_TOKEN=x"), None);
    }

    #[test]
    fn the_api_key_never_reaches_cargo_or_the_check() {
        let setup = api_setup("CS_RECORDER_TEST_KEY");
        let removed = |command: &Command| -> Vec<String> {
            let envs = command.get_envs().filter(|(_, value)| value.is_none());
            envs.map(|(key, _)| key.to_string_lossy().to_ascii_uppercase()).collect()
        };
        let build = build_command(&setup);
        let args: Vec<_> = build.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.contains(&"--locked".to_owned()), "{args:?}");
        for wanted in ["ANTHROPIC_API_KEY", "CS_RECORDER_TEST_KEY"] {
            assert!(removed(&build).contains(&wanted.to_owned()), "cargo keeps {wanted}");
        }
        let mut check = Command::new("check");
        without_key(&mut check, &setup);
        // The given name, Claude Code's two and REC_ENV.
        assert_eq!(removed(&check).len(), 4);
    }

    fn workflow() -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/cli-compat.yml");
        lf(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
    }

    /// With LF line ends: a checkout on Windows (GitHub's runners) may give a workflow CRLF.
    fn lf(text: &str) -> String {
        text.replace("\r\n", "\n")
    }

    #[test]
    fn in_the_workflow_only_the_recording_steps_have_a_secret_and_the_check_is_built_before_them() {
        let text = workflow();
        let token = "CLAUDE_CODE_OAUTH_TOKEN: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN }}";
        // The API key only when there is no token: `claude` never gets both.
        let key = "ANTHROPIC_API_KEY: ${{ secrets.CLAUDE_CODE_OAUTH_TOKEN == '' && secrets.ANTHROPIC_API_KEY || '' }}";
        let with: Vec<&str> =
            steps(&text).into_iter().filter(|s| s.contains("${{ secrets.") && s.contains("run: |")).collect();
        // The screens' recording, and JSON mode's (whose secret goes to `claude` alone, by REC_ENV);
        // the first job only asks whether either secret is set, and the scrub before the upload
        // gets both to take them out of the recordings.
        let scrub = with.iter().find(|s| s.contains("id: scrub")).expect("the scrub step");
        let pr = with.iter().find(|s| s.contains("name: Open a review in Workers")).expect("Workers PR step");
        assert!(pr.contains("GH_TOKEN: ${{ secrets.WORKERS_PR_TOKEN }}"));
        assert_eq!(pr.matches("${{ secrets.").count(), 1);
        assert!(!pr.contains("cargo ") && !pr.contains("claude.exe"));
        let secret_steps: Vec<&&str> =
            with.iter().filter(|s| !s.contains("HAS_KEY") && !s.contains("id: scrub") && *s != pr).collect();
        assert_eq!(secret_steps.len(), 2, "two recording steps have a secret");
        for step in &secret_steps {
            assert!(step.contains(token) && step.contains(key), "{step}");
            assert!(!step.contains("ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}"), "{step}");
        }
        let built = text.find("cargo test --locked -p claude-switch --no-run").expect("a step that builds the check");
        assert!(built < text.find(token).unwrap(), "the check is built before a secret is there");
        assert!(
            secret_steps[0].contains(
                "recorder.exe compat --ci --oauth-token-env CLAUDE_CODE_OAUTH_TOKEN --api-key-env ANTHROPIC_API_KEY"
            ),
            "the screens' recording takes the token, else the key"
        );
        let json = secret_steps[1];
        assert!(json.contains("& $rec stream "));
        assert!(json.contains("Remove-Item Env:CLAUDE_CODE_OAUTH_TOKEN, Env:ANTHROPIC_API_KEY"));
        assert!(json.contains("$env:REC_ENV = \"CLAUDE_CODE_OAUTH_TOKEN=$token\""));
        assert!(json.contains("Remove-Item Env:REC_ENV"));
        // Nothing prints either one: no echo of the variables or of REC_ENV.
        for step in &secret_steps {
            for line in step.lines().map(str::trim) {
                let printed = line.starts_with('"') || line.starts_with("Write-") || line.starts_with("echo");
                assert!(
                    !(printed && (line.contains("$token") || line.contains("$key") || line.contains("REC_ENV"))),
                    "{line}"
                );
            }
        }
        // The scrub runs however the run ended, over everything uploaded, and only a scrub that
        // worked lets the upload go.
        assert!(scrub.contains("if: always() && steps.run.outputs.out != ''"));
        assert!(scrub.contains("recorder.exe scrub $env:OUT") && scrub.contains("throw"));
        let steps = steps(&text);
        let upload = steps.iter().find(|s| s.contains("name: Upload the recordings")).expect("the upload");
        assert!(upload.contains("steps.scrub.outcome == 'success'") && upload.contains("${{ steps.run.outputs.out }}"));
        // The issue's body is the report: it waits for the scrub too.
        let issue = steps.iter().find(|s| s.contains("name: Open or update the issue")).expect("the issue step");
        let condition = issue.lines().find(|l| l.trim_start().starts_with("if:")).expect("a condition");
        assert!(condition.contains("steps.scrub.outcome == 'success'"), "{condition}");
        assert!(text.find("id: scrub").unwrap() < text.find("name: Open or update the issue").unwrap());
        assert!(text.find("id: scrub").unwrap() < text.find("name: Upload the recordings").unwrap());
        assert!(text.find("id: json").unwrap() < text.find("id: scrub").unwrap(), "after the JSON recordings too");
        let decide = with.iter().find(|s| s.contains("HAS_KEY")).expect("the first job's decision");
        assert!(decide.contains("secrets.CLAUDE_CODE_OAUTH_TOKEN != '' || secrets.ANTHROPIC_API_KEY != ''"));
    }

    #[test]
    fn a_json_mode_finding_never_ends_its_step_red_and_every_check_decides_the_marker() {
        let text = workflow();
        let steps = steps(&text);
        // The recorder's exit code would end the step red and skip the steps after it (the issue).
        for step in steps.iter().filter(|s| s.contains("recorder.exe names") || s.contains("& $rec stream-check")) {
            assert!(step.contains("\"result=$result\" >> $env:GITHUB_OUTPUT"), "{step}");
            // Its last line (the comments after it are the next step's).
            let last = step.lines().map(str::trim).rfind(|l| !l.is_empty() && !l.starts_with('#'));
            assert_eq!(last, Some("exit 0"), "the step stays green: {step}");
        }
        // The marker records every check together; a JSON check that could not run blocks it.
        let overall = steps.iter().find(|s| s.contains("id: overall")).expect("an overall result");
        for result in [
            "steps.run.outputs.result",
            "steps.names.outputs.result",
            "steps.json.outputs.result",
            "steps.worker.outputs.result",
        ] {
            assert!(overall.contains(result), "{result}");
        }
        assert!(text.contains("RESULT: ${{ needs.check.outputs.overall }}"), "the marker writes the overall result");
        let fail =
            steps.iter().find(|s| s.contains("Fail when a JSON-mode check could not run")).expect("a failing step");
        assert!(fail.contains("steps.overall.outputs.json-error == 'true'") && fail.contains("exit 1"));
        let issue = steps.iter().find(|s| s.contains("Open or update the issue")).expect("the issue step");
        assert!(issue.contains("steps.overall.outputs.issue == 'true'"), "the overall step decides the issue");
        assert!(overall.contains("-or $json)"), "a JSON error goes into the issue");
    }

    /// The `run: |` script of a workflow step, as the runner gets it.
    fn script(step: &str) -> String {
        let at = step.find("run: |").expect("a script");
        let lines: Vec<&str> = step[at..].lines().skip(1).collect();
        let indent = lines.iter().find(|l| !l.trim().is_empty()).map_or(0, |l| l.len() - l.trim_start().len());
        // As YAML reads a block: it ends at the first line indented less (the next step's comments).
        let end = lines
            .iter()
            .position(|l| !l.trim().is_empty() && l.len() - l.trim_start().len() < indent)
            .unwrap_or(lines.len());
        lines[..end].iter().map(|l| l.get(indent..).unwrap_or("").trim_end()).collect::<Vec<_>>().join("\n")
    }

    /// The outputs the overall step writes for these three results (empty: the step wrote none),
    /// by running its script in PowerShell as the runner does. The JSON step ended as GitHub says
    /// a step that wrote no result did: skipped (the default here) or failed (its time limit).
    fn overall_outputs(screens: &str, names: &str, json: &str) -> std::collections::BTreeMap<String, String> {
        overall_run(screens, names, json, if json.is_empty() { "skipped" } else { "success" }, None).0
    }

    /// As `overall_outputs`, with the JSON step's outcome and the script it was recording when it
    /// was ended (`json-running.txt`); also the report the step leaves.
    fn overall_run(
        screens: &str,
        names: &str,
        json: &str,
        outcome: &str,
        running: Option<&str>,
    ) -> (std::collections::BTreeMap<String, String>, String) {
        overall_with_worker(screens, names, json, outcome, running, "ok")
    }

    #[test]
    fn the_workers_probe_never_changes_switchs_result() {
        // Since 2a8f2022 a Workers mismatch, or a probe that did not finish, withholds only the
        // `workers:` line (job `publish`, its own issue): Switch's pass, issue and marker are the
        // screens', names' and JSON recordings' alone.
        for worker in ["mismatch", "", "legacy", "ok"] {
            let passed = overall_with_worker("ok", "ok", "ok", "success", None, worker).0;
            assert_eq!(passed["result"], "ok", "{worker:?}");
            assert_eq!(passed["issue"], "false", "{worker:?}");
            assert_eq!(passed["unfinished"], "false", "{worker:?}");
            let mismatch = overall_with_worker("mismatch", "ok", "ok", "success", None, worker).0;
            assert_eq!(mismatch["result"], "mismatch", "{worker:?}");
            assert_eq!(mismatch["issue"], "true", "{worker:?}");
        }
    }

    fn overall_with_worker(
        screens: &str,
        names: &str,
        json: &str,
        outcome: &str,
        running: Option<&str>,
        worker: &str,
    ) -> (std::collections::BTreeMap<String, String>, String) {
        let text = workflow();
        let steps = steps(&text);
        let overall = steps.iter().find(|s| s.contains("id: overall")).expect("an overall result");
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rec-overall-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(dir.join("cli-compat")).unwrap();
        std::fs::write(dir.join("cli-compat").join("report.md"), "").unwrap();
        if let Some(script) = running {
            std::fs::write(dir.join("cli-compat").join("json-running.txt"), script).unwrap();
        }
        let file = dir.join("overall.ps1");
        std::fs::write(&file, script(overall)).unwrap();
        let out = dir.join("output.txt");
        let status = Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(&file)
            .env("SCREENS", screens)
            .env("WORKER", worker)
            .env("NAMES", names)
            .env("JSON", json)
            .env("JSON_OUTCOME", outcome)
            .env("GITHUB_OUTPUT", &out)
            .env("RUNNER_TEMP", &dir)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("pwsh, which the workflow's Windows runner has, runs the step's script");
        assert!(status.success(), "the step's script fails for {screens:?} {names:?} {json:?}");
        let text = std::fs::read_to_string(&out).unwrap_or_default();
        let report = std::fs::read_to_string(dir.join("cli-compat").join("report.md")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        let outputs = text
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
            .collect();
        (outputs, report)
    }

    #[test]
    fn a_json_step_that_hung_is_reported_in_the_issue_but_writes_no_marker() {
        // Ended at its limit while recording `rewind`, after the screens and the names finished.
        let (out, report) = overall_run("ok", "ok", "", "failure", Some("rewind\n"));
        assert_eq!(
            (out["issue"].as_str(), out["hang"].as_str(), out["unfinished"].as_str(), out["result"].as_str()),
            ("true", "true", "true", "error"),
            "an issue, and still no marker (the job fails)"
        );
        assert!(report.contains("## JSON mode: did not finish"), "{report}");
        assert!(report.contains("while recording `rewind`"), "{report}");
        // With a finding of the screens beside it, the same.
        assert_eq!(overall_run("mismatch", "ok", "", "failure", None).0["issue"], "true");
        // Skipped or cancelled is no hang; nor is a hang of the screens' step (nothing after it ran).
        for (screens, names, outcome) in [("ok", "ok", "skipped"), ("ok", "ok", "cancelled"), ("", "", "skipped")] {
            let (out, report) = overall_run(screens, names, "", outcome, None);
            assert_eq!((out["issue"].as_str(), out["hang"].as_str()), ("false", "false"), "{screens} {outcome}");
            assert!(!report.contains("did not finish"));
        }
        // A name that is not a script's is not put into the issue.
        let (_, report) = overall_run("ok", "ok", "", "failure", Some("`@someone`"));
        assert!(report.contains("were ended.") && !report.contains("someone"), "{report}");
        // The step records which script runs, and forgets it when the loop is done.
        let text = workflow();
        let json = steps(&text).into_iter().find(|s| s.contains("id: json")).expect("the JSON step");
        assert!(json.contains("Set-Content -LiteralPath $running -Value $script"));
        assert!(json.contains("Remove-Item -LiteralPath $running -ErrorAction Ignore"));
        let overall = steps(&text).into_iter().find(|s| s.contains("id: overall")).unwrap();
        assert!(overall.contains("JSON_OUTCOME: ${{ steps.json.outcome }}"));
    }

    /// The issue step's script run with `gh` stood in for: `issues` is what `gh issue list` gives,
    /// `seen` what `gh issue view` gives. The `gh` calls it made, without their options.
    fn issue_calls(hang: bool, issues: &str, seen: &str) -> Vec<String> {
        let text = workflow();
        let steps = steps(&text);
        let step = steps.iter().find(|s| s.contains("Open or update the issue")).expect("the issue step");
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rec-issue-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("report.md"), "## JSON mode: did not finish\n").unwrap();
        let stub = "function gh { $a = $args -join ' '; Add-Content -LiteralPath $env:GH_LOG -Value $a; \
                    $global:LASTEXITCODE = 0; if ($a -like 'issue list*') { $env:GH_LIST } \
                    elseif ($a -like 'issue view*') { $env:GH_VIEW } }\n";
        let file = dir.join("issue.ps1");
        std::fs::write(&file, format!("{stub}{}", script(step))).unwrap();
        let log = dir.join("gh.log");
        let status = Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(&file)
            .env("GH_LOG", &log)
            .env("GH_LIST", issues)
            .env("GH_VIEW", seen)
            .env("HANG", if hang { "true" } else { "false" })
            .env("VERSION", "9.9.9")
            .env("OUT", &dir)
            .env("RUN_URL", "https://example.invalid/run")
            .env("RUNNER_TEMP", &dir)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("pwsh runs the step's script");
        assert!(status.success(), "the issue step fails");
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        calls.lines().map(|l| l.split(" --").next().unwrap_or(l).trim().to_owned()).collect()
    }

    #[test]
    fn a_hang_is_said_once_per_version_and_other_reports_as_before() {
        let title = "Chat: screens changed in Claude Code 9.9.9";
        let closed = format!(r#"[{{"number":7,"title":"{title}","state":"CLOSED"}}]"#);
        let open = format!(r#"[{{"number":7,"title":"{title}","state":"OPEN"}}]"#);
        let said = r###"{"body":"x","comments":[{"body":"## JSON mode: did not finish, at rewind"}]}"###;
        let unsaid = r#"{"body":"x","comments":[{"body":"looked at it"}]}"#;
        // No issue yet: it is opened.
        assert_eq!(issue_calls(true, "[]", "")[1..], ["issue create"]);
        // Open: its body is rewritten, which notifies nobody.
        assert_eq!(issue_calls(true, &open, "")[1..], ["issue edit 7"]);
        // Closed: the hang is commented once; when it was said already, nothing more.
        assert_eq!(issue_calls(true, &closed, unsaid)[1..], ["issue view 7", "issue comment 7"]);
        assert_eq!(issue_calls(true, &closed, said)[1..], ["issue view 7"]);
        // Another report on a closed issue is commented, as before.
        assert_eq!(issue_calls(false, &closed, said)[1..], ["issue comment 7"]);
    }

    #[test]
    fn a_check_that_did_not_finish_opens_no_issue_and_fails_the_job_so_no_marker_is_written() {
        let issue = |s: &str, n: &str, j: &str| {
            let out = overall_outputs(s, n, j);
            (out["issue"].clone(), out["unfinished"].clone(), out["result"].clone())
        };
        // The screens' recording timed out: the names and the JSON recordings were skipped.
        assert_eq!(issue("", "", ""), ("false".into(), "true".into(), "error".into()));
        // The JSON recordings were skipped after the rest passed, or found a change (a hang of
        // that step, which opens the issue, is `a_json_step_that_hung_...`).
        assert_eq!(issue("ok", "ok", ""), ("false".into(), "true".into(), "error".into()));
        assert_eq!(issue("mismatch", "ok", ""), ("false".into(), "true".into(), "error".into()));
        // Every step finished: a finding, or a JSON check that ran but could not check whole,
        // opens the issue; all passing opens none.
        assert_eq!(issue("mismatch", "ok", "ok"), ("true".into(), "false".into(), "mismatch".into()));
        assert_eq!(issue("ok", "ok", "mismatch").0, "true");
        assert_eq!(issue("ok", "ok", "error"), ("true".into(), "false".into(), "error".into()));
        assert_eq!(issue("ok", "ok", "ok"), ("false".into(), "false".into(), "ok".into()));
        // The issue follows the overall step alone; an unfinished check fails the job.
        let text = workflow();
        let steps = steps(&text);
        let open = steps.iter().find(|s| s.contains("Open or update the issue")).expect("the issue step");
        let condition = open.lines().find(|l| l.trim_start().starts_with("if:")).expect("a condition");
        assert!(condition.contains("steps.overall.outputs.issue == 'true'"), "{condition}");
        assert!(!condition.contains("outputs.result == 'mismatch'"), "no step's own result opens it: {condition}");
        let fail = steps.iter().find(|s| s.contains("Fail when a check did not finish")).expect("a failing step");
        assert!(fail.contains("always() && steps.overall.outputs.unfinished == 'true'") && fail.contains("exit 1"));
    }

    /// What GitHub would read as Markdown outside code: the text left once fenced blocks and
    /// code spans are taken out.
    fn outside_code(markdown: &str) -> String {
        let run = |s: &str| s.chars().take_while(|&c| c == '`').count();
        let mut out = String::new();
        let mut open: Option<usize> = None;
        for line in markdown.lines() {
            let start = line.trim_start();
            match open {
                Some(n) if run(start) >= n && start.trim_matches('`').trim().is_empty() => open = None,
                Some(_) => {}
                None if run(start) >= 3 => open = Some(run(start)),
                None => {
                    let mut rest = line;
                    while let Some(at) = rest.find('`') {
                        out.push_str(&rest[..at]);
                        let n = run(&rest[at..]);
                        let after = &rest[at + n..];
                        // The closing run is exactly as long as the opening one.
                        let close = (0..after.len()).find(|&i| {
                            after.is_char_boundary(i) && run(&after[i..]) == n && (i == 0 || !after[..i].ends_with('`'))
                        });
                        let Some(close) = close else { panic!("an unclosed code span: {line}") };
                        rest = &after[close + n..];
                    }
                    out.push_str(rest);
                    out.push('\n');
                }
            }
        }
        assert!(open.is_none(), "an unclosed fence");
        out
    }

    #[test]
    fn the_report_quotes_what_it_read_so_that_nothing_in_it_is_markdown_or_a_mention() {
        let script = |name: &str| Script {
            name: name.to_owned(),
            body: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            memory_root: false,
            write_junction: false,
            cols: 100,
            rows: 40,
            seconds: 1,
        };
        let row = |name: &str, status: Status| Row {
            script: script(name),
            status,
            attempt: 1,
            started: None,
            took: None,
            states: Vec::new(),
            note: String::new(),
        };
        let mut failed = row("ask", Status::Fail);
        let got = "x\n@octocat ```";
        let diff = Diff { key: "menu".into(), expected: "a`b".into(), got: got.into() };
        failed.states.push(StateResult { name: "open".into(), diffs: vec![diff] });
        failed.note = "ended: ``\n# @someone".into();
        let error = row("deny", Status::Error("the check does not build:\n```\n@octocat look | here".into()));
        let shared = Shared {
            rows: vec![failed, error, row("plain", Status::Skipped("@me *now*".into()))],
            queue: VecDeque::new(),
            phase: String::new(),
            version: "2.1.400".into(),
            last_tested: None,
            account: "@team".into(),
            model: "haiku".into(),
            started: Instant::now(),
            took: Some(Duration::from_secs(61)),
            cost: Cost::default(),
            records: [("new`kind @octocat".to_owned(), 2)].into(),
            out: PathBuf::from("C:/runs/a`b"),
            report: None,
            fatal: None,
            done: true,
            lines: Vec::new(),
            check: None,
        };
        let report = report(&shared);
        assert!(report.contains("  - ` menu `: expected `` a`b ``, read ```` x⏎@octocat ``` ````\n"), "{report}");
        assert!(
            report.contains("  ````text\n  the check does not build:\n  ```\n  @octocat look | here\n  ````\n"),
            "{report}"
        );
        assert!(report.contains("  ```text\n  ended: ``\n  # @someone\n  ```\n"), "{report}");
        assert!(report.contains("- `` new`kind @octocat `` (2)\n"), "{report}");
        assert!(report.contains("Switch does not know 1 record type"), "{report}");
        assert!(report.contains("- Account: @\u{200b}team"), "{report}");
        assert!(report.contains("| plain | skipped (@\u{200b}me \\*now\\*) |"), "{report}");
        let words = outside_code(&report);
        assert!(!words.contains("octocat") && !words.contains("someone"), "{words}");
        let mentions = words.match_indices('@').filter(|(at, _)| !words[at + 1..].starts_with('\u{200b}')).count();
        assert_eq!(mentions, 0, "{words}");
    }

    #[test]
    fn in_the_workflow_the_issue_and_the_marker_name_the_installed_version_and_no_issue_is_made_twice() {
        let text = workflow();
        let check = &text[text.find("\n  check:").expect("the check job")..];
        // Past the first job only the step that compares the installed version reads the one found.
        let newest: Vec<&str> =
            check.lines().filter(|l| l.contains("needs.version.outputs.version")).map(str::trim).collect();
        assert_eq!(newest, ["NEWEST: ${{ needs.version.outputs.version }}"]);
        for named in [
            "name: cli-compat-${{ steps.installed.outputs.version }}",
            "VERSION: ${{ steps.installed.outputs.version }}",
            "VERSION: ${{ needs.check.outputs.installed }}",
            "key: cli-compat-${{ needs.check.outputs.installed }}",
        ] {
            assert!(check.contains(named), "{named}");
        }
        assert!(check.contains("gh issue list --state all"), "closed issues are looked up too");
        assert!(check.contains("gh issue comment"), "a closed one gets the report as a comment");
    }

    /// The steps of a job, each as its own text, from `- name:` / `- uses:` to the next one.
    fn steps(job: &str) -> Vec<&str> {
        let mut starts: Vec<usize> = job.match_indices("\n      - ").map(|(at, _)| at).collect();
        starts.push(job.len());
        starts.windows(2).map(|w| &job[w[0]..w[1]]).collect()
    }

    #[test]
    fn in_the_workflow_a_version_already_checked_is_not_recorded_again_unless_started_by_hand() {
        let text = workflow();
        let at = |what: &str| text.find(what).unwrap_or_else(|| panic!("{what}"));
        let check = &text[at("\n  check:")..at("\n  remember:")];
        let remember = &text[at("\n  remember:")..];
        let steps = steps(check);
        let index = |name: &str| steps.iter().position(|s| s.contains(name)).unwrap_or_else(|| panic!("{name}"));
        // Once installed, the installed version's marker is looked for, as the marker is saved.
        let seen = index("name: Look for the marker of the installed version");
        assert!(index("name: Installed version") < seen && seen < index("name: Decide"));
        assert!(steps[seen].contains("key: cli-compat-${{ steps.installed.outputs.version }}"));
        assert!(steps[seen].contains("lookup-only: true"));
        assert!(remember.contains("key: cli-compat-${{ needs.check.outputs.installed }}"));
        // Saved on Linux, looked for on Windows too: every lookup and the save are cross-OS.
        assert_eq!(text.matches("enableCrossOsArchive: true").count(), 3);
        // Started by hand it records whatever the cache says.
        let decide = steps[index("name: Decide")];
        assert!(decide.contains("$env:GITHUB_EVENT_NAME -ne 'workflow_dispatch' -and $env:SEEN -eq 'true'"));
        // Nothing costly runs, and nothing fails or is remembered, when it does not record.
        for name in ["Set up Rust stable", "Build the recorder", "Build the check", "Record every script"] {
            assert!(steps[index(name)].contains("if: steps.decide.outputs.record == 'true'"), "{name}");
        }
        assert!(steps[index("name: Fail when")].contains("if: steps.decide.outputs.record == 'true' &&"));
        assert!(check.contains("recorded: ${{ steps.decide.outputs.record }}"));
        assert!(remember.contains("needs.check.result == 'success' && needs.check.outputs.recorded == 'true'"));
    }

    /// Only a whole pass publishes. A failure or cancellation leaves no `ok` marker.
    #[test]
    fn only_a_whole_run_that_passed_publishes_the_version_and_it_publishes_the_installed_one() {
        let text = workflow();
        let at = |what: &str| text.find(what).unwrap_or_else(|| panic!("{what}"));
        let publish = &text[at("\n  publish:")..];
        assert!(!text.contains("group: claude-code-ok"));
        let condition = publish.lines().find(|l| l.trim_start().starts_with("if:")).expect("a condition");
        for part in [
            "needs.check.result == 'success'",
            "needs.check.outputs.recorded == 'true'",
            "needs.check.outputs.overall == 'ok'",
            "inputs.only == ''",
            "needs.version.outputs.publish == 'true'",
        ] {
            assert!(condition.contains(part), "{part}: {condition}");
        }
        assert!(publish.lines().any(|line| line.trim() == "needs: [version, check]"));
        assert!(publish.contains("TAG: ${{ needs.version.outputs.tag }}"));
        let remember = &text[at("\n  remember:")..at("\n  publish:")];
        assert!(remember.contains("needs.check.outputs.recorded == 'true' && inputs.only == ''"));
        assert!(remember.contains("needs: [version, check, publish]") && remember.contains("!cancelled()"));
        assert!(remember.contains("needs.version.outputs.publish == 'true'"), "only a run of the newest release marks");
        // The check checks out what the first job chose.
        let check = &text[at("\n  check:")..at("\n  remember:")];
        let checkout = steps(check).into_iter().find(|s| s.contains("actions/checkout@")).expect("a checkout");
        assert!(checkout.contains("ref: ${{ needs.version.outputs.ref }}"), "{checkout}");
        assert!(remember.contains("needs.check.outputs.overall == 'ok' && needs.publish.result == 'success'"));
        assert!(remember.contains("needs.check.outputs.overall == 'mismatch' && needs.publish.result == 'skipped'"));
        assert!(publish.contains("VERSION: ${{ needs.check.outputs.installed }}"));
        assert!(publish.contains("contents: write") && !publish.contains("secrets."), "no secret but its own token");
        // The release workflow carries the list on to each new release, with the same publish.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/release.yml");
        let release = std::fs::read_to_string(&path).unwrap();
        let carry = &release[release.find("Carry on the passed Claude Code versions").expect("a carry step")..];
        assert!(carry.contains("tools/publish-claude-code-ok.ps1 -Tag $env:GITHUB_REF_NAME"));
    }

    /// What the publish step does, run in PowerShell as the runner does (`$ErrorActionPreference`
    /// set first, the last exit code returned), with a stand-in `gh` that serves `published` as
    /// the newest release's file (`None`: it has none) and keeps what is uploaded.
    fn publish(result: &str, version: &str, tag: &str, published: &[(&str, &str)]) -> (bool, Option<String>, String) {
        let text = workflow();
        let job = &text[text.find("\n  publish:").expect("the publish job")..];
        let step = steps(job).into_iter().find(|s| s.contains("claude-code-ok.txt on the newest release")).unwrap();
        on_releases(&script(step), &[("RESULT", result), ("VERSION", version), ("TAG", tag)], tag, published, "")
    }

    /// What the first job's choice of code says for a run (`GITHUB_REF`, the `ref` input), with a
    /// stand-in `gh` that names `latest` as the newest release: its outputs, or None when it failed.
    fn target(github_ref: &str, input: &str, latest: &str) -> Option<std::collections::BTreeMap<String, String>> {
        target_with_tests(github_ref, input, "", latest)
    }

    /// As `target`, with the `tests` input.
    fn target_with_tests(
        github_ref: &str,
        input: &str,
        tests: &str,
        latest: &str,
    ) -> Option<std::collections::BTreeMap<String, String>> {
        let text = workflow();
        let step = steps(&text).into_iter().find(|s| s.contains("name: Which Switch to check")).expect("the step");
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rec-target-{}-{nonce}", std::process::id()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("gh"), "#!/bin/sh\n[ \"$1 $2\" = \"api repos/o/claude-switch/releases/latest\" ] || exit 2\nprintf '%s\\n' \"$FAKE_LATEST\"\n").unwrap();
        let file = dir.join("step.sh");
        // As the runner runs it: bash with -e, here with the stand-in first on the PATH.
        std::fs::write(&file, "set -e\nexport PATH=\"$PWD/bin:$PATH\"\n".to_owned() + &script(step) + "\n").unwrap();
        let output = dir.join("output");
        let out = Command::new(git_bash())
            .arg(&file)
            .current_dir(&dir)
            .env("GITHUB_OUTPUT", output.display().to_string().replace('\\', "/"))
            .env("GITHUB_REPOSITORY", "o/claude-switch")
            .env("GITHUB_REF", github_ref)
            .env("GITHUB_SHA", "0123abc")
            .env("REF", input)
            .env("TESTS", tests)
            .env("FAKE_LATEST", latest)
            .output()
            .expect("bash runs the step");
        let written = std::fs::read_to_string(&output).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        out.status.success().then(|| {
            written.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
        })
    }

    /// Released copies read the list of the newest release, so only a run of that release's own
    /// code publishes: the daily run (and one started by hand) on main checks out its tag; a run
    /// of other code (the `ref` input, another branch) checks that and publishes nothing.
    #[test]
    fn only_the_newest_releases_code_is_checked_for_publishing() {
        let main = target("refs/heads/main", "", "v0.1.14").expect("a run on main");
        assert_eq!(main["ref"], "refs/tags/v0.1.14");
        assert_eq!((main["publish"].as_str(), main["tag"].as_str()), ("true", "v0.1.14"));
        let asked = target("refs/heads/main", "main", "v0.1.14").expect("a run of main asked for");
        assert_eq!((asked["ref"].as_str(), asked["publish"].as_str(), asked["tag"].as_str()), ("main", "false", ""));
        let branch = target("refs/heads/fix", "", "v0.1.14").expect("a run from a branch");
        assert_eq!((branch["ref"].as_str(), branch["publish"].as_str()), ("0123abc", "false"));
        // No newest release, or an input that is no ref: the run stops.
        assert!(target("refs/heads/main", "", "").is_none());
        assert!(target("refs/heads/main", "", "not-a-tag").is_none());
        assert!(target("refs/heads/main", "main\n::warning::x", "v0.1.14").is_none());
        assert!(target("refs/heads/main", "a b", "v0.1.14").is_none());
        // Only when the run would check anything.
        let text = workflow();
        let step = steps(&text).into_iter().find(|s| s.contains("name: Which Switch to check")).unwrap();
        assert!(step.contains("if: steps.decide.outputs.run == 'true'"));
    }

    /// A release made while the check ran is not what was checked: nothing is published on it, or
    /// on the release that was checked, and the step fails, so no marker is written and the next
    /// run checks the version with the new release.
    #[test]
    fn a_pass_is_published_only_while_the_checked_release_is_the_newest() {
        let text = workflow();
        let job = &text[text.find("\n  publish:").expect("the publish job")..];
        let step = steps(job).into_iter().find(|s| s.contains("claude-code-ok.txt on the newest release")).unwrap();
        let env = [("RESULT", "ok"), ("VERSION", "2.1.335"), ("TAG", "v0.1.11")];
        let (ok, up, log) = on_releases(&script(step), &env, "v0.1.12", &[], "");
        assert!(!ok && up.is_none(), "{log}");
        assert!(!log.contains("release upload"), "{log}");
        let (ok, up, log) = on_releases(&script(step), &[("RESULT", "ok"), ("VERSION", "2.1.335")], "v0.1.12", &[], "");
        assert!(!ok && up.is_none(), "no tag checked: {log}");
        // A release made the newest while the version was being published (its carry may have
        // read the lists before this upload): the step fails, so no marker is written.
        let env = [("RESULT", "ok"), ("VERSION", "2.1.335"), ("TAG", "v0.1.12"), ("FAKE_LATEST_AFTER", "v0.1.13")];
        let (ok, up, log) = on_releases(&script(step), &env, "v0.1.12", &[], "");
        assert!(!ok && up.is_some(), "uploaded, then found moved: {log}");
        assert!(log.contains("the newest release is now v0.1.13"), "{log}");
        let env = [("RESULT", "ok"), ("VERSION", "2.1.335"), ("TAG", "v0.1.12"), ("FAKE_LATEST_AFTER", "v0.1.12")];
        let (ok, _, log) = on_releases(&script(step), &env, "v0.1.12", &[], "");
        assert!(ok, "still the newest: {log}");
    }

    /// As `on_releases`, with the outputs the step wrote (`GITHUB_OUTPUT`).
    fn with_outputs(body: &str, env: &[(&str, &str)], tag: &str, published: &[(&str, &str)]) -> (bool, String, String) {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let file = std::env::temp_dir().join(format!("rec-outputs-{}-{nonce}.txt", std::process::id()));
        let path = file.display().to_string();
        let mut env = env.to_vec();
        env.push(("GITHUB_OUTPUT", &path));
        let (ok, _, log) = on_releases(body, &env, tag, published, "");
        let outputs = std::fs::read_to_string(&file).unwrap_or_default();
        let _ = std::fs::remove_file(&file);
        (ok, outputs, log)
    }

    /// A mismatch is remembered as a pass is published: only while the release checked is still
    /// the newest. A new release may read the screens again, so the next run checks it.
    #[test]
    fn a_version_is_marked_only_while_the_checked_release_is_the_newest() {
        let text = workflow();
        let at = |what: &str| text.find(what).unwrap_or_else(|| panic!("{what}"));
        let remember = &text[at("
  remember:")
            ..at("
  publish:")];
        let steps = steps(remember);
        let newest = steps.iter().find(|s| s.contains("id: newest")).expect("the newest-release step");
        assert!(newest.contains("TAG: ${{ needs.version.outputs.tag }}"), "{newest}");
        for name in ["name: Write the marker", "name: Keep it"] {
            let step = steps.iter().find(|s| s.contains(name)).unwrap_or_else(|| panic!("{name}"));
            assert!(step.contains("if: steps.newest.outputs.mark == 'true'"), "{name}");
        }
        assert!(at("id: newest") < at("name: Write the marker"));
        let mark = |tag: &str, newest_now: &str| {
            with_outputs(&script(newest), &[("VERSION", "2.1.335"), ("TAG", tag)], newest_now, &[])
        };
        let (ok, outputs, log) = mark("v0.1.14", "v0.1.14");
        assert!(ok && outputs.lines().any(|l| l == "mark=true"), "{outputs} {log}");
        let (ok, outputs, log) = mark("v0.1.14", "v0.1.15");
        assert!(ok && outputs.lines().any(|l| l == "mark=false"), "moved on: {outputs} {log}");
        let (ok, outputs, _) = mark("", "v0.1.15");
        assert!(ok && outputs.lines().any(|l| l == "mark=false"), "no tag checked");
        let (ok, outputs, _) = mark("v0.1.14", "");
        assert!(!ok && !outputs.contains("mark="), "no newest release read");
    }

    /// The carry that runs again after a release became the newest uploads nothing when the list
    /// is the same (its date aside): an upload deletes the file first, and latest/download/ would
    /// have none for that moment.
    #[test]
    fn a_list_that_says_the_same_is_not_uploaded_again() {
        let body = "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Tag v0.1.15";
        let list = "claude-code-ok: 1
updated: 2026-11-30
ok: 2.1.333
ok: 2.1.334
";
        let (ok, up, log) = on_releases(body, &[], "v0.1.15", &[("v0.1.15", list), ("v0.1.14", list)], "");
        assert!(ok, "{log}");
        assert!(up.is_none() && !log.contains("release upload"), "{log}");
        // Something new on the release before: it comes on.
        let more = "claude-code-ok: 1
ok: 2.1.333
ok: 2.1.334
ok: 2.1.335
";
        let (ok, up, log) = on_releases(body, &[], "v0.1.15", &[("v0.1.15", list), ("v0.1.14", more)], "");
        assert!(ok && up.unwrap().contains("ok: 2.1.335"), "{log}");
        // A withdrawal on main: it goes on.
        let (ok, up, log) =
            on_releases(body, &[("FAKE_MAIN_WITHDRAWALS", "2.1.334")], "v0.1.15", &[("v0.1.15", list)], "");
        assert!(ok && up.unwrap().contains("withdrawn: 2.1.334"), "{log}");
        // A version that passed again: nothing new either.
        let body = "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.334 -Tag v0.1.15";
        let (ok, up, log) = on_releases(body, &[], "v0.1.15", &[("v0.1.15", list)], "");
        assert!(ok && up.is_none() && !log.contains("release upload"), "{log}");
    }

    /// The release job sends `make_latest: false` only for a new release: run again after the
    /// carry made it the newest, it must not make the release before the newest again.
    #[test]
    fn a_release_run_again_keeps_whether_it_is_the_newest() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let release = std::fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
        let (built, _) = release
            .split_once(
                "
  carry:",
            )
            .unwrap();
        let steps = steps(built);
        let new = steps.iter().find(|s| s.contains("id: new")).expect("the step that looks the release up");
        let upload = steps.iter().find(|s| s.contains("softprops/action-gh-release@")).unwrap();
        assert!(upload.contains("make_latest: ${{ steps.new.outputs.make-latest }}"), "{upload}");
        assert!(built.find("id: new").unwrap() < built.find("softprops/action-gh-release@").unwrap());
        assert!(!new.contains("continue-on-error") && !new.contains("if:"), "{new}");
        let look = |env: &[(&str, &str)], published: &[(&str, &str)]| {
            let mut env = env.to_vec();
            env.push(("GITHUB_REF_NAME", "v0.1.15"));
            with_outputs(&script(new), &env, "v0.1.14", published)
        };
        let (ok, outputs, log) = look(&[], &[]);
        assert!(ok && outputs.lines().any(|l| l == "make-latest=false"), "new: {outputs} {log}");
        let (ok, outputs, log) = look(
            &[],
            &[(
                "v0.1.15",
                "claude-code-ok: 1
",
            )],
        );
        assert!(ok && outputs.lines().any(|l| l == "make-latest="), "published already: {outputs} {log}");
        let (ok, outputs, _) = look(&[("FAKE_VIEW_FAILS", "1")], &[]);
        assert!(!ok && outputs.is_empty(), "not known: nothing is published");
    }

    /// Runs `body` in PowerShell as the runner does (`$ErrorActionPreference` set first, the last
    /// exit code returned), from the repository's root, with a stand-in `gh` serving `published`
    /// (the newest release `tag` first); a release named `broken` lists the file but its download
    /// fails. What was uploaded (to `tag` only), and the log.
    fn on_releases(
        body: &str,
        env: &[(&str, &str)],
        tag: &str,
        published: &[(&str, &str)],
        broken: &str,
    ) -> (bool, Option<String>, String) {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rec-publish-{}-{nonce}", std::process::id()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // A stand-in for the `gh release` calls the step makes: the newest release `FAKE_TAG`, the
        // releases `FAKE_TAGS` (newest first), and each one's list in `FAKE_DIR/<tag>.txt`.
        let gh = r#"
"$args" | Add-Content -LiteralPath $env:FAKE_LOG
$slot = Join-Path $env:FAKE_DIR 'slot'
$recovery = Join-Path $env:FAKE_DIR 'recovery'
$label = "$slot.label"
$starter = Join-Path $env:FAKE_DIR 'starter'
if ($args[0] -eq 'api') {
  # GitHub's clock: FAKE_SERVER_AHEAD_MINUTES ahead of this one; FAKE_NO_DATE: no answer.
  if ($args -contains 'rate_limit') {
    if ($env:FAKE_NO_DATE) { exit 1 }
    $now = [DateTimeOffset]::UtcNow.AddMinutes([int]"0$env:FAKE_SERVER_AHEAD_MINUTES")
    'HTTP/2.0 200 OK'; "Date: $($now.ToString('r'))"; ''; '{}'; exit 0
  }
  $url = $args | Where-Object { $_ -like 'repos/*' }
  if ($url -ceq 'repos/{owner}/{repo}/contents/tools/claude-code-withdrawn.txt?ref=main') {
    if ($env:FAKE_MAIN_MISSING) { exit 1 }
    $env:FAKE_MAIN_WITHDRAWALS; exit 0
  }
  if ($url -match '/releases/tags/([^/]+)$') {
    $tag = $Matches[1]
    $source = Join-Path $env:FAKE_DIR "$tag.txt"
    $assets = @()
    if (Test-Path -LiteralPath $source) {
      $assets += @{ name='claude-code-ok.txt'; id=100+[array]::IndexOf(($env:FAKE_TAGS -split ','), $tag); updated_at=(Get-FileHash $source).Hash; state='uploaded' }
    } elseif ($tag -eq $env:FAKE_BROKEN) {
      $assets += @{ name='claude-code-ok.txt'; id=200; updated_at='broken'; state='uploaded' }
    }
    if ($tag -eq $env:FAKE_TAG -and (Test-Path $slot)) {
      $item = Get-Item $slot
      $state = if ($item.Length -eq 0) { 'starter' } else { 'uploaded' }
      $assets += @{ name='claude-code-ok.pending.txt'; id=300; updated_at='1'; state=$state; label=(Get-Content $label); created_at=$item.CreationTimeUtc }
    }
    if ($tag -eq $env:FAKE_TAG -and (Test-Path $recovery)) {
      $assets += @{ name='claude-code-ok.recover-300.txt'; id=301; updated_at='1'; state='uploaded' }
    }
    if ($tag -eq $env:FAKE_TAG -and (Test-Path $starter)) {
      $created = (Get-Item $starter).CreationTimeUtc.AddMinutes(-[int]$env:FAKE_STARTER_AGE_MINUTES)
      $assets += @{ name=$env:FAKE_STARTER; id=400; updated_at='1'; state='starter'; label=$env:FAKE_STARTER_LABEL; created_at=$created }
    }
    ConvertTo-Json -InputObject $assets -Compress; exit 0
  }
  if ($url -eq 'repos/{owner}/{repo}/actions/runs/17/attempts/1') {
    if ($env:FAKE_ACTIVE) { 'in_progress' } else { 'completed' }; exit 0
  }
  if ($url -like '*/assets/400' -and $args -contains 'DELETE') { Remove-Item $starter; exit 0 }
  if ($url -like '*/assets/300' -and $args -contains 'PATCH') { Move-Item $slot $recovery; exit 0 }
  if ($url -like '*/assets/300' -and $args -contains 'DELETE') { Remove-Item $slot; exit 0 }
  if ($url -like '*/assets/301' -and $args -contains 'DELETE') { Remove-Item $recovery; exit 0 }
  exit 2
}
switch ($args[1]) {
  'view' {
    # A release by its tag: there when it is one of FAKE_TAGS (FAKE_VIEW_FAILS: no answer).
    if ($args.Count -gt 2 -and !"$($args[2])".StartsWith('-')) {
      if ($env:FAKE_VIEW_FAILS) { [Console]::Error.WriteLine('connection reset'); exit 1 }
      if (($env:FAKE_TAGS -split ',') -ccontains $args[2]) { $args[2]; exit 0 }
      [Console]::Error.WriteLine('release not found'); exit 1
    }
    # FAKE_LATEST_AFTER: the newest release once something was uploaded (a release made meanwhile).
    if ($env:FAKE_LATEST_AFTER -and (Test-Path $env:FAKE_UPLOADED)) { $env:FAKE_LATEST_AFTER; exit 0 }
    if ($env:FAKE_TAG) { $env:FAKE_TAG; exit 0 } else { exit 1 }
  }
  'edit' { exit 0 }
  'list' { $env:FAKE_TAGS -split ',' | Where-Object { $_ }; exit 0 }
  'download' {
    $out = $args[$args.IndexOf('--output') + 1]
    $file = Join-Path $env:FAKE_DIR "$($args[2]).txt"
    if ($args[2] -eq $env:FAKE_TAG -and (Test-Path $starter) -and $args -contains $env:FAKE_STARTER) { exit 1 }
    if ($args[2] -eq $env:FAKE_REPLACED -and !(Test-Path "$file.changed")) {
      Set-Content $file "claude-code-ok: 1`nok: 2.1.336"
      Set-Content "$file.changed" 'replaced during download'
      exit 1
    }
    if ($args -contains 'claude-code-ok.recover-300.txt') { $file = $recovery }
    if ($args[2] -eq $env:FAKE_BROKEN) { [Console]::Error.WriteLine('connection reset'); exit 1 }
    if (Test-Path -LiteralPath $file) { Copy-Item -LiteralPath $file $out; exit 0 }
    [Console]::Error.WriteLine('no asset'); exit 1
  }
  'upload' {
    if ($args[2] -ne $env:FAKE_TAG) { exit 1 }
    $uploadName = [IO.Path]::GetFileName(($args[3] -split '#')[0])
    if ((Test-Path $starter) -and $uploadName -eq $env:FAKE_STARTER) { exit 1 }
    if ($args[3] -match '^(.*claude-code-ok\.pending\.txt)#(.+)$') {
      if ((Test-Path $slot) -or $args -contains '--clobber') { exit 1 }
      if ($env:FAKE_FAILED_SLOT -and !(Test-Path "$slot.failed")) {
        $failedOwner = if ($env:FAKE_FAILED_SLOT -like 'ours*') { $Matches[2] } else { 'local-other' }
        Set-Content $label $failedOwner
        if ($env:FAKE_FAILED_SLOT -eq 'ours-uploaded') { Copy-Item -LiteralPath $Matches[1] $slot } else { $null = New-Item $slot -ItemType File }
        $null = New-Item "$slot.failed" -ItemType File
        exit 1
      }
      Copy-Item -LiteralPath $Matches[1] $slot
      Set-Content $label $Matches[2]
      $source = Join-Path $env:FAKE_DIR "$($args[2]).txt"
      if ($env:FAKE_RACE -and ($env:FAKE_RACE -eq 'always' -or !(Test-Path "$source.changed"))) {
        if (!(Test-Path $source)) { Set-Content $source 'claude-code-ok: 1' }
        Add-Content $source 'ok: 2.1.338'
        Set-Content "$source.changed" 'another publisher won'
      }
      exit 0
    }
    if (!(Test-Path $slot) -or $args -notcontains '--clobber') { exit 1 }
    Copy-Item -LiteralPath $args[3] (Join-Path $env:FAKE_DIR "$($args[2]).txt") -Force
    Copy-Item -LiteralPath $args[3] $env:FAKE_UPLOADED; exit 0
  }
}
exit 2
"#;
        // A program of its own, as the real `gh` is (a script would run inside the step's shell).
        std::fs::write(bin.join("gh-fake.ps1"), gh).unwrap();
        std::fs::write(bin.join("gh.cmd"), "@pwsh -NoProfile -NonInteractive -File \"%~dp0gh-fake.ps1\" %*\r\n")
            .unwrap();
        let served = dir.join("published");
        std::fs::create_dir_all(&served).unwrap();
        if env.iter().any(|(name, _)| *name == "FAKE_STARTER") {
            std::fs::write(served.join("starter"), "").unwrap();
        }
        if env.iter().any(|(name, _)| *name == "FAKE_CANCELLED") {
            std::fs::write(served.join("slot"), "claude-code-ok: 1\nok: 2.1.331\n").unwrap();
            std::fs::write(served.join("slot.label"), "actions/17/1/abc").unwrap();
        }
        for (from, body) in published {
            std::fs::write(served.join(format!("{from}.txt")), body).unwrap();
        }
        let mut tags: Vec<&str> = published.iter().map(|(from, _)| *from).collect();
        if !tag.is_empty() && !tags.contains(&tag) {
            tags.insert(0, tag);
        }
        if !broken.is_empty() && !tags.contains(&broken) {
            tags.push(broken);
        }
        let file = dir.join("step.ps1");
        let body = format!(
            "$ErrorActionPreference = 'stop'\n{body}\nif ((Test-Path -LiteralPath variable:\\LASTEXITCODE)) {{ exit $LASTEXITCODE }}\n"
        );
        std::fs::write(&file, body).unwrap();
        let uploaded = dir.join("uploaded.txt");
        let path = std::env::join_paths(
            std::iter::once(bin.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
        )
        .unwrap();
        let checkout_tools = dir.join("tools");
        std::fs::create_dir(&checkout_tools).unwrap();
        if let Some((_, lines)) = env.iter().find(|(key, _)| *key == "FAKE_CHECKOUT_WITHDRAWALS") {
            std::fs::write(checkout_tools.join("claude-code-withdrawn.txt"), lines).unwrap();
        }
        for script in ["publish-claude-code-ok.ps1", "write-claude-code-ok.ps1"] {
            std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(script), checkout_tools.join(script))
                .unwrap();
        }
        let mut command = Command::new("pwsh");
        command
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(&file)
            .current_dir(&dir)
            .env("PATH", path)
            .env("FAKE_BROKEN", broken)
            .env("RUNNER_TEMP", &dir);
        for (key, value) in env {
            command.env(key, value);
        }
        let out = command
            .env("FAKE_TAG", tag)
            .env("FAKE_LOG", dir.join("gh.log"))
            .env("FAKE_DIR", &served)
            .env("FAKE_TAGS", tags.join(","))
            .env("FAKE_UPLOADED", &uploaded)
            .output()
            .expect("pwsh runs the step's script");
        let mut log = std::fs::read_to_string(dir.join("gh.log")).unwrap_or_default();
        if !out.status.success() {
            log.push_str(&String::from_utf8_lossy(&out.stdout));
            log.push_str(&String::from_utf8_lossy(&out.stderr));
        }
        let up = std::fs::read_to_string(&uploaded).ok();
        let _ = std::fs::remove_dir_all(&dir);
        (out.status.success(), up, log)
    }

    #[test]
    fn publishing_adds_the_passed_version_to_the_newest_releases_list() {
        // No list yet: it starts with this version.
        let (ok, up, log) = publish("ok", "2.1.335", "v0.1.11", &[]);
        assert!(ok, "{log}");
        let up = up.expect("uploaded");
        assert!(up.starts_with("claude-code-ok: 1\nupdated: "), "{up}");
        assert!(up.ends_with("\nok: 2.1.335\n"), "{up}");
        assert!(log.contains("release upload v0.1.11"), "{log}");
        // A list: the version joins it, in order, each once; keys it does not know are dropped.
        let old = "claude-code-ok: 1\nupdated: 2026-11-30\nok: 2.1.333\nok: 2.1.340\nlater: x\n";
        let (ok, up, _) = publish("ok", "2.1.335", "v0.1.11", &[("v0.1.11", old)]);
        assert!(ok);
        let up = up.unwrap();
        let listed: Vec<&str> = up.lines().filter_map(|l| l.strip_prefix("ok: ")).collect();
        assert_eq!(listed, ["2.1.333", "2.1.335", "2.1.340"]);
        let (_, up, _) = publish("ok", "2.1.333", "v0.1.11", &[("v0.1.11", old)]);
        assert_eq!(up.unwrap().matches("ok: 2.1.333").count(), 1, "once");
        // Not a pass: nothing is read or written.
        let (ok, up, log) = publish("mismatch", "2.1.335", "v0.1.11", &[("v0.1.11", old)]);
        assert!(ok && up.is_none() && log.is_empty(), "{log}");
        // No release to publish on: the step fails, and nothing is uploaded.
        let (ok, up, _) = publish("ok", "2.1.335", "", &[]);
        assert!(!ok && up.is_none());
        // A list that does not read as its grammar is replaced by this version alone.
        let (ok, up, _) = publish("ok", "2.1.336", "v0.1.11", &[("v0.1.11", "<html>not found</html>")]);
        assert!(ok);
        let up = up.unwrap();
        assert_eq!(up.lines().filter(|l| l.starts_with("ok: ")).collect::<Vec<_>>(), ["ok: 2.1.336"], "{up}");
        // Only one CR before the LF is dropped: with `\r\r\n` the value keeps a CR and is not a
        // version, so the list does not read (as in Switch and the mirror).
        let (ok, up, _) =
            publish("ok", "2.1.336", "v0.1.11", &[("v0.1.11", "claude-code-ok: 1\r\r\nok: 2.1.333\r\r\n")]);
        assert!(ok);
        let up = up.unwrap();
        assert_eq!(up.lines().filter(|l| l.starts_with("ok: ")).collect::<Vec<_>>(), ["ok: 2.1.336"], "{up}");
    }

    /// A release made while the check ran has no list yet (release.yml carries it on after): the
    /// versions passed before are read from the releases before it, so publishing drops none.
    #[test]
    fn publishing_keeps_the_versions_of_the_releases_before_the_newest() {
        let before = "claude-code-ok: 1\nupdated: 2026-11-30\nok: 2.1.333\nok: 2.1.334\n";
        let (ok, up, log) = publish("ok", "2.1.335", "v0.1.12", &[("v0.1.11", before)]);
        assert!(ok, "{log}");
        let listed =
            |up: &str| up.lines().filter_map(|l| l.strip_prefix("ok: ")).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(listed(&up.unwrap()), ["2.1.333", "2.1.334", "2.1.335"]);
        assert!(log.contains("release upload v0.1.12"), "{log}");
        // Both have one (the carry came first, or each has its own): their versions are joined.
        let newest = "claude-code-ok: 1\nok: 2.1.336\n";
        let (_, up, _) = publish("ok", "2.1.337", "v0.1.12", &[("v0.1.12", newest), ("v0.1.11", before)]);
        assert_eq!(listed(&up.unwrap()), ["2.1.333", "2.1.334", "2.1.336", "2.1.337"]);
    }

    /// Git's bash: on Windows the one beside git, not `System32\bash.exe` (WSL), which may come
    /// first on the PATH.
    fn git_bash() -> PathBuf {
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_default();
        let beside_git = program_files.join("Git").join("bin").join("bash.exe");
        if beside_git.is_file() { beside_git } else { PathBuf::from("bash") }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").args(args).current_dir(dir).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// The Forgejo mirror's step (tools/forgejo-mirror/mirror.yml), run in bash as the runner
    /// does, in a clone of a local bare repository, against a local folder for GitHub; the
    /// remote's commits after it.
    fn mirror(work: &Path, source: &Path) -> (bool, String) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../forgejo-mirror/mirror.yml");
        let text = std::fs::read_to_string(&path).unwrap();
        let step = steps(&text).into_iter().find(|s| s.contains("run: |")).expect("the mirror's step").to_owned();
        let file = work.parent().unwrap().join("mirror.sh");
        std::fs::write(&file, script(&step) + "\n").unwrap();
        let url = format!("file:///{}", source.display().to_string().replace('\\', "/"));
        let out = Command::new(git_bash()).arg(&file).current_dir(work).env("SOURCE", url).output().expect("bash runs");
        let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), said)
    }

    #[test]
    fn the_forgejo_mirror_commits_the_update_files_only_when_they_change_and_read() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rec-mirror-{}-{nonce}", std::process::id()));
        let (source, remote, work) = (dir.join("github"), dir.join("remote.git"), dir.join("work"));
        for d in [&source, &remote, &work] {
            std::fs::create_dir_all(d).unwrap();
        }
        git(&remote, &["init", "-q", "--bare", "-b", "main"]);
        git(&work, &["init", "-q", "-b", "main"]);
        git(
            &work,
            &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-q", "--allow-empty", "-m", "start"],
        );
        git(&work, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&work, &["push", "-q", "-u", "origin", "main"]);
        let commits = || git(&remote, &["rev-list", "--count", "main"]).trim().parse::<u32>().unwrap();
        let update = concat!(
            "manifest: 1\nversion: 0.1.12\n",
            "windows-x86_64.asset: claude-switch.exe\n",
            "windows-x86_64.url: https://github.com/Kaan88/claude-switch/releases/download/v0.1.12/claude-switch.exe\n",
            "windows-x86_64.sha256: 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
            "windows-x86_64.size: 1000\n",
        );
        std::fs::write(source.join("claude-switch-update.txt"), update).unwrap();
        std::fs::write(source.join("claude-code-ok.txt"), "claude-code-ok: 1\nok: 2.1.335\n").unwrap();

        let (ok, said) = mirror(&work, &source);
        assert!(ok, "{said}");
        assert_eq!(commits(), 2, "{said}");
        assert_eq!(std::fs::read_to_string(work.join("claude-switch-update.txt")).unwrap(), update);
        let message = git(&remote, &["log", "-1", "--format=%s %an <%ae>"]);
        assert_eq!(
            message.trim(),
            "Mirror claude-switch-update.txt claude-code-ok.txt from GitHub Update mirror <update-mirror@localhost>"
        );

        // Nothing changed: no commit.
        let (ok, said) = mirror(&work, &source);
        assert!(ok && said.contains("Nothing changed."), "{said}");
        assert_eq!(commits(), 2);

        // One changed: one commit, of it alone.
        std::fs::write(source.join("claude-code-ok.txt"), "claude-code-ok: 1\nok: 2.1.335\nok: 2.1.336\n").unwrap();
        let (ok, said) = mirror(&work, &source);
        assert!(ok, "{said}");
        assert_eq!(commits(), 3);
        assert_eq!(git(&remote, &["log", "-1", "--format=%s"]).trim(), "Mirror claude-code-ok.txt from GitHub");

        // A page instead of the file, or no file: the mirror keeps its copy and commits nothing.
        std::fs::write(source.join("claude-switch-update.txt"), "<html>Not Found</html>").unwrap();
        std::fs::remove_file(source.join("claude-code-ok.txt")).unwrap();
        let (ok, said) = mirror(&work, &source);
        assert!(ok, "{said}");
        assert!(said.contains("claude-switch-update.txt does not read as Switch reads it"), "{said}");
        assert!(said.contains("claude-code-ok.txt could not be downloaded"), "{said}");
        assert_eq!(commits(), 3);
        assert_eq!(std::fs::read_to_string(work.join("claude-switch-update.txt")).unwrap(), update);

        // Only what Switch reads is mirrored: a list naming no version at all, one naming something
        // that is not a version, one larger than Switch reads, a manifest of another app.
        std::fs::write(source.join("claude-switch-update.txt"), update.replace("claude-switch.exe", "other.exe")).unwrap();
        for (list, why) in [
            ("claude-code-ok: 1\n".to_owned(), "no version"),
            ("claude-code-ok: 1\nOK: 2.1.336\n".to_owned(), "a key of another case"),
            ("claude-code-ok: 1\nok: 2.1.336\nok: soon\n".to_owned(), "not a version"),
            (format!("claude-code-ok: 1\nok: 2.1.336\n# {}\n", "x".repeat(16_400)), "too large"),
        ] {
            std::fs::write(source.join("claude-code-ok.txt"), list).unwrap();
            let (ok, said) = mirror(&work, &source);
            assert!(ok && said.contains("Nothing changed."), "{why}: {said}");
            assert_eq!(commits(), 3, "{why}");
        }
        // A withdrawn line beside a version that counts is mirrored, and so is a list in which
        // every version is withdrawn (Switch reads it: there is nothing to install).
        let with = "claude-code-ok: 1\nok: 2.1.335\nok: 2.1.336\nwithdrawn: 2.1.336\n";
        std::fs::write(source.join("claude-code-ok.txt"), with).unwrap();
        let (ok, said) = mirror(&work, &source);
        assert!(ok, "{said}");
        assert_eq!(commits(), 4, "{said}");
        let all = "claude-code-ok: 1\nok: 2.1.336\nwithdrawn: 2.1.335\nwithdrawn: 2.1.336\n";
        std::fs::write(source.join("claude-code-ok.txt"), all).unwrap();
        let (ok, said) = mirror(&work, &source);
        assert!(ok, "{said}");
        assert_eq!(commits(), 5, "all withdrawn is mirrored: {said}");
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../forgejo-mirror/mirror.yml"));
        let text = text.unwrap();
        assert!(text.contains("runs-on: ubuntu-latest"), "the owner's runner's label");
        assert!(text.contains("curl -fsSL --proto-redir =https "), "redirects only over https");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The cases of tools/fixtures/claude-switch-update-vectors.txt: whether Switch reads it, why,
    /// and the file's bytes (its escapes decoded; Switch's test reads the same file).
    fn update_vectors(text: &str) -> Vec<(bool, String, Vec<u8>)> {
        let mut cases: Vec<(bool, String, Vec<u8>)> = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("== ") {
                let (kind, why) = rest.split_once(' ').expect("== ok|bad WHY");
                assert!(matches!(kind, "ok" | "bad"), "{line}");
                cases.push((kind == "ok", why.to_owned(), Vec::new()));
                continue;
            }
            let Some((_, _, bytes)) = cases.last_mut() else { continue };
            let mut chars = line.chars();
            while let Some(c) = chars.next() {
                if c != '\\' {
                    bytes.extend(c.to_string().as_bytes());
                    continue;
                }
                match chars.next() {
                    Some('r') => bytes.push(b'\r'),
                    Some('t') => bytes.push(b'\t'),
                    Some('x') => {
                        let hex: String = chars.by_ref().take(2).collect();
                        bytes.push(u8::from_str_radix(&hex, 16).expect("a byte"));
                    }
                    Some('u') => {
                        let hex: String = chars.by_ref().skip(1).take_while(|&c| c != '}').collect();
                        let c = char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap();
                        bytes.extend(c.to_string().as_bytes());
                    }
                    other => panic!("an unknown escape: {other:?}"),
                }
            }
            bytes.push(b'\n');
        }
        cases
    }

    /// Switch's update manifest is mirrored exactly when Switch reads it: every case of the shared
    /// vectors, which Switch's own test (`switch_update.rs`) reads the same way.
    #[test]
    fn the_forgejo_mirror_takes_the_update_manifest_as_switch_reads_it() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rec-mirror-update-{}-{nonce}", std::process::id()));
        let (source, remote, work) = (dir.join("github"), dir.join("remote.git"), dir.join("work"));
        for d in [&source, &remote, &work] {
            std::fs::create_dir_all(d).unwrap();
        }
        git(&remote, &["init", "-q", "--bare", "-b", "main"]);
        git(&work, &["init", "-q", "-b", "main"]);
        git(
            &work,
            &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-q", "--allow-empty", "-m", "start"],
        );
        git(&work, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&work, &["push", "-q", "-u", "origin", "main"]);
        let text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/claude-switch-update-vectors.txt"),
        )
        .unwrap();
        let cases = update_vectors(&text);
        assert!(cases.len() >= 30 && cases[0].0, "{}", cases.len());
        let mirrored = |bytes: &[u8]| {
            std::fs::write(source.join("claude-switch-update.txt"), bytes).unwrap();
            let (ok, said) = mirror(&work, &source);
            assert!(ok, "{said}");
            std::fs::read(work.join("claude-switch-update.txt")).ok().as_deref() == Some(bytes)
        };
        let mut kept: Option<Vec<u8>> = None;
        for (reads, why, bytes) in &cases {
            assert_eq!(mirrored(bytes), *reads, "{why}");
            if *reads {
                kept = Some(bytes.clone());
            } else {
                assert_eq!(std::fs::read(work.join("claude-switch-update.txt")).ok(), kept, "{why}: the copy is kept");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every action a workflow here uses (and the Forgejo mirror's) is pinned by its full commit,
    /// with the version beside it: a tag moved on the action's side cannot change what a release,
    /// a publish or the mirror runs.
    #[test]
    fn every_action_is_pinned_by_its_commit() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files: Vec<PathBuf> = std::fs::read_dir(root.join(".github/workflows"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "yml"))
            .collect();
        files.push(root.join("tools/forgejo-mirror/mirror.yml"));
        assert!(files.len() >= 5, "{files:?}");
        let mut seen = 0;
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            for line in text.lines().map(str::trim).filter(|l| l.starts_with("uses:") || l.starts_with("- uses:")) {
                let used = line.split_once("uses:").unwrap().1.trim();
                let (action, rest) = used.split_once('@').unwrap_or_else(|| panic!("{}: {line}", file.display()));
                let (sha, comment) = rest.split_once(" # v").unwrap_or_else(|| panic!("{}: {line}", file.display()));
                assert!(
                    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                    "{}: {action} is not pinned by a commit: {line}",
                    file.display()
                );
                assert!(comment.split('.').count() == 3, "{}: the full version beside it: {line}", file.display());
                seen += 1;
            }
        }
        assert!(seen >= 10, "{seen}");
    }

    /// A version withdrawn on the newest release never comes back from the lists of the releases
    /// before it, and a version that passes again after it was withdrawn stays withdrawn.
    #[test]
    fn a_withdrawn_version_never_comes_back_when_publishing() {
        let before = "claude-code-ok: 1\nok: 2.1.333\nok: 2.1.334\n";
        let newest = "claude-code-ok: 1\nok: 2.1.333\nwithdrawn: 2.1.334\n";
        let (ok, up, log) = publish("ok", "2.1.335", "v0.1.12", &[("v0.1.12", newest), ("v0.1.11", before)]);
        assert!(ok, "{log}");
        let up = up.unwrap();
        let key = |k: &str| up.lines().filter_map(|l| l.strip_prefix(k)).map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(key("ok: "), ["2.1.333", "2.1.335"]);
        assert_eq!(key("withdrawn: "), ["2.1.334"], "kept, so later merges honour it too");
        // It passed again, and stays withdrawn: the newest release's list says that already, so
        // nothing is uploaded; with a list to change, it is not in it either.
        let (ok, up, log) = publish("ok", "2.1.334", "v0.1.12", &[("v0.1.12", newest), ("v0.1.11", before)]);
        assert!(ok && up.is_none(), "{log}");
        let only = "claude-code-ok: 1
withdrawn: 2.1.334
";
        let (_, up, _) = publish("ok", "2.1.334", "v0.1.12", &[("v0.1.12", only), ("v0.1.11", before)]);
        let up = up.unwrap();
        assert!(up.contains("ok: 2.1.333") && !up.contains("ok: 2.1.334"), "it passed again, and stays withdrawn");
    }

    /// The writer and the Forgejo mirror read claude-code-ok.txt by the same grammar as Switch:
    /// each is run over the shared vectors (Switch's own test is in cc_update/list.rs).
    #[test]
    fn the_writer_and_the_mirror_follow_the_shared_grammar_vectors() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let vectors = root.join("tools").join("claude-code-ok-grammar.txt");
        for shell in ["pwsh", "powershell.exe"] {
            let out = Command::new(shell)
                .args(["-NoProfile", "-NonInteractive", "-File"])
                .arg(root.join("tools").join("write-claude-code-ok.ps1"))
                .arg("-CheckGrammar")
                .arg(&vectors)
                .output()
                .expect("PowerShell runs the writer");
            let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success() && said.trim() == "grammar: 49 vectors read as they should",
                "{shell}: {said}"
            );
        }
        let text = std::fs::read_to_string(root.join("tools").join("forgejo-mirror").join("mirror.yml")).unwrap();
        let step = steps(&text).into_iter().find(|s| s.contains("run: |")).expect("the mirror's step").to_owned();
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let file = std::env::temp_dir().join(format!("rec-grammar-{}-{nonce}.sh", std::process::id()));
        std::fs::write(&file, script(&step) + "\n").unwrap();
        // The vectors as checked out, and with CRLF line ends (a Windows checkout).
        let crlf = std::env::temp_dir().join(format!("rec-grammar-{}-{nonce}.txt", std::process::id()));
        let lf = std::fs::read_to_string(&vectors).unwrap().replace("\r\n", "\n");
        std::fs::write(&crlf, lf.replace('\n', "\r\n")).unwrap();
        for vectors in [&vectors, &crlf] {
            let unix = vectors.display().to_string().replace('\\', "/");
            let out = Command::new(git_bash()).arg(&file).env("CHECK_GRAMMAR", unix).output().expect("bash runs");
            let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success() && said.trim() == "grammar: 49 vectors", "the mirror: {said}");
        }
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(&crlf);
    }

    /// The withdrawals live in the repository (tools/claude-code-withdrawn.txt), not in a download:
    /// a version listed there goes from `ok:` though every list downloaded still names it as
    /// passed, and stays when it passes again.
    #[test]
    fn the_withdrawals_file_decides_whatever_the_downloaded_lists_say() {
        let body = "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.334";
        let lists = [
            ("v0.1.12", "claude-code-ok: 1\nok: 2.1.333\nok: 2.1.334\n"),
            ("v0.1.11", "claude-code-ok: 1\nok: 2.1.334\n"),
        ];
        let (ok, up, log) = on_releases(body, &[("FAKE_MAIN_WITHDRAWALS", "2.1.334")], "v0.1.12", &lists, "");
        assert!(ok, "{log}");
        let up = up.unwrap();
        assert!(!up.contains("ok: 2.1.334") && up.contains("withdrawn: 2.1.334") && up.contains("ok: 2.1.333"), "{up}");
        let (ok, up, log) = on_releases(body, &[("FAKE_MAIN_MISSING", "1")], "v0.1.12", &lists, "");
        assert!(!ok && up.is_none() && log.contains("could not be read from main"), "{log}");
    }

    #[test]
    fn a_concurrent_change_is_merged_before_upload_even_on_the_first_publication() {
        let body = "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.335";
        for lists in [&[][..], &[("v1", "claude-code-ok: 1\nok: 2.1.330\n")][..]] {
            let (ok, up, log) = on_releases(body, &[("FAKE_RACE", "1")], "v1", lists, "");
            assert!(ok, "{log}");
            let up = up.unwrap();
            assert!(up.contains("ok: 2.1.335") && up.contains("ok: 2.1.338"), "{up}");
            assert_eq!(log.lines().filter(|l| l.starts_with("release upload") && l.ends_with("--clobber")).count(), 1);
        }
    }

    #[test]
    fn a_cancelled_clobber_is_recovered_with_the_current_withdrawals() {
        let (ok, up, log) = on_releases(
            "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1",
            &[("FAKE_CANCELLED", "1"), ("FAKE_MAIN_WITHDRAWALS", "2.1.334")],
            "v1",
            &[],
            "",
        );
        assert!(ok, "{log}");
        let up = up.unwrap();
        assert!(up.contains("ok: 2.1.331") && up.contains("withdrawn: 2.1.334"), "{up}");
    }

    #[test]
    fn abandoned_starter_assets_are_removed_without_downloading_or_recovering_them() {
        let body = "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.335";
        for (name, label) in [
            ("claude-code-ok.pending.txt", "actions/17/1/abc"),
            ("claude-code-ok.txt", ""),
            ("claude-code-ok.recover-99.txt", ""),
        ] {
            let (ok, up, log) = on_releases(
                body,
                &[("FAKE_STARTER", name), ("FAKE_STARTER_LABEL", label)],
                "v2",
                &[("v1", "claude-code-ok: 1\nok: 2.1.330\n")],
                "",
            );
            assert!(ok, "{name}: {log}");
            let up = up.unwrap();
            assert!(up.contains("ok: 2.1.330") && up.contains("ok: 2.1.335"), "{up}");
            assert!(log.contains("DELETE repos/{owner}/{repo}/releases/assets/400"), "{log}");
            assert!(!log.contains(&format!("release download v2 --pattern {name}")), "{log}");
        }
    }

    #[test]
    fn a_live_workflows_starter_reservation_is_left_alone() {
        let (ok, up, log) = on_releases(
            "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.335",
            &[
                ("FAKE_STARTER", "claude-code-ok.pending.txt"),
                ("FAKE_STARTER_LABEL", "actions/17/1/abc"),
                ("FAKE_ACTIVE", "1"),
            ],
            "v2",
            &[],
            "",
        );
        assert!(!ok && up.is_none() && log.contains("after five attempts"), "{log}");
        assert!(!log.contains("DELETE") && !log.contains("PATCH"), "{log}");
    }

    #[test]
    fn another_local_publishers_starter_is_held_for_ten_minutes() {
        // The age is measured on GitHub's clock (the Date header), not this machine's; without
        // that clock the reservation is kept.
        for (age, ahead, no_date, abandoned) in
            [("9", "", "", false), ("11", "", "", true), ("0", "11", "", true), ("11", "", "1", false)]
        {
            let (ok, up, log) = on_releases(
                "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.335",
                &[
                    ("FAKE_STARTER", "claude-code-ok.pending.txt"),
                    ("FAKE_STARTER_LABEL", "local-abc"),
                    ("FAKE_STARTER_AGE_MINUTES", age),
                    ("FAKE_SERVER_AHEAD_MINUTES", ahead),
                    ("FAKE_NO_DATE", no_date),
                ],
                "v2",
                &[],
                "",
            );
            assert_eq!(ok, abandoned, "{log}");
            assert_eq!(log.contains("DELETE repos/{owner}/{repo}/releases/assets/400"), abandoned, "{log}");
            if abandoned {
                assert!(up.unwrap().contains("ok: 2.1.335"));
            } else {
                assert!(up.is_none() && log.contains("after five attempts"), "{log}");
            }
        }
    }

    #[test]
    fn a_failed_reservation_upload_cleans_only_its_own_starter_before_retrying() {
        for owner in ["ours", "ours-uploaded", "theirs"] {
            let (ok, up, log) = on_releases(
                "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.335",
                &[("FAKE_FAILED_SLOT", owner)],
                "v2",
                &[],
                "",
            );
            if owner.starts_with("ours") {
                assert!(ok && up.unwrap().contains("ok: 2.1.335"), "{log}");
                assert_eq!(log.matches("claude-code-ok.pending.txt#").count(), 2, "{log}");
            } else {
                assert!(!ok && up.is_none() && log.contains("after five attempts"), "{log}");
                assert!(!log.contains("DELETE") && !log.contains("PATCH"), "{log}");
            }
        }
    }

    #[test]
    fn a_failed_download_from_an_older_release_is_retried_if_its_inputs_changed() {
        let (ok, up, log) = on_releases(
            "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.335",
            &[("FAKE_REPLACED", "v1")],
            "v2",
            &[("v1", "claude-code-ok: 1\nok: 2.1.330\n")],
            "",
        );
        assert!(ok, "{log}");
        let up = up.unwrap();
        assert!(up.contains("ok: 2.1.335") && up.contains("ok: 2.1.336"), "{up}");
        assert_eq!(log.matches("release download v1 --pattern").count(), 2);
    }

    #[test]
    fn persistent_conflicts_fail_without_overwriting_the_other_publisher() {
        let (ok, up, log) = on_releases(
            "pwsh -NoProfile -File tools/publish-claude-code-ok.ps1 -Version 2.1.335",
            &[("FAKE_RACE", "always")],
            "v1",
            &[],
            "",
        );
        assert!(!ok && up.is_none() && log.contains("after five attempts"), "{log}");
    }

    /// A release that lists the file whose download fails stops the publish: nothing is uploaded,
    /// so a list (and its withdrawals) is never taken for a missing one.
    #[test]
    fn a_list_that_cannot_be_downloaded_stops_the_publish() {
        let lists = [("v0.1.12", "claude-code-ok: 1\nok: 2.1.333\n")];
        let (ok, up, log) = publish_broken("v0.1.11", &lists);
        assert!(!ok && up.is_none(), "{log}");
        assert!(log.contains("lists claude-code-ok.txt but it could not be downloaded"), "{log}");
        // The newest release's own list, broken: the same.
        let (ok, up, _) = publish_broken("v0.1.12", &[]);
        assert!(!ok && up.is_none());
    }

    fn publish_broken(broken: &str, lists: &[(&str, &str)]) -> (bool, Option<String>, String) {
        let text = workflow();
        let job = &text[text.find("\n  publish:").expect("the publish job")..];
        let step = steps(job).into_iter().find(|s| s.contains("claude-code-ok.txt on the newest release")).unwrap();
        let (ok, up, mut log) = on_releases(
            &script(step),
            &[("RESULT", "ok"), ("VERSION", "2.1.335"), ("TAG", "v0.1.12")],
            "v0.1.12",
            lists,
            broken,
        );
        if !ok {
            log.push_str("(failed)");
        }
        (ok, up, log)
    }

    /// The release's carry and the re-publish on a withdrawal run the same publish, from the
    /// checkout: the carry onto the new release, joined with the releases before it.
    #[test]
    fn the_release_carry_and_a_withdrawal_publish_the_list_with_the_withdrawals() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let release = std::fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
        let (_, job) = release.split_once("\n  carry:").expect("a separate carry job");
        assert!(job.lines().any(|l| l == "    needs: manifest"));
        assert!(!release.contains("group: claude-code-ok"));
        let carry = steps(job).into_iter().find(|s| s.contains("Carry on the passed")).unwrap().to_owned();
        assert!(!carry.contains("continue-on-error"), "a carry that fails is seen");
        // The release is not the newest until the list is on it: its own job publishes it so, and
        // the carry's job makes it the newest after the carry.
        let (built, _) = release.split_once("\n  carry:").unwrap();
        let upload = steps(built).into_iter().find(|s| s.contains("softprops/action-gh-release@")).unwrap();
        assert!(upload.contains("make_latest: ${{ steps.new.outputs.make-latest }}"), "{upload}");
        let at = |what: &str| job.find(what).unwrap_or_else(|| panic!("{what}"));
        let latest = at("name: Make this release the newest");
        assert!(at("Carry on the passed") < latest && latest < at("name: Carry on what was published meanwhile"));
        let newest = steps(job).into_iter().find(|s| s.contains("name: Make this release the newest")).unwrap();
        assert!(!newest.contains("if:") && !newest.contains("continue-on-error"), "only after a carry that worked");
        // Never backwards: a run for an older release leaves a newer one the newest.
        let flip = |mine: &str, newest_now: &str| {
            on_releases(&script(newest), &[("GITHUB_REF_NAME", mine)], newest_now, &[], "")
        };
        let (ok, _, log) = flip("v0.1.15", "v0.1.14");
        assert!(ok && log.contains("release edit v0.1.15 --latest"), "{log}");
        let (ok, _, log) = flip("v0.2.0", "v0.1.14");
        assert!(ok && log.contains("release edit v0.2.0 --latest"), "{log}");
        for older in ["v0.1.16", "v0.1.15"] {
            let (ok, _, log) = flip("v0.1.15", older);
            assert!(ok && !log.contains("release edit"), "{older}: {log}");
        }
        let (ok, _, log) = flip("v0.1.15", "");
        assert!(!ok && !log.contains("release edit"), "no newest release read: {log}");
        // Then the carry runs again: what was published on the release before meanwhile comes on.
        let again = steps(job).into_iter().find(|s| s.contains("Carry on what was published meanwhile")).unwrap();
        assert!(script(again).contains("tools/publish-claude-code-ok.ps1 -Tag $env:GITHUB_REF_NAME"));
        assert!(!again.contains("if:") && !again.contains("continue-on-error"));
        let lists = [("v0.1.11", "claude-code-ok: 1\nok: 2.1.333\nok: 2.1.334\n")];
        let (ok, up, log) = on_releases(&script(&carry), &[("GITHUB_REF_NAME", "v0.1.12")], "v0.1.12", &lists, "");
        assert!(ok, "{log}");
        assert!(up.unwrap().contains("ok: 2.1.334"), "carried on");
        assert!(log.contains("release upload v0.1.12"), "{log}");
        let republish = std::fs::read_to_string(root.join(".github/workflows/claude-code-withdrawn.yml")).unwrap();
        let (_, job) = republish.split_once("\n  republish:").unwrap();
        assert!(job.lines().any(|line| line == "    if: github.ref == 'refs/heads/main'"));
        assert!(republish.contains("- tools/claude-code-withdrawn.txt") && republish.contains("workflow_dispatch"));
        assert!(!republish.contains("group: claude-code-ok"));
        let step = steps(&republish).into_iter().find(|s| s.contains("run: |")).unwrap().to_owned();
        assert!(script(&step).contains("tools/publish-claude-code-ok.ps1"));
        let (ok, up, log) = on_releases(
            &script(&step),
            &[("FAKE_CHECKOUT_WITHDRAWALS", "2.1.333\n"), ("FAKE_MAIN_WITHDRAWALS", "2.1.334")],
            "v0.1.12",
            &[("v0.1.12", "claude-code-ok: 1\nok: 2.1.333\nok: 2.1.334\n")],
            "",
        );
        assert!(ok, "{log}");
        let up = up.unwrap();
        assert!(
            up.contains("withdrawn: 2.1.333") && up.contains("withdrawn: 2.1.334") && !up.contains("ok: 2."),
            "{up}"
        );
    }

    fn autofix() -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/compat-autofix.yml");
        lf(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
    }

    /// A new empty folder of this test run.
    fn scratch(name: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rec-{name}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The released Switch is checked with main's scripts and expectations; another branch's can be
    /// tried, and that publishes nothing.
    #[test]
    fn the_release_is_checked_with_mains_tests_and_a_branchs_tests_publish_nothing() {
        let main = target("refs/heads/main", "", "v0.1.14").expect("a run on main");
        assert_eq!((main["tests"].as_str(), main["publish"].as_str()), ("0123abc", "true"));
        let tried = target_with_tests("refs/heads/main", "", "compat/x-1", "v0.1.14").expect("a branch's tests");
        assert_eq!(tried["ref"], "refs/tags/v0.1.14");
        assert_eq!(
            (tried["tests"].as_str(), tried["publish"].as_str(), tried["tag"].as_str()),
            ("compat/x-1", "false", "")
        );
        // Other code is checked with its own tests.
        assert!(!target("refs/heads/main", "main", "v0.1.14").unwrap().contains_key("tests"));
        assert!(!target("refs/heads/fix", "", "v0.1.14").unwrap().contains_key("tests"));
        // Only with the newest release, and only a ref.
        assert!(target_with_tests("refs/heads/main", "main", "x", "v0.1.14").is_none());
        assert!(target_with_tests("refs/heads/fix", "", "x", "v0.1.14").is_none());
        assert!(target_with_tests("refs/heads/main", "", "x\npublish=true", "v0.1.14").is_none());
        // Such a run fails when a screen does not match: compat-autofix.yml reads its result.
        let text = workflow();
        let fail = steps(&text).into_iter().find(|s| s.contains("name: Fail when the tests asked for")).unwrap();
        assert!(fail.contains("if: always() && inputs.tests != '' && steps.run.outputs.result != 'ok'"), "{fail}");
        assert!(fail.contains("exit 1"));
    }

    /// Main's tests replace the release's own, but not one the release does not have, not one that
    /// changed together with the app since, and nothing that is no script or expectation.
    #[test]
    fn only_tests_the_release_has_are_replaced() {
        let dir = scratch("tests");
        let write = |path: &str, text: &str| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let ours = "tools/screen-recorder";
        for path in ["scripts/a.txt", "scripts/a.json", "expect/a.expect", "scripts/b.txt", "expect/b.expect"] {
            write(&format!("{ours}/{path}"), "old");
            write(&format!("compat-tests/{ours}/{path}"), "old");
        }
        git(&dir, &["init", "-q"]);
        let main = dir.join("compat-tests");
        let commit = || {
            git(&main, &["add", "-A"]);
            git(&main, &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "x"]);
        };
        git(&main, &["init", "-q"]);
        commit();
        git(&main, &["tag", "v1"]);
        for path in ["scripts/a.txt", "scripts/a.json", "scripts/new.txt", "expect/a.expect", "expect/new.expect"] {
            write(&format!("compat-tests/{ours}/{path}"), "new");
        }
        commit();
        // One merge with the app's change and the test's in commits of their own.
        git(&main, &["switch", "-qc", "side"]);
        write("compat-tests/bins/reader.rs", "new");
        commit();
        write(&format!("compat-tests/{ours}/expect/b.expect"), "new");
        commit();
        git(&main, &["switch", "-q", "-"]);
        let merge =
            ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "merge", "-q", "--no-ff", "-m", "x", "side"];
        git(&main, &merge);
        let text = workflow();
        let step = steps(&text).into_iter().find(|s| s.contains("name: Use the current scripts")).expect("the step");
        assert!(step.contains("if: needs.version.outputs.tests != ''"));
        let file = dir.join("step.ps1");
        std::fs::write(&file, "$ErrorActionPreference = 'Stop'\n".to_owned() + &script(step)).unwrap();
        let out = Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(&file)
            .current_dir(&dir)
            .env("CODE", "refs/tags/v1")
            .output()
            .expect("pwsh runs the step");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let read = |path: &str| std::fs::read_to_string(dir.join(ours).join(path)).ok();
        assert_eq!(read("scripts/a.txt").as_deref(), Some("new"));
        assert_eq!(read("expect/a.expect").as_deref(), Some("new"));
        assert_eq!(read("scripts/a.json").as_deref(), Some("old"));
        assert_eq!((read("scripts/b.txt").as_deref(), read("expect/b.expect").as_deref()), (Some("old"), Some("old")));
        assert_eq!((read("scripts/new.txt"), read("expect/new.expect")), (None, None));
        assert!(!dir.join("compat-tests").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Whether tools/compat-autofix/guard.sh takes a change, when only the script `steer` failed.
    fn guard(change: impl Fn(&Path)) -> (bool, String) {
        let dir = scratch("guard");
        let repo = dir.join("repo");
        let write = |path: &str, text: &str| {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("tools/screen-recorder/scripts/steer.txt", "#: args --model haiku\n#: seconds 30\nsend one\n");
        write("tools/screen-recorder/expect/steer.expect", "[one]\nkind = idle\n");
        write("tools/screen-recorder/scripts/other.txt", "send two\n");
        write("bins/app.rs", "fn main() {}\n");
        let commit = || {
            git(&repo, &["add", "-A"]);
            git(
                &repo,
                &["-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-qm", "x", "--allow-empty"],
            );
            git(&repo, &["rev-parse", "HEAD"]).trim().to_owned()
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        let base = commit();
        change(&repo);
        let head = commit();
        std::fs::write(dir.join("failed.txt"), "steer\n").unwrap();
        let guard = Path::new(env!("CARGO_MANIFEST_DIR")).join("../compat-autofix/guard.sh");
        let out = Command::new(git_bash())
            .arg(guard)
            .args(["../failed.txt", &base, &head])
            .current_dir(&repo)
            .output()
            .expect("bash runs the guard");
        let _ = std::fs::remove_dir_all(&dir);
        let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), said)
    }

    #[test]
    fn an_automatic_fix_changes_only_the_tests_that_failed() {
        let scripts = "tools/screen-recorder/scripts";
        let put = |path: String, text: &'static str| move |repo: &Path| std::fs::write(repo.join(&path), text).unwrap();
        let steer = format!("{scripts}/steer.txt");
        let (ok, said) = guard(|repo| {
            std::fs::write(repo.join(&steer), "#: args --model haiku\n#: seconds 45\nsend one\n# Esc ends it.\nsleep 200\nsend \\e\\r\nwait back again 900\n").unwrap();
            std::fs::write(repo.join("tools/screen-recorder/expect/steer.expect"), "[one]\nkind = working\n").unwrap();
        });
        assert!(ok, "{said}");
        let refused = |change: &dyn Fn(&Path), why: &str| {
            let (ok, said) = guard(change);
            assert!(!ok && said.contains(why), "{why}: {said}");
        };
        refused(&|_| {}, "changes nothing");
        refused(&put("bins/app.rs".into(), "fn main() { }\n"), "Not a compatibility script");
        refused(&put(format!("{scripts}/other.txt"), "send three\n"), "did not fail");
        refused(&put(format!("{scripts}/more.txt"), "send one\n"), "Only existing test files");
        refused(&|repo| std::fs::remove_file(repo.join(&steer)).unwrap(), "Only existing test files");
        // How Claude Code is started stays: changed, added or taken out.
        for header in ["#: args --model opus\n#: seconds 30\n", "#: seconds 30\n"] {
            let text = format!("{header}send one\n");
            refused(&|repo| std::fs::write(repo.join(&steer), &text).unwrap(), "how a script starts Claude Code");
        }
        let env = "#: args --model haiku\n#: env A=1\n#: seconds 30\nsend one\n";
        refused(&put(steer.clone(), env), "how a script starts Claude Code");
        // What it types is what it typed before: nothing new reaches Claude Code or its shell mode.
        for typed in
            ["send !dir", "send \\x21dir", "send Run mkdir x", "send one\\r", "longpaste 900 one", "handover x one"]
        {
            let text = format!("#: args --model haiku\n#: seconds 30\nsend one\n{typed}\n");
            refused(&|repo| std::fs::write(repo.join(&steer), &text).unwrap(), "types or runs something new");
            // The last line counts without its newline too: the recorder reads it.
            let open_end = text.trim_end();
            refused(&|repo| std::fs::write(repo.join(&steer), open_end).unwrap(), "types or runs something new");
        }
        // Git shows a file with a NUL as binary, without its lines.
        let nul = "#: args --model opus\n#: seconds 30\nsend one\n# \0\n";
        refused(&put(steer.clone(), nul), "control character");
        let long = "#: args --model haiku\n#: seconds 30\n".to_owned() + &"send one\n".repeat(400);
        refused(&|repo| std::fs::write(repo.join(&steer), &long).unwrap(), "at most 300");
    }

    /// The model's part has no write access, main's own rules judge the change, and nothing is
    /// merged without CI, the real check and the review.
    #[test]
    fn an_automatic_fix_is_merged_only_after_the_guard_the_checks_and_an_approval() {
        let text = autofix();
        let job = |name: &str| {
            let from = &text[text.find(&format!("\n  {name}:\n")).unwrap_or_else(|| panic!("{name}")) + 1..];
            let end = from
                .match_indices("\n  ")
                .find(|(at, _)| from[at + 3..].starts_with(|c: char| c.is_ascii_lowercase()))
                .map_or(from.len(), |(at, _)| at);
            &from[..end]
        };
        // Whoever holds the sign-in, or reads the recordings, can write nothing to GitHub.
        for name in ["propose", "review"] {
            assert!(!job(name).contains(": write"), "{name}");
            assert_eq!(job(name).matches("${{ secrets.").count(), 1, "{name}");
            assert!(job(name).contains("persist-credentials: false"), "{name}");
        }
        for name in ["open", "verify", "merge", "report"] {
            assert!(!job(name).contains("secrets."), "{name}");
        }
        assert!(job("propose").contains("if: github.ref == 'refs/heads/main'"));
        assert!(job("review").contains("Read,Grep,Glob \"$RUNNER_TEMP/answer.json\" --model opus --effort high"));
        // The rules are copied before anything of the change is in the folder.
        let open = job("open");
        let at = |what: &str| open.find(what).unwrap_or_else(|| panic!("{what}"));
        assert!(at("cp tools/compat-autofix/guard.sh") < at("git apply"));
        // The failed scripts' names come from the job's output, not from a file the session can edit.
        for name in ["propose", "open", "merge"] {
            assert!(job(name).contains("tr ',' '\\n' <<< \"$SCRIPTS\" > \"$RUNNER_TEMP/failed.txt\""), "{name}");
            assert!(job(name).contains("guard.sh\" \"$RUNNER_TEMP/failed.txt\"") || name == "merge", "{name}");
        }
        assert!(
            at("git apply") < at("bash \"$RUNNER_TEMP/guard.sh\"")
                && at("bash \"$RUNNER_TEMP/guard.sh\"") < at("git push")
        );
        assert!(open.contains("if: needs.propose.outputs.kind == 'tests'"));
        let merge = job("merge");
        assert!(merge.contains("needs: [propose, open, verify, review]"));
        assert!(merge.contains("if: needs.review.outputs.verdict == 'approve'"));
        assert!(merge.contains("ref: ${{ github.sha }}"), "main's guard");
        assert!(merge.find("guard.sh").unwrap() < merge.find("gh pr merge").unwrap());
        assert!(merge.contains("--match-head-commit \"$SHA\""));
        // Merged is not the end: only a published version counts, and everything else is reported.
        assert!(
            job("recheck").contains("needs: [propose, merge]") && job("recheck").contains("Publish the passed version")
        );
        assert!(workflow().contains("\n    name: Publish the passed version\n"));
        assert!(job("report").contains("needs.recheck.result != 'success'"));
        // Only a version's first whole run asks for a fix, so a fix that does not help starts no other.
        let check = workflow();
        let fix = &check[check.find("\n  fix:").expect("the fix job")..];
        assert!(
            fix.contains("if: needs.check.outputs.seen != 'true' && inputs.only == ''")
                && fix.contains("compat-autofix.yml --ref main")
        );
    }

    /// A workflow's step run in bash with a stand-in gh whose first answer to each request (or
    /// every answer, with `down`) is an error: its text on stdout, as the real gh prints it.
    /// Whether the step passed, what it wrote as output, and whether it started a workflow.
    fn with_failing_requests(text: &str, step: &str, ci: &str, down: bool) -> (bool, String, bool) {
        let dir = scratch("requests");
        let stand_ins = r#"set -e
sleep() { echo x >> naps; if [[ $(wc -l < naps) -gt 40 ]]; then exit 9; fi; }
jq() { if [[ -n "$(cat)" ]]; then echo 0; fi; }
gh() {
  local kind answer=''
  if [[ "$1" == workflow ]]; then : > started; return 0; fi
  case "$2" in
    list) kind=issues answer='[]' ;;
    */ci.yml/runs*) kind=ci answer=11 ;;
    */cli-compat.yml/runs*) kind=check answer=22 ;;
    */runs/11/jobs) kind=ci-jobs answer="$CI" ;;
    */runs/22) kind=run answer="$RUN_STATE" ;;
    */runs/22/jobs*) kind=published answer=success ;;
    */runs/22/artifacts) kind=artifacts answer=cli-compat-2.0.0 ;;
    *) kind=other ;;
  esac
  if [[ -n "$DOWN" || ! -e "$kind" ]]; then
    : > "$kind"
    if [[ "$1" == api ]]; then echo '{"message":"Server Error","status":"502"}'; fi
    return 1
  fi
  echo "$answer"
}
"#;
        let step = steps(text).into_iter().find(|s| s.contains(step)).expect("the step");
        let run_state = if step.contains("ci_ok") { "ok" } else { "success" };
        // compat-autofix.yml names bash as its shell, which adds pipefail; cli-compat.yml does not.
        let pipefail = if text == autofix() { "set -o pipefail\n" } else { "" };
        let file = dir.join("step.sh");
        std::fs::write(&file, stand_ins.to_owned() + pipefail + &script(step) + "\n").unwrap();
        let out = Command::new(git_bash())
            .arg("step.sh")
            .current_dir(&dir)
            .env("GITHUB_OUTPUT", "output")
            .env("GITHUB_REPOSITORY", "o/claude-switch")
            .env("GITHUB_RUN_ID", "5")
            .env("BRANCH", "compat/x-1")
            .env("SHA", "0123abc")
            .env("VERSION", "2.0.0")
            .env("TITLE", "x")
            .env("CI", ci)
            .env("RUN_STATE", run_state)
            .env("DOWN", if down { "1" } else { "" })
            .output()
            .expect("bash runs the step");
        let written = std::fs::read_to_string(dir.join("output")).unwrap_or_default();
        let started = dir.join("started").exists();
        let _ = std::fs::remove_dir_all(&dir);
        (out.status.success(), written, started)
    }

    /// gh prints the text of an error where the answer would be: it is no pass and no run's number.
    #[test]
    fn a_failed_request_is_never_an_answer() {
        let text = autofix();
        let wait = "ci_ok=''";
        assert_eq!(with_failing_requests(&text, wait, "ok", false), (true, "recheck=22\n".to_owned(), false));
        let (passed, written, _) = with_failing_requests(&text, wait, "failed", false);
        assert!(!passed && written.is_empty(), "{written}");
        // Text that is neither word does not pass either: the wait goes on.
        assert!(!with_failing_requests(&text, wait, "odd", false).0);
        assert!(!with_failing_requests(&text, wait, "ok", true).0);
        // The check after the merge is waited for through failed requests.
        assert!(with_failing_requests(&text, "name: Start the whole check and wait", "", false).0);
        // An issue that cannot be read does not keep a version from being tried.
        for down in [false, true] {
            let (passed, _, started) =
                with_failing_requests(&workflow(), "name: Start compat-autofix.yml for this run", "", down);
            assert!(passed && started, "down: {down}");
        }
    }
    #[test]
    fn the_stamp_is_a_date_and_a_time() {
        let stamp = stamp();
        assert_eq!((stamp.len(), stamp.as_bytes()[8]), (15, b'-'));
        assert!(stamp.starts_with("20"));
    }
}
