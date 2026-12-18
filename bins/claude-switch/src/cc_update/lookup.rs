//! The lookup at the start, on a worker: the versions the check passed (from the base address,
//! or the answer remembered from a start less than three hours ago) and the installed version
//! (`claude --version`, or the one remembered for the same program file), side by side.
//!
//! It changes nothing of Claude Code: it reads, and writes only Switch's own remembered answer
//! (and not even that once the window has given up on it, [`Ask::cancel`]).

/// The lookup's answer when no Claude Code program was found anywhere.
pub const NOT_FOUND: &str = if cfg!(windows) { "no claude.exe was found" } else { "no claude program was found" };

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mdshared_app::update::Version;

use super::install::Running;
use super::list::{self, List, Remembered, Stamp};

/// One GET of an address within a time, the body or a short reason. Injected for tests.
pub type Fetch = Arc<dyn Fn(&str, Duration) -> Result<Vec<u8>, String> + Send + Sync>;

/// The user agent of the one request: the program's name and nothing about the user.
const AGENT: &str = "claude-switch";
/// How long `claude --version` may take before it is ended.
pub const VERSION_LIMIT: Duration = Duration::from_secs(15);

/// The production transport: the toolkit's updater GET (https only, no cookies, credentials or
/// referrer, redirects followed by hand and never down to http, only a 200 counts).
pub fn fetch() -> Fetch {
    Arc::new(|url, limit| mdshared_fetch::fetch_file(AGENT, url, list::MAX_BYTES, limit))
}

pub struct Ask {
    pub base: String,
    /// The remembered answer's file (`None`: nothing is remembered, the tests' default).
    pub remembered: Option<PathBuf>,
    /// The `claude.exe` first on the PATH (`None`: none is).
    pub program: Option<PathBuf>,
    /// Switch's private release store: snapshot and path checks run on this worker, never the
    /// window thread.
    pub own: Option<super::own::Own>,
    /// A private release must still report the version recorded at publication.
    pub own_version: Option<Version>,
    /// The native install's program (`~/.local/bin/claude.exe`) and the versions its installer
    /// keeps (`~/.local/share/claude/versions`); `None` in tests that do not need them.
    pub native: Option<PathBuf>,
    pub versions: Option<PathBuf>,
    pub fetch: Fetch,
    /// The running native Claude Code processes, looked at only when an install is due.
    pub running: Running,
    pub now_ms: u64,
    /// The lookup's limit (5 s), each time the address is asked.
    pub limit: Duration,
    /// `--version`'s own limit.
    pub version_limit: Duration,
    /// Set by the window when it has given up waiting: from then on nothing is written.
    pub cancel: Arc<AtomicBool>,
    /// An install may follow (the start-up update on). False with it off: the list and the
    /// version are only read, a remembered list is not asked again for an install, and no running
    /// Claude Code is looked for.
    pub install: bool,
}

/// The native program is missing: what can be put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    pub native: PathBuf,
    pub versions: PathBuf,
    /// The newest version kept in the versions folder that the list read now names as passed
    /// (or, only when it could not be read, the remembered list from the same address); `None`:
    /// none, only reinstalling helps.
    pub offer: Option<Version>,
}

#[derive(Debug)]
pub struct Answer {
    /// The configured base when this lookup started.
    pub base: String,
    /// The passed versions, or why they could not be read.
    pub passed: Result<Vec<Version>, String>,
    /// True when they were read from the address now (false: remembered).
    pub looked_up: bool,
    /// The installed version, or why it could not be read.
    pub installed: Result<Version, String>,
    /// The private-copy check did not complete. The next launch may verify the same file again.
    pub hash_timed_out: bool,
    /// The program the version was read from, and the one an install goes to: the one first on
    /// the PATH, or the native one when none is on the PATH.
    pub program: Option<PathBuf>,
    /// The program's file as its version was read (an install refuses a changed one).
    pub stamp: Option<Stamp>,
    /// The passed versions known at all, also from an answer too old to act on (for the tabs'
    /// version warning when the lookup failed).
    pub known: List,
    pub checked_ms: Option<u64>,
    /// The `claude.exe` first on the PATH, when it is not the native install's: Switch does not
    /// update it.
    pub not_native: Option<PathBuf>,
    /// Say so: it was not said for this program before.
    pub tell_not_native: bool,
    /// The native program is missing (`~/.local/bin` holds no `claude.exe`, none is on the PATH,
    /// the versions folder is there).
    pub missing: Option<Missing>,
    /// The program is there but its version could not be read: why, and whether to say so (it
    /// was not said for this very file before). Nothing is changed for it.
    pub unreadable: Option<(String, bool)>,
    /// Native Claude Code processes running when an install was due (empty: none, or none due).
    pub busy: Vec<String>,
    /// The window gave up before the lookup ended: this answer is not acted on.
    pub cancelled: bool,
    /// Snapshot of Switch's private release store read on the lookup worker (`None` for system mode).
    pub private: Option<Result<super::own::Snapshot, String>>,
}

