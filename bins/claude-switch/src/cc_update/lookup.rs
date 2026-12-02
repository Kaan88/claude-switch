//! The lookup at the start, on a worker: the versions the check passed (from the base address,
//! or the answer remembered from a start less than three hours ago) and the installed version
//! (`claude --version`, or the one remembered for the same program file), side by side.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdshared_app::update::Version;

use super::list::{self, Remembered, Stamp};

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
    /// The `claude` the tabs start (`None`: not found on the PATH).
    pub program: Option<PathBuf>,
    pub fetch: Fetch,
    pub now_ms: u64,
    /// The lookup's limit (5 s); the version has its own.
    pub limit: Duration,
}

#[derive(Debug)]
pub struct Answer {
    /// The passed versions, or why they could not be read.
    pub passed: Result<Vec<Version>, String>,
    /// True when they were read from the address now (false: remembered).
    pub looked_up: bool,
    /// The installed version, or why it could not be read.
    pub installed: Result<Version, String>,
    /// The passed versions known at all, also from an answer too old to act on (for the tabs'
    /// version warning when the lookup failed).
    pub known: Vec<Version>,
    pub checked_ms: Option<u64>,
}

/// Runs the lookup; `listed` is called once the passed versions are known, before the version
/// may still be read.
pub fn run(ask: &Ask, listed: impl FnOnce()) -> Answer {
    let remembered = ask.remembered.as_deref().and_then(Remembered::read).unwrap_or_default();
    let stamp = ask.program.as_deref().and_then(Stamp::of);
    let known_version = stamp.as_ref().and_then(|s| remembered.installed_for(s)).cloned();
    std::thread::scope(|scope| {
        let reading = match (&known_version, &ask.program) {
            (Some(_), _) => None,
            (None, Some(program)) => Some(scope.spawn(move || read_version(program, VERSION_LIMIT))),
            (None, None) => None,
        };
        let remembered_list = remembered.fresh(&ask.base, ask.now_ms).map(<[Version]>::to_vec);
        let (mut passed, mut looked_up) = match &remembered_list {
            Some(passed) => (Ok(passed.clone()), false),
            None => (look_up(ask), true),
        };
        let mut listed = Some(listed);
        if looked_up && let Some(listed) = listed.take() {
            listed();
        }
        let installed = match (known_version, reading) {
            (Some(v), _) => Ok(v),
            (None, Some(handle)) => handle.join().unwrap_or_else(|_| Err("reading it failed".into())),
            (None, None) => Err("no claude.exe was found on the PATH".into()),
        };
        // A remembered list is enough to know there is nothing to do, never to install: a version
        // may have been withdrawn since. Before an install the address is asked again, and only
        // what it lists now counts; when it cannot be asked, nothing is installed.
        if let (Some(cached), Ok(v)) = (&remembered_list, &installed)
            && list::to_install(cached, v).is_some()
        {
            passed = look_up(ask).map_err(|why| format!("the remembered list could not be confirmed: {why}"));
            looked_up = true;
        }
        if let Some(listed) = listed.take() {
            listed();
        }
        let mut next = remembered.clone();
        if let (true, Ok(passed)) = (looked_up, &passed) {
            (next.base, next.checked_ms, next.passed) = (ask.base.clone(), ask.now_ms, passed.clone());
        }
        if let (Ok(v), Some(stamp)) = (&installed, stamp) {
            next.installed = Some((v.clone(), stamp));
        }
        if next != remembered
            && let Some(file) = &ask.remembered
        {
            let _ = next.write(file);
        }
        let known = match &passed {
            Ok(p) => p.clone(),
            Err(_) => next.passed.clone(),
        };
        let checked_ms = (!next.passed.is_empty()).then_some(next.checked_ms);
        Answer { passed, looked_up, installed, known, checked_ms }
    })
}

/// The list from the base address: GET for an https address, a read for a folder.
fn look_up(ask: &Ask) -> Result<Vec<Version>, String> {
    let at = claude_switch_core::config::file_at(&ask.base, list::FILE);
    let bytes = if claude_switch_core::config::is_address(&ask.base) {
        (ask.fetch)(&at, ask.limit).map_err(|why| {
            if why.contains("Timeout") || why.contains("timed out") {
                "the update address did not answer in time".to_owned()
            } else {
                format!("the update address could not be read ({why})")
            }
        })?
    } else {
        claude_switch_core::read_bounded(Path::new(&at), list::MAX_BYTES)
            .map_err(|e| format!("{} could not be read ({e})", list::FILE))?
    };
    list::parse(&bytes)
}

/// `program --version`, ended after `limit`.
pub fn read_version(program: &Path, limit: Duration) -> Result<Version, String> {
    let mut command = Command::new(program);
    command.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    no_window(&mut command);
    let mut child = command.spawn().map_err(|e| format!("claude --version could not start ({e})"))?;
    let until = Instant::now() + limit;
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
    if let Some(mut stdout) = child.stdout.take() {
        use std::io::Read as _;
        let _ = (&mut stdout).take(64 * 1024).read_to_string(&mut out);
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