/// Runs the lookup; `listed` is called as soon as the passed versions are known (read from the
/// address, or remembered), so the lookup's limit covers only the lookup.
pub fn run(ask: &Ask, listed: impl FnOnce()) -> Answer {
    let cancelled = || ask.cancel.load(Ordering::Relaxed);
    let remembered = ask.remembered.as_deref().and_then(Remembered::read).unwrap_or_default();
    let private = ask.own.as_ref().map(|own| own.snapshot().map_err(|e| e.to_string()));
    let selected = private.as_ref().and_then(|s| s.as_ref().ok()).and_then(|s| s.current.as_ref());
    let own_version = ask.own_version.clone().or_else(|| selected.map(|release| release.version.clone()));
    let private_program = ask.own.as_ref().zip(selected).and_then(|(own, release)| own.checked_path(release).ok());
    let native_there = ask.native.as_deref().is_some_and(Path::is_file);
    // The program whose version counts: the one first on the PATH, or, when `~/.local/bin` is
    // not on the PATH, the native one read directly.
    let program = if ask.own.is_some() {
        private_program
    } else {
        ask.program.clone().or_else(|| ask.native.clone().filter(|_| native_there))
    };
    let not_native = match (&ask.program, &ask.native) {
        (Some(p), Some(native)) if !super::install::same_file(p, native) => Some(p.clone()),
        _ => None,
    };
    let stamp = program.as_deref().and_then(Stamp::of);
    let known_version =
        stamp.as_ref().filter(|_| own_version.is_none()).and_then(|s| remembered.installed_for(s)).cloned();
    std::thread::scope(|scope| {
        let reading = match (&known_version, program.clone()) {
            (None, Some(program)) => Some(scope.spawn(move || match &own_version {
                Some(expected) => super::own::verify_version(&program, expected, ask.version_limit),
                None => read_version(&program, ask.version_limit).map_err(Into::into),
            })),
            _ => None,
        };
        let remembered_list = remembered.fresh(&ask.base, ask.now_ms).map(<[Version]>::to_vec);
        // The list read now, or why it could not be: asked unless an answer of the last three
        // hours says there is nothing to do.
        let mut read: Option<Result<List, Failed>> = remembered_list.is_none().then(|| look_up(ask));
        // Known now, read or remembered: the lookup's limit ends here.
        listed();
        let installed = match (known_version, reading) {
            (Some(v), _) => Ok(v),
            (None, Some(handle)) => handle.join().unwrap_or_else(|_| Err("reading it failed".to_owned().into())),
            (None, None) => Err(NOT_FOUND.to_owned().into()),
        };
        let hash_timed_out = matches!(installed, Err(super::own::ProbeError::HashTimeout));
        let installed = installed.map_err(|e| e.to_string());
        // Missing: none on the PATH, none in ~/.local/bin, but the native install's versions
        // folder is there. The offer must come from a list read now: a version may have been
        // withdrawn.
        let missing_here = match (&ask.program, &ask.native, &ask.versions) {
            (None, Some(native), Some(versions)) if !native_there && versions.is_dir() => {
                Some((native.clone(), versions.clone()))
            }
            _ => None,
        };
        if missing_here.is_some() && read.is_none() && !cancelled() {
            read = Some(look_up(ask));
        }
        // A remembered list is enough to know there is nothing to do, never to install: before an
        // install the address is asked again, and only what it lists now counts.
        let mut confirming = false;
        if let (None, Some(cached), Ok(v), None) = (&read, &remembered_list, &installed, &not_native)
            && ask.install
            && list::to_install(cached, v).is_some()
            && !cancelled()
        {
            read = Some(look_up(ask));
            confirming = true;
        }
        // Withdrawn anywhere Switch has read from this address: never counted again.
        let mut gone: Vec<Version> = remembered.withdrawn_from(&ask.base).to_vec();
        if let Some(Ok(list)) = &read {
            gone.extend(list.withdrawn.iter().cloned());
        }
        let counting =
            |versions: &[Version]| versions.iter().filter(|v| !gone.contains(v)).cloned().collect::<Vec<_>>();
        let passed: Result<Vec<Version>, String> = match &read {
            Some(Ok(list)) => Ok(counting(&list.passed)),
            Some(Err(why)) if confirming => Err(format!("the remembered list could not be confirmed: {why}")),
            Some(Err(why)) => Err(why.to_string()),
            None => Ok(counting(remembered_list.as_deref().unwrap_or_default())),
        };
        let looked_up = matches!(read, Some(Ok(_)));
        let missing = missing_here.map(|(native, versions)| {
            // The remembered list only when the address could not be reached, and only its own.
            let from = match &read {
                Some(Ok(list)) => list.passed.clone(),
                Some(Err(Failed::Transport(_))) if remembered.base == ask.base => remembered.passed.clone(),
                _ => Vec::new(),
            };
            let offer = counting(&from).into_iter().filter(|v| versions.join(v.to_string()).is_file()).max();
            Missing { native, versions, offer }
        });
        let unreadable_why = match (&installed, &program) {
            (Err(why), Some(_)) => Some(why.clone()),
            _ => None,
        };
        let stamp_text = stamp.as_ref().map(Stamp::key);
        let unreadable = unreadable_why.map(|why| (why, stamp_text.is_some() && remembered.unreadable != stamp_text));
        let due = match (&passed, &installed, &not_native) {
            (Ok(passed), Ok(v), None) if ask.install => list::to_install(passed, v).is_some(),
            _ => false,
        };
        let busy = if due && !cancelled() { (ask.running)() } else { Vec::new() };
        let mut next = remembered.clone();
        if let Some(Ok(list)) = &read {
            next.took(&ask.base, ask.now_ms, list);
        }
        if let (Ok(v), Some(stamp)) = (&installed, &stamp) {
            next.installed = Some((v.clone(), stamp.clone()));
        }
        if !hash_timed_out {
            next.unreadable = if installed.is_err() { stamp_text } else { None };
        }
        let shown = not_native.as_ref().map(|p| p.display().to_string());
        let tell_not_native = shown.is_some() && remembered.not_native != shown;
        next.not_native = shown;
        let cancelled = cancelled();
        // Another window may have recorded a withdrawal or said a version was not checked since
        // this lookup read the file: merge those monotonically under the file lock before writing.
        if !cancelled && let Some(file) = &ask.remembered {
            if next != remembered {
                let _ = next.write_merged(file);
            } else if let Some(now) = Remembered::read(file) {
                next.merge_monotonic(&now);
            }
        }
        let known = next.known_for(&ask.base);
        let checked_ms = (!next.base.is_empty()).then_some(next.checked_ms);
        Answer {
            base: ask.base.clone(),
            passed,
            looked_up,
            installed,
            hash_timed_out,
            program,
            stamp,
            known,
            checked_ms,
            not_native,
            tell_not_native,
            missing,
            unreadable,
            busy,
            cancelled,
            private,
        }
    })
}

/// Why the list could not be read: the address could not be reached (then a remembered list of
/// the same address may stand in for an offer), or it gave something that is not a list.
#[derive(Debug)]
pub enum Failed {
    Transport(String),
    Refused(String),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Transport(why) | Failed::Refused(why) => f.write_str(why),
        }
    }
}

/// The list from the base address: GET for an https address, a read for a folder.
fn look_up(ask: &Ask) -> Result<List, Failed> {
    read_list(&ask.base, &ask.fetch, ask.limit)
}

/// The list at `base`, read now.
pub fn read_list(base: &str, fetch: &Fetch, limit: Duration) -> Result<List, Failed> {
    list::parse(&read_bytes(base, fetch, limit)?).map_err(Failed::Refused)
}

fn read_bytes(base: &str, fetch: &Fetch, limit: Duration) -> Result<Vec<u8>, Failed> {
    let at = claude_switch_core::config::file_at(base, list::FILE);
    let bytes = if claude_switch_core::config::is_address(base) {
        fetch(&at, limit).map_err(|why| {
            Failed::Transport(if why.contains("Timeout") || why.contains("timed out") {
                "the update address did not answer in time".to_owned()
            } else {
                format!("the update address could not be read ({why})")
            })
        })?
    } else {
        claude_switch_core::read_bounded(Path::new(&at), list::MAX_BYTES)
            .map_err(|e| Failed::Transport(format!("{} could not be read ({e})", list::FILE)))?
    };
    Ok(bytes)
}

/// An install or put-back always reads the address again. Remember withdrawals seen on
/// this read too, in case an older list is served at a later start.
pub fn counting(
    base: String,
    fetch: Fetch,
    remembered: Option<PathBuf>,
    withdrawn: Vec<Version>,
    checked: std::sync::mpsc::Sender<List>,
    target: Option<super::workers::Target>,
) -> super::install::Counting {
    Arc::new(move || {
        let bytes = read_bytes(&base, &fetch, super::LOOKUP_LIMIT).map_err(|why| why.to_string())?;
        let mut list = list::parse(&bytes)?;
        list.withdrawn.extend_from_slice(&withdrawn);
        let seen = if let Some(file) = &remembered {
            Remembered::update_locked(file, |seen| {
                seen.took(&base, claude_switch_core::usage::now_ms(), &list);
                true
            })
            .unwrap_or_else(|_| {
                let mut seen = Remembered::read(file).unwrap_or_default();
                seen.took(&base, claude_switch_core::usage::now_ms(), &list);
                seen
            })
        } else {
            let mut seen = Remembered::default();
            seen.took(&base, claude_switch_core::usage::now_ms(), &list);
            seen
        };
        let _ = checked.send(List { passed: seen.passed.clone(), withdrawn: seen.withdrawn });
        if let Some(target) = &target
            && seen.passed.iter().any(|v| v.to_string() == target.version)
        {
            target.check(&bytes).map_err(super::install::Refused::Workers)?;
        }
        Ok(seen.passed)
    })
}

/// Starts a program that may have been written a moment ago. On Unix, a process another thread
/// forks while the file is still open for writing holds that handle until it execs, and starting
/// the file then fails with "text file busy" (ETXTBSY): that clears within moments, so it is tried
/// again a few times.
fn spawn_written(command: &mut Command) -> std::io::Result<std::process::Child> {
    const ETXTBSY: i32 = 26;
    let mut tries = 0;
    loop {
        match command.spawn() {
            Err(e) if cfg!(unix) && e.raw_os_error() == Some(ETXTBSY) && tries < 10 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            other => return other,
        }
    }
}

/// `program --version`, ended after `limit`.
pub fn read_version(program: &Path, limit: Duration) -> Result<Version, String> {
    let mut command = Command::new(program);
    version_command(&mut command, limit)
}

pub fn read_own_version(program: &Path, exec_path: Option<&Path>, limit: Duration) -> Result<Version, String> {
    let dir = program.parent().ok_or("Switch's Claude Code has no release folder")?;
    let mut command = Command::new(exec_path.unwrap_or(program));
    #[cfg(unix)]
    if exec_path.is_some() {
        std::os::unix::process::CommandExt::arg0(&mut command, program);
    }
    command.env_clear().current_dir(dir);
    if cfg!(windows) {
        for key in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    }
    for key in ["HOME", "USERPROFILE", "CLAUDE_CONFIG_DIR", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR", "PATH"]
    {
        command.env(key, dir);
    }
    command.env(super::own::NO_SELF_UPDATE.0, super::own::NO_SELF_UPDATE.1);
    version_command(&mut command, limit)
}

fn version_command(command: &mut Command, limit: Duration) -> Result<Version, String> {
    command.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    no_window(command);
    let mut child = spawn_written(command).map_err(|e| format!("claude --version could not start ({e})"))?;
    let until = Instant::now() + limit;
    // Read on a thread of its own, its lines handed over as they come: after the program has
    // ended, the pipe may stay open for as long as another process holds its other end (one
    // started at the same moment elsewhere in Switch can inherit it), so it is not read to its end.
    let (lines, said) = std::sync::mpsc::channel::<String>();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok).take(64) {
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("claude --version did not answer".into());
            }
        }
    };
    let mut out = String::new();
    while let Ok(line) = said.recv_timeout(Duration::from_millis(500)) {
        if !line.trim().is_empty() {
            out = line;
            break;
        }
    }
    if !status.success() {
        return Err(format!("claude --version ended with {status}"));
    }
    list::version_of(&out).ok_or_else(|| "claude --version printed no version".into())
}

/// A console program started without a console window of its own.
pub(super) fn no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}
