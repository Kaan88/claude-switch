//! Switch's private Claude Code. Only a verified release selected by active.json can run.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mdshared_app::update::Version;
use serde_json::{Value, json};

use super::lookup;

pub const NO_SELF_UPDATE: (&str, &str) = ("DISABLE_AUTOUPDATER", "1");
pub const REINSTALL: &str =
    "To reinstall Switch's copy, enable the Claude Code startup update in Settings and restart Switch.";
pub const UNSUPPORTED: &str = "Switch's own Claude Code is unavailable on this platform.";
const RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";
const MAX_MANIFEST: usize = 64 * 1024;
const MAX_SIGNATURE: usize = 4096;
const MANIFEST: &str = "manifest.json";
const SIGNATURE: &str = "manifest.json.sig";
const MAX_BINARY: u64 = 1024 * 1024 * 1024;
/// The proof and executable may be on a slow disk. Leave the version probe its own allowance.
pub(super) const HASH_LIMIT: Duration = Duration::from_secs(60);
pub(super) const HASH_TIMEOUT: &str =
    "Switch could not verify its Claude Code SHA-256 within the time limit. Try launching Claude Code again.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProbeError {
    HashTimeout,
    Failed(String),
}

impl From<String> for ProbeError {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::HashTimeout => HASH_TIMEOUT,
            Self::Failed(why) => why,
        })
    }
}

#[cfg(not(test))]
const PROGRAM: &str = super::install::PROGRAM;
#[cfg(test)]
const PROGRAM: &str = if cfg!(windows) { "claude.cmd" } else { "claude" };

pub type Download = Arc<dyn Fn(&Version, &Path, &dyn Fn() -> bool) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Own {
    pub home: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Release {
    folder: String,
    pub version: Version,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    bytes: Option<Vec<u8>>,
    pub current: Option<Release>,
    previous: Option<Release>,
}

/// Known compatibility list context used to refuse withdrawn previous releases offline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckedContext {
    pub base: String,
    pub remembered: Option<PathBuf>,
    pub withdrawn: Vec<Version>,
}

impl Own {
    pub fn at(roots: &claude_switch_core::Roots) -> Self {
        Self { home: roots.config_file().with_file_name("claude-code") }
    }

    pub fn versions(&self) -> PathBuf {
        self.home.join("versions")
    }

    fn active(&self) -> PathBuf {
        self.home.join("active.json")
    }

    pub fn program(&self, release: &Release) -> PathBuf {
        self.versions().join(&release.folder).join(PROGRAM)
    }

    pub fn snapshot(&self) -> io::Result<Snapshot> {
        match local_dir(&self.home, false) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
            Err(e) => return Err(e),
        }
        let active = self.active();
        match fs::symlink_metadata(&active) {
            Ok(meta) if meta.is_file() && !is_link(&meta) => {}
            Ok(_) => return Err(io::Error::other("expected a local active release record")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
            Err(e) => return Err(e),
        }
        let bytes = match claude_switch_core::read_bounded(&active, MAX_MANIFEST) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
            Err(e) => return Err(e),
        };
        let doc = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
        let current = Release::parse(&doc["current"]);
        let previous = Release::parse(&doc["previous"])
            .filter(|prev| current.as_ref().is_none_or(|cur| cur.folder != prev.folder));
        Ok(Snapshot { bytes: Some(bytes), current, previous })
    }

    pub fn stage(&self) -> io::Result<tempfile::TempDir> {
        if let Some(parent) = self.home.parent() {
            fs::create_dir_all(parent)?;
        }
        local_dir(&self.home, true)?;
        let versions = self.versions();
        local_dir(&versions, true)?;
        tempfile::Builder::new().prefix("release-").tempdir_in(versions)
    }

    pub fn install_lock(&self) -> Result<impl Drop + use<>, String> {
        if let Some(parent) = self.home.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        local_dir(&self.home, true).map_err(|e| e.to_string())?;
        claude_switch_core::lock_app_file(&self.home.join("install")).map_err(|e| e.to_string())
    }

    pub fn cleanup_at_start(&self) {
        if local_dir(&self.versions(), false).is_ok()
            && let Ok(_lock) = self.install_lock()
        {
            self.cleanup(super::install::processes(super::install::PROGRAM));
        }
    }

    /// Called with the install lock held. An unreadable process list or active record is
    /// reason to keep the files. A failed removal can be retried at the next startup.
    pub fn cleanup(&self, running: Option<Vec<(u32, Option<PathBuf>)>>) {
        let Some(running) = running.and_then(|pids| {
            pids.into_iter()
                .map(|(_, image)| image.map(|path| fs::canonicalize(&path).unwrap_or(path)))
                .collect::<Option<Vec<_>>>()
        }) else {
            return;
        };
        let Ok(snapshot) = self.snapshot() else { return };
        if snapshot.bytes.is_some() && snapshot.current.is_none() {
            return;
        }
        let versions = self.versions();
        if local_dir(&versions, false).is_err() {
            return;
        }
        let Ok(entries) = fs::read_dir(&versions) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_str().is_some_and(release_folder)
                || [&snapshot.current, &snapshot.previous].into_iter().flatten().any(|r| name == r.folder.as_str())
            {
                continue;
            }
            let dir = entry.path();
            if local_dir(&dir, false).is_ok()
                && let Ok(canonical) = fs::canonicalize(&dir)
                && !running.iter().any(|image| image.starts_with(&canonical))
            {
                let _ = fs::remove_dir_all(&dir);
            }
        }
    }

    pub fn staged_program(stage: &tempfile::TempDir) -> PathBuf {
        stage.path().join(PROGRAM)
    }

    pub fn publish(
        &self,
        before: &Snapshot,
        good_current: bool,
        stage: tempfile::TempDir,
        version: &Version,
    ) -> Result<(), String> {
        let folder = stage.path().file_name().and_then(|name| name.to_str()).ok_or("invalid release folder")?;
        let previous = if good_current { before.current.as_ref() } else { before.previous.as_ref() };
        let next = json!({
            "current": {"folder": folder, "version": version.to_string()},
            "previous": previous.map(|r| json!({"folder": r.folder, "version": r.version.to_string()})),
        });
        // The rename is the only publication step. On failure the stage is dropped and the
        // descriptor still names the same current and previous releases.
        claude_switch_core::replace_if_unchanged(&self.active(), before.bytes.as_deref(), next.to_string().as_bytes())
            .map_err(|e| format!("Switch's copy could not be activated ({e})"))?;
        let _ = stage.keep();
        clear_selections_for(&self.home);
        Ok(())
    }

    pub fn checked_path(&self, release: &Release) -> Result<PathBuf, String> {
        let program = self.program(release);
        for dir in [&self.home, &self.versions(), program.parent().expect("release directory")] {
            local_dir(dir, false).map_err(|e| format!("Switch's Claude Code folder could not be opened ({e})"))?;
        }
        Ok(program)
    }

    fn is_withdrawn(&self, version: &Version, checked: &CheckedContext) -> bool {
        if checked.withdrawn.contains(version) {
            return true;
        }
        let default_path = self.home.with_file_name("claude-code-ok.json");
        let path = checked.remembered.as_deref().unwrap_or(&default_path);
        let Some(remembered) = super::list::Remembered::read(path) else {
            return false;
        };
        if checked.base.is_empty() {
            remembered.withdrawn.contains(version)
        } else {
            remembered.withdrawn_from(&checked.base).contains(version)
        }
    }

    fn try_release_blocking(
        &self,
        release: &Release,
        batch_timeouts: Option<&std::collections::HashSet<PathBuf>>,
    ) -> Result<PathBuf, ResolveError> {
        let program = self.checked_path(release).map_err(ResolveError::Failed)?;
        if batch_timeouts.is_some_and(|paths| paths.contains(&program)) {
            return Err(ResolveError::Timeout(program));
        }
        let (stamp, probe, new) = probe_for(&program).map_err(ResolveError::Failed)?;
        if new {
            probe.run(&stamp, &release.version, lookup::VERSION_LIMIT);
        } else {
            probe.wait_for_result();
        }
        let actual = probe.result.get().expect("completed probe");
        require_version(actual, &release.version).map_err(|error| match error {
            ProbeError::HashTimeout => ResolveError::Timeout(program.clone()),
            ProbeError::Failed(why) => ResolveError::Failed(why),
        })?;
        Ok(program)
    }

    /// Selects and verifies Switch's private release on a worker thread. When the active release
    /// is missing or broken, falls back to a verified, non-withdrawn previous release.
    fn resolve_blocking(
        &self,
        checked: &CheckedContext,
        batch_timeouts: Option<&std::collections::HashSet<PathBuf>>,
    ) -> Result<PathBuf, ResolveError> {
        let snapshot =
            self.snapshot().map_err(|e| ResolveError::Failed(format!("Switch's copy could not be read ({e})")))?;
        let current_error = match &snapshot.current {
            Some(release) => match self.try_release_blocking(release, batch_timeouts) {
                Ok(program) => return Ok(program),
                Err(ResolveError::Timeout(program)) => return Err(ResolveError::Timeout(program)),
                Err(ResolveError::Failed(why)) => why,
            },
            None => "Switch's checked Claude Code is missing".to_owned(),
        };
        if let Some(previous) = &snapshot.previous {
            if self.is_withdrawn(&previous.version, checked) {
                return Err(ResolveError::Failed(format!(
                    "{current_error}; previous release {} was withdrawn",
                    previous.version
                )));
            }
            match self.try_release_blocking(previous, batch_timeouts) {
                Ok(program) => return Ok(program),
                Err(ResolveError::Timeout(program)) => return Err(ResolveError::Timeout(program)),
                Err(ResolveError::Failed(_)) => {}
            }
        }
        Err(ResolveError::Failed(current_error))
    }

    fn launch_program(
        &self,
        checked: &CheckedContext,
        wake: Option<Wake>,
        wait: bool,
        batch_timeouts: Option<&std::collections::HashSet<PathBuf>>,
    ) -> io::Result<PathBuf> {
        let hint = |why| io::Error::other(format!("{why}. {REINSTALL}"));
        if wait {
            return match self.resolve_blocking(checked, batch_timeouts) {
                Ok(program) => Ok(program),
                Err(ResolveError::Timeout(program)) => Err(VerificationTimeout::error(&program)),
                Err(ResolveError::Failed(why)) => Err(hint(why)),
            };
        }
        if let Some(timed_out) = batch_timeouts.and_then(|paths| paths.iter().find(|path| owns_path(self, path))) {
            return Err(VerificationTimeout::error(timed_out));
        }
        let mut jobs = SELECTIONS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = jobs.iter().position(|job| job.home == self.home && job.checked == *checked) {
            let job = jobs[pos].clone();
            if let Some(result) = job.result.get() {
                jobs.remove(pos);
                return match result {
                    Ok(program) if batch_timeouts.is_some_and(|paths| paths.contains(program)) => {
                        Err(VerificationTimeout::error(program))
                    }
                    Ok(program) => Ok(program.clone()),
                    Err(ResolveError::Timeout(program)) => Err(VerificationTimeout::error(program)),
                    Err(ResolveError::Failed(why)) => Err(hint(why.clone())),
                };
            }
            if let Some(wake) = wake {
                *job.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
            }
            return Err(io::Error::new(io::ErrorKind::WouldBlock, VerificationPending(job)));
        }
        let job = Arc::new(SelectionJob {
            home: self.home.clone(),
            checked: checked.clone(),
            result: OnceLock::new(),
            wake: Mutex::new(wake),
            done_lock: Mutex::new(false),
            done_cv: Condvar::new(),
        });
        if jobs.len() >= 16 {
            jobs.pop_front();
        }
        jobs.push_back(job.clone());
        drop(jobs);

        let own = self.clone();
        let checked = checked.clone();
        let batch = batch_timeouts.cloned();
        let worker_job = job.clone();
        if let Err(e) = std::thread::Builder::new().name("claude-release-select".into()).spawn(move || {
            let result = own.resolve_blocking(&checked, batch.as_ref());
            worker_job.finish(result);
        }) {
            let why = format!("the version check could not start ({e})");
            job.finish(Err(ResolveError::Failed(why.clone())));
            clear_selections_for(&self.home);
            return Err(hint(why));
        }
        Err(io::Error::new(io::ErrorKind::WouldBlock, VerificationPending(job)))
    }
}

impl Release {
    fn parse(value: &Value) -> Option<Self> {
        let folder = value["folder"].as_str()?;
        if !release_folder(folder) {
            return None;
        }
        Some(Self { folder: folder.into(), version: value["version"].as_str()?.parse().ok()? })
    }
}

fn release_folder(folder: &str) -> bool {
    folder.strip_prefix("release-").is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn local_dir(path: &Path, create: bool) -> io::Result<()> {
    if create {
        match fs::create_dir(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() && !is_link(&meta) { Ok(()) } else { Err(io::Error::other("expected a local directory")) }
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

type Wake = Box<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ResolveError {
    Timeout(PathBuf),
    Failed(String),
}

struct SelectionJob {
    home: PathBuf,
    checked: CheckedContext,
    result: OnceLock<Result<PathBuf, ResolveError>>,
    wake: Mutex<Option<Wake>>,
    done_lock: Mutex<bool>,
    done_cv: Condvar,
}

impl SelectionJob {
    fn finish(&self, result: Result<PathBuf, ResolveError>) {
        let timed_out = matches!(result, Err(ResolveError::Timeout(_)));
        let _ = self.result.set(result);
        if timed_out {
            SELECTIONS.lock().unwrap_or_else(|e| e.into_inner()).retain(|job| !std::ptr::eq(Arc::as_ptr(job), self));
        }
        {
            let mut done = self.done_lock.lock().unwrap_or_else(|e| e.into_inner());
            *done = true;
            self.done_cv.notify_all();
        }
        let wake = self.wake.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(wake) = wake {
            wake();
        }
    }

    #[cfg(all(test, windows))]
    fn wait_done(&self, limit: Duration) {
        let mut done = self.done_lock.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + limit;
        while !*done {
            let Some(rem) = until.checked_duration_since(Instant::now()) else { break };
            let (guard, timeout) = self.done_cv.wait_timeout(done, rem).unwrap_or_else(|e| e.into_inner());
            done = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }
}

static SELECTIONS: Mutex<std::collections::VecDeque<Arc<SelectionJob>>> = Mutex::new(std::collections::VecDeque::new());

fn clear_selections_for(home: &Path) {
    SELECTIONS.lock().unwrap_or_else(|e| e.into_inner()).retain(|job| job.home != home);
}

#[derive(Clone)]
pub(crate) struct VerificationPending(Arc<SelectionJob>);

impl VerificationPending {
    pub(crate) fn finished(&self) -> bool {
        self.0.result.get().is_some()
    }

    pub(crate) fn timeout(&self) -> Option<&'static str> {
        matches!(self.0.result.get(), Some(Err(ResolveError::Timeout(_)))).then_some(HASH_TIMEOUT)
    }

    pub(crate) fn program(&self) -> Option<&Path> {
        match self.0.result.get() {
            Some(Ok(path)) | Some(Err(ResolveError::Timeout(path))) => Some(path.as_path()),
            _ => None,
        }
    }
}

impl std::fmt::Debug for VerificationPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VerificationPending")
    }
}

impl std::fmt::Display for VerificationPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Switch is checking its Claude Code. Try again when the check finishes.")
    }
}

impl std::error::Error for VerificationPending {}

#[derive(Debug)]
struct VerificationTimeout(PathBuf);

impl VerificationTimeout {
    fn error(program: &Path) -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, Self(program.to_owned()))
    }
}

impl std::fmt::Display for VerificationTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(HASH_TIMEOUT)
    }
}

impl std::error::Error for VerificationTimeout {}

pub(crate) fn timed_out_program(error: &io::Error) -> Option<&Path> {
    Some(&error.get_ref()?.downcast_ref::<VerificationTimeout>()?.0)
}

pub(crate) fn verification_pending(error: &io::Error) -> Option<VerificationPending> {
    error.get_ref()?.downcast_ref::<VerificationPending>().cloned()
}

#[derive(Clone, PartialEq, Eq)]
struct ProbeStamp {
    program: PathBuf,
    binary: FileStamp,
    manifest: FileStamp,
    signature: FileStamp,
}

impl ProbeStamp {
    fn read(program: &Path) -> Result<Self, String> {
        let binary = open_release_file(program)?;
        Self::from_pinned(program, &binary)
    }

    fn from_pinned(program: &Path, binary: &File) -> Result<Self, String> {
        let dir = program.parent().ok_or("Switch's Claude Code has no release folder")?;
        Ok(Self {
            program: program.into(),
            binary: FileStamp::read(binary)?,
            manifest: FileStamp::at(&dir.join(MANIFEST))?,
            signature: FileStamp::at(&dir.join(SIGNATURE))?,
        })
    }

    fn check(&self) -> Result<(), String> {
        if Self::read(&self.program)? != *self {
            return Err("Switch's Claude Code changed during verification".into());
        }
        Ok(())
    }
}

/// Removes a private Unix snapshot directory once the spawned process no longer needs it.
#[must_use]
pub(crate) struct SnapshotCleanup {
    #[cfg(unix)]
    dir: PathBuf,
    #[cfg(unix)]
    file: PathBuf,
}

#[cfg(unix)]
impl Drop for SnapshotCleanup {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700));
        let _ = fs::remove_file(&self.file);
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Keeps the verified private executable pinned from the final check through process creation.
/// On Windows this holds the executable open with `FILE_SHARE_READ` (denying writes, deletes and
/// renames) and locks the three release directories without `FILE_SHARE_DELETE`. On Linux this
/// holds an `O_NOFOLLOW | O_CLOEXEC` file descriptor and exposes `/proc/self/fd/<fd>` for ELF
/// binaries; on macOS (and any Unix path where `/proc/self/fd` cannot be executed) it creates a
/// verified, re-hashed, `0500` snapshot copy in a private `0700` directory.
#[must_use]
pub struct SpawnGuard {
    #[cfg(windows)]
    _dirs: Vec<File>,
    file: File,
    #[cfg(unix)]
    exec_path: Option<PathBuf>,
    #[cfg(unix)]
    snapshot: Option<SnapshotCleanup>,
}

impl SpawnGuard {
    /// Platform-pinned execution path on Unix (`/proc/self/fd/<fd>` for Linux ELF, or a verified
    /// private `0500` snapshot copy). `None` on Windows, where held handles pin the original path.
    pub fn exec_path(&self) -> Option<&Path> {
        #[cfg(unix)]
        {
            self.exec_path.as_deref()
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    pub(crate) fn into_snapshot_cleanup(self) -> Option<SnapshotCleanup> {
        #[cfg(unix)]
        {
            self.snapshot
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    #[cfg(unix)]
    fn ensure_snapshot(&mut self, program: &Path, checksum: &str, size: u64) -> Result<(), String> {
        use std::io::Seek as _;
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
        use std::sync::atomic::{AtomicU64, Ordering};

        if self.exec_path.is_some() {
            return Ok(());
        }
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let base = program
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|dir| local_dir(dir, false).is_ok())
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let stamp = claude_switch_core::usage::now_ms();
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!(".exec-{}-{stamp}-{serial}", std::process::id()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("Switch's Claude Code snapshot folder could not be created ({e})"))?;
        let file_path = dir.join(super::install::PROGRAM);
        let cleanup = SnapshotCleanup { dir: dir.clone(), file: file_path.clone() };
        self.file.rewind().map_err(|e| format!("Switch's Claude Code could not be read for snapshot ({e})"))?;
        {
            let mut out = File::options()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&file_path)
                .map_err(|e| format!("Switch's Claude Code snapshot could not be created ({e})"))?;
            verified_copy(&mut self.file, &mut out, size, checksum, &|| false)
                .map_err(|e| format!("Switch's Claude Code snapshot failed verification ({e})"))?;
            out.set_permissions(fs::Permissions::from_mode(0o500))
                .map_err(|e| format!("Switch's Claude Code snapshot permissions could not be locked ({e})"))?;
            out.sync_all().map_err(|e| format!("Switch's Claude Code snapshot could not be flushed ({e})"))?;
        }
        // Re-open the immutable snapshot without following links and re-hash it.
        let mut verify = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&file_path)
            .map_err(|e| format!("Switch's Claude Code snapshot could not be reopened ({e})"))?;
        let meta = verify.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || is_link(&meta) {
            return Err("Switch's Claude Code snapshot is not a regular file".into());
        }
        verified_copy(&mut verify, &mut io::sink(), size, checksum, &|| false)
            .map_err(|e| format!("Switch's Claude Code snapshot failed re-hash ({e})"))?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500))
            .map_err(|e| format!("Switch's Claude Code snapshot folder could not be locked ({e})"))?;
        self.exec_path = Some(file_path);
        self.snapshot = Some(cleanup);
        Ok(())
    }
}

#[cfg(windows)]
fn lock_release_dirs(program: &Path) -> Result<Vec<File>, String> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let release_dir = program.parent().ok_or("Switch's Claude Code has no release folder")?;
    let versions_dir = release_dir.parent().ok_or("Switch's Claude Code has no versions folder")?;
    let home_dir = versions_dir.parent().ok_or("Switch's Claude Code has no home folder")?;
    [home_dir, versions_dir, release_dir]
        .into_iter()
        .map(|dir| {
            let handle = File::options()
                .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                .open(dir)
                .map_err(|e| format!("Switch's Claude Code folder {} could not be locked ({e})", dir.display()))?;
            let meta = handle
                .metadata()
                .map_err(|e| format!("Switch's Claude Code folder {} could not be inspected ({e})", dir.display()))?;
            if !meta.is_dir() || is_link(&meta) {
                return Err(format!("Switch's Claude Code folder {} is not a local directory", dir.display()));
            }
            Ok(handle)
        })
        .collect()
}

fn pin_executable(path: &Path) -> Result<SpawnGuard, String> {
    #[cfg(windows)]
    let dirs = lock_release_dirs(path)?;
    let open = || -> io::Result<File> {
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
            options.share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let file = options.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || is_link(&meta) {
            return Err(io::Error::other("expected a regular release file"));
        }
        Ok(file)
    };
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut file = open()
        .map_err(|e| format!("Switch's Claude Code release file {} could not be pinned ({e})", path.display()))?;
    #[cfg(target_os = "linux")]
    let exec_path = {
        use std::io::Seek as _;
        use std::os::fd::AsRawFd as _;
        let mut magic = [0u8; 4];
        let is_elf = file.read_exact(&mut magic).is_ok() && magic == *b"\x7fELF";
        let _ = file.rewind();
        if is_elf {
            let fd_path = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
            fd_path.exists().then_some(fd_path)
        } else {
            None
        }
    };
    #[cfg(all(unix, not(target_os = "linux")))]
    let exec_path = None;
    Ok(SpawnGuard {
        #[cfg(windows)]
        _dirs: dirs,
        file,
        #[cfg(unix)]
        exec_path,
        #[cfg(unix)]
        snapshot: None,
    })
}

// A change time catches same-size edits whose modification time was reset. The core stamp
// additionally tracks file identity, so replacement by rename invalidates the cached result.
#[derive(Clone, PartialEq, Eq)]
struct FileStamp(claude_switch_core::sessions::Stamp, i128);

fn open_release_file(path: &Path) -> Result<File, String> {
    let open = || -> io::Result<File> {
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || is_link(&meta) {
            return Err(io::Error::other("expected a regular release file"));
        }
        Ok(file)
    };
    open().map_err(|e| format!("Switch's Claude Code release file {} could not be opened ({e})", path.display()))
}

impl FileStamp {
    fn at(path: &Path) -> Result<Self, String> {
        Self::read(&open_release_file(path)?)
    }

    fn read(file: &File) -> Result<Self, String> {
        let stamp = claude_switch_core::sessions::Stamp::of_file(file).ok_or("Could not read release file identity")?;
        #[cfg(windows)]
        let changed = {
            use std::os::windows::io::AsRawHandle as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
            };
            let mut info = FILE_BASIC_INFO::default();
            // SAFETY: file owns the handle and info is writable for the duration of the call.
            if unsafe {
                GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileBasicInfo,
                    (&mut info as *mut FILE_BASIC_INFO).cast(),
                    size_of::<FILE_BASIC_INFO>() as u32,
                )
            } == 0
            {
                return Err(format!("Could not read release file change time ({})", io::Error::last_os_error()));
            }
            i128::from(info.ChangeTime)
        };
        #[cfg(unix)]
        let changed = {
            use std::os::unix::fs::MetadataExt as _;
            let meta = file.metadata().map_err(|e| e.to_string())?;
            i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec())
        };
        #[cfg(not(any(unix, windows)))]
        let changed = 0;
        Ok(Self(stamp, changed))
    }
}

#[derive(Clone)]
struct VerifiedProbe {
    version: Version,
    #[cfg(unix)]
    checksum: String,
    #[cfg(unix)]
    size: u64,
}

#[derive(Default)]
struct Probe {
    result: OnceLock<Result<VerifiedProbe, ProbeError>>,
    done_lock: Mutex<(bool, usize)>,
    done_cv: Condvar,
}

impl Probe {
    fn finish(&self, value: Result<VerifiedProbe, ProbeError>) {
        let _ = self.result.set(value);
        let mut state = self.done_lock.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = true;
        self.done_cv.notify_all();
    }

    fn wait_for_result(&self) {
        if self.result.get().is_some() {
            return;
        }
        let mut state = self.done_lock.lock().unwrap_or_else(|e| e.into_inner());
        state.1 += 1;
        self.done_cv.notify_all();
        while !state.0 && self.result.get().is_none() {
            state = self.done_cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.1 -= 1;
    }

    #[cfg(all(test, windows))]
    fn wait_until_observed(&self, limit: Duration) {
        let mut state = self.done_lock.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + limit;
        while state.1 == 0 && !state.0 {
            let Some(rem) = until.checked_duration_since(Instant::now()) else { break };
            let (guard, timeout) = self.done_cv.wait_timeout(state, rem).unwrap_or_else(|e| e.into_inner());
            state = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }

    fn run(&self, stamp: &ProbeStamp, expected: &Version, limit: Duration) {
        if self.result.get().is_some() {
            return;
        }
        let outcome = (|| -> Result<VerifiedProbe, ProbeError> {
            let proof_stamp = stamp.clone();
            let expected_version = expected.clone();
            let (mut pinned, checksum, size) =
                hash_phase(HASH_LIMIT, move |until| verify_installed(&proof_stamp, &expected_version, until))?;
            #[cfg(unix)]
            {
                pinned.ensure_snapshot(&stamp.program, &checksum, size)?;
                if pinned.exec_path().is_none() {
                    return Err("Switch's Claude Code could not be pinned for execution".to_owned().into());
                }
            }
            #[cfg(not(unix))]
            let _ = (&mut pinned, &checksum, size);
            stamp.check()?;
            let version = lookup::read_own_version(&stamp.program, pinned.exec_path(), limit)?;
            drop(pinned);
            stamp.check()?;
            let verified = VerifiedProbe {
                version,
                #[cfg(unix)]
                checksum,
                #[cfg(unix)]
                size,
            };
            require_version(&Ok(verified.clone()), expected)?;
            Ok(verified)
        })();
        self.finish(outcome);
    }
}

static PROBES: Mutex<std::collections::VecDeque<(ProbeStamp, Arc<Probe>)>> =
    Mutex::new(std::collections::VecDeque::new());

fn probe_for(program: &Path) -> Result<(ProbeStamp, Arc<Probe>, bool), String> {
    let stamp = ProbeStamp::read(program)?;
    let mut probes = PROBES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, probe)) = probes
        .iter()
        .find(|(cached, probe)| *cached == stamp && !matches!(probe.result.get(), Some(Err(ProbeError::HashTimeout))))
    {
        return Ok((stamp, probe.clone(), false));
    }
    // A timeout completes that attempt for its waiters. The next request gets a fresh probe.
    let probe = Arc::new(Probe::default());
    probes.retain(|(cached, _)| cached.program != program);
    if probes.len() >= 16 {
        probes.pop_front();
    }
    probes.push_back((stamp.clone(), probe.clone()));
    Ok((stamp, probe, true))
}

fn require_version(actual: &Result<VerifiedProbe, ProbeError>, expected: &Version) -> Result<Version, ProbeError> {
    let actual = actual.as_ref().map_err(Clone::clone)?;
    if &actual.version != expected {
        return Err(format!("Switch's Claude Code reported {}, expected {expected}", actual.version).into());
    }
    Ok(actual.version.clone())
}

/// Blocking probe for lookup and installation workers. A subsequent launch reuses its result.
pub(super) fn verify_version(program: &Path, expected: &Version, limit: Duration) -> Result<Version, ProbeError> {
    let (stamp, probe, _) = probe_for(program)?;
    probe.run(&stamp, expected, limit);
    require_version(probe.result.get().expect("completed probe"), expected)
}

#[cfg(all(test, windows))]
fn wait_selection_jobs_for(program: &Path) {
    let Some(home) = program.parent().and_then(Path::parent).and_then(Path::parent) else { return };
    let jobs: Vec<_> =
        SELECTIONS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|job| job.home == home).cloned().collect();
    for job in jobs {
        job.wait_done(Duration::from_secs(5));
    }
}

#[cfg(all(test, windows))]
pub(crate) fn hold_version_probe_for_test(program: &Path, version: Version) -> impl FnOnce() + use<> {
    let (stamp, probe, new) = probe_for(program).unwrap();
    assert!(new);
    let program = program.to_owned();
    move || {
        probe.run(&stamp, &version, lookup::VERSION_LIMIT);
        wait_selection_jobs_for(&program);
    }
}

#[cfg(all(test, windows))]
pub(crate) fn hold_hash_timeout_for_test(program: &Path) -> impl FnOnce() + use<> {
    let (_, probe, new) = probe_for(program).unwrap();
    assert!(new);
    let program = program.to_owned();
    move || {
        let has_selection = program.parent().and_then(Path::parent).and_then(Path::parent).is_some_and(|home| {
            SELECTIONS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|job| job.home == home && job.result.get().is_none())
        });
        if has_selection {
            probe.wait_until_observed(Duration::from_secs(5));
        }
        probe.finish(Err(ProbeError::HashTimeout));
        wait_selection_jobs_for(&program);
    }
}

pub fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH, cfg!(target_env = "musl")) {
        ("windows", "x86_64", _) => Some("win32-x64"),
        ("windows", "aarch64", _) => Some("win32-arm64"),
        ("macos", "x86_64", _) => Some("darwin-x64"),
        ("macos", "aarch64", _) => Some("darwin-arm64"),
        ("linux", "x86_64", false) => Some("linux-x64"),
        ("linux", "aarch64", false) => Some("linux-arm64"),
        ("linux", "x86_64", true) => Some("linux-x64-musl"),
        ("linux", "aarch64", true) => Some("linux-arm64-musl"),
        _ => None,
    }
}

pub fn download(version: &Version, path: &Path, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

    let platform = platform().ok_or(UNSUPPORTED.trim_end_matches('.'))?;
    // Use the same ring provider as usage_fetch, which also builds without aws-lc.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(600)))
        .user_agent("claude-switch")
        .build()
        .into();
    let base = format!("{RELEASES}/{version}");
    let mut manifest = agent.get(format!("{base}/{MANIFEST}")).call().map_err(|e| format!("release manifest: {e}"))?;
    let body = manifest.body_mut().with_config().limit(MAX_MANIFEST as u64).read_to_vec().map_err(|e| e.to_string())?;
    let mut signature =
        agent.get(format!("{base}/{SIGNATURE}")).call().map_err(|e| format!("release manifest signature: {e}"))?;
    let signature =
        signature.body_mut().with_config().limit(MAX_SIGNATURE as u64).read_to_vec().map_err(|e| e.to_string())?;
    check_signature(&body, &signature)?;
    let (checksum, size) = manifest_asset(&body, version, platform)?;
    if cancelled() {
        return Err("the download was cancelled".into());
    }
    let mut asset = agent
        .get(format!("{base}/{platform}/{}", super::install::PROGRAM))
        .call()
        .map_err(|e| format!("release download: {e}"))?;
    let mut reader = asset.body_mut().as_reader();
    let mut file = File::options().write(true).create_new(true).open(path).map_err(|e| e.to_string())?;
    verified_copy(&mut reader, &mut file, size, &checksum, cancelled)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    file.sync_all().map_err(|e| e.to_string())?;
    save_proof(path, &body, &signature)
}

fn save_proof(program: &Path, manifest: &[u8], signature: &[u8]) -> Result<(), String> {
    let dir = program.parent().ok_or("Switch's Claude Code has no release folder")?;
    for (name, bytes) in [(MANIFEST, manifest), (SIGNATURE, signature)] {
        let mut file = File::options().write(true).create_new(true).open(dir.join(name)).map_err(|e| e.to_string())?;
        file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn check_signature(manifest: &[u8], signature: &[u8]) -> Result<(), String> {
    #[cfg(test)]
    if signature == TEST_SIGNATURE {
        return Ok(());
    }
    super::signature::verify(manifest, signature)
        .ok_or_else(|| "the release manifest signature did not match Anthropic's pinned key".into())
}

fn read_proof(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    open_release_file(path)?.take(max as u64 + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() > max {
        return Err("the stored release metadata exceeds its size limit".into());
    }
    Ok(bytes)
}

/// A blocked filesystem read must not hold the lookup. The worker only reads files, and stops
/// between chunks if a read returns after the deadline. Only the waiting caller can start Claude.
fn hash_phase<T: Send + 'static>(
    limit: Duration,
    hash: impl FnOnce(Instant) -> Result<T, ProbeError> + Send + 'static,
) -> Result<T, ProbeError> {
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};
    let (done, result) = sync_channel(1);
    let until = Instant::now() + limit;
    std::thread::Builder::new()
        .name("claude-release-hash".into())
        .spawn(move || {
            let _ = done.send(hash(until));
        })
        .map_err(|e| format!("Claude Code hash verification could not start ({e})"))?;
    match result.recv_timeout(until.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(ProbeError::HashTimeout),
        Err(RecvTimeoutError::Disconnected) => {
            Err("Claude Code hash verification stopped unexpectedly".to_owned().into())
        }
    }
}

fn verify_installed(
    stamp: &ProbeStamp,
    version: &Version,
    until: Instant,
) -> Result<(SpawnGuard, String, u64), ProbeError> {
    #[cfg(test)]
    if TEST_HASH_TIMEOUT.lock().unwrap().take_if(|path| path == &stamp.program).is_some() {
        return Err(ProbeError::HashTimeout);
    }
    let dir = stamp.program.parent().ok_or_else(|| "Switch's Claude Code has no release folder".to_owned())?;
    let body = read_proof(&dir.join(MANIFEST), MAX_MANIFEST)?;
    let signature = read_proof(&dir.join(SIGNATURE), MAX_SIGNATURE)?;
    check_signature(&body, &signature)?;
    let platform = platform().ok_or_else(|| UNSUPPORTED.to_owned())?;
    let (checksum, size) = manifest_asset(&body, version, platform)?;
    let mut pinned = pin_executable(&stamp.program)?;
    if FileStamp::read(&pinned.file)? != stamp.binary {
        return Err("Switch's Claude Code changed before verification".to_owned().into());
    }
    let expired = || Instant::now() >= until;
    let result = verified_copy(&mut pinned.file, &mut io::sink(), size, &checksum, &expired);
    if expired() {
        return Err(ProbeError::HashTimeout);
    }
    result.map_err(|e| format!("Switch's installed Claude Code failed its SHA-256 or size check ({e})"))?;
    Ok((pinned, checksum, size))
}

#[cfg(test)]
static TEST_HASH_TIMEOUT: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(test)]
pub(super) fn time_out_hash_once(program: PathBuf) {
    assert!(TEST_HASH_TIMEOUT.lock().unwrap().replace(program).is_none());
}

#[cfg(test)]
const TEST_SIGNATURE: &[u8] = b"synthetic release used only by tests";

#[cfg(test)]
pub(crate) fn record_for_test(program: &Path, version: &Version) -> Result<(), String> {
    let bytes = fs::read(program).map_err(|e| e.to_string())?;
    let checksum: String =
        ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let platform = platform().ok_or(UNSUPPORTED)?;
    let manifest = json!({
        "version": version.to_string(),
        "platforms": {platform: {"binary": super::install::PROGRAM, "checksum": checksum, "size": bytes.len()}},
    });
    save_proof(program, manifest.to_string().as_bytes(), TEST_SIGNATURE)
}

fn manifest_asset(body: &[u8], version: &Version, platform: &str) -> Result<(String, u64), String> {
    let doc: Value = serde_json::from_slice(body).map_err(|e| format!("invalid release manifest ({e})"))?;
    if doc["version"].as_str() != Some(&version.to_string()) {
        return Err("the release manifest names a different version".into());
    }
    let asset = &doc["platforms"][platform];
    if asset["binary"].as_str() != Some(super::install::PROGRAM) {
        return Err(format!("no recognized executable for {platform} in the release manifest"));
    }
    let checksum = asset["checksum"]
        .as_str()
        .filter(|sum| sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("no valid SHA-256 for {platform} in the release manifest"))?;
    let size = asset["size"]
        .as_u64()
        .filter(|size| (1..=MAX_BINARY).contains(size))
        .ok_or_else(|| format!("no valid download size for {platform} in the release manifest"))?;
    Ok((checksum.to_ascii_lowercase(), size))
}

fn verified_copy(
    reader: &mut impl Read,
    writer: &mut impl Write,
    size: u64,
    checksum: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        if cancelled() {
            return Err("the download was cancelled".into());
        }
        let len = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if len == 0 {
            break;
        }
        total += len as u64;
        if total > size {
            return Err("the download exceeded the release manifest size".into());
        }
        let bytes = &buffer[..len];
        digest.update(bytes);
        writer.write_all(bytes).map_err(|e| e.to_string())?;
    }
    let hash: String = digest.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    if total != size || hash != checksum {
        return Err("the download did not match the release manifest's size or SHA-256".into());
    }
    Ok(())
}

#[derive(Clone)]
struct FollowState {
    own: Own,
    enabled: bool,
    checked: CheckedContext,
}

#[cfg(not(test))]
static SELECTION: std::sync::RwLock<Option<FollowState>> = std::sync::RwLock::new(None);

#[cfg(test)]
thread_local! {
    static SELECTION: std::cell::RefCell<Option<FollowState>> = const { std::cell::RefCell::new(None) };
}

pub fn follow(own: Option<Own>, enabled: bool) {
    follow_with_checked(own, enabled, CheckedContext::default());
}

pub fn follow_with_checked(own: Option<Own>, enabled: bool, checked: CheckedContext) {
    if let Some(target) = &own {
        clear_selections_for(&target.home);
    }
    let selection = own.map(|own| FollowState { own, enabled, checked });
    #[cfg(not(test))]
    {
        *SELECTION.write().unwrap_or_else(|e| e.into_inner()) = selection;
    }
    #[cfg(test)]
    SELECTION.with(|value| *value.borrow_mut() = selection);
}

pub fn set_checked(checked: CheckedContext) {
    #[cfg(not(test))]
    {
        let mut guard = SELECTION.write().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.as_mut()
            && state.checked != checked
        {
            clear_selections_for(&state.own.home);
            state.checked = checked;
        }
    }
    #[cfg(test)]
    SELECTION.with(|value| {
        let mut guard = value.borrow_mut();
        if let Some(state) = guard.as_mut()
            && state.checked != checked
        {
            clear_selections_for(&state.own.home);
            state.checked = checked;
        }
    });
}

fn selection() -> Option<FollowState> {
    #[cfg(not(test))]
    return SELECTION.read().unwrap_or_else(|e| e.into_inner()).clone();
    #[cfg(test)]
    SELECTION.with(|value| value.borrow().clone())
}

/// Starts private-copy selection and verification on a background worker without touching the
/// filesystem on the calling (window) thread.
pub fn warm_selection(wake: Option<Wake>) {
    let Some(state) = selection() else { return };
    if state.enabled && platform().is_some() {
        let _ = state.own.launch_program(&state.checked, wake, false, None);
    }
}

#[cfg(test)]
pub fn in_use() -> Option<Own> {
    selection().and_then(|state| state.enabled.then_some(state.own))
}

/// Some(Err) means the launch must stop. None leaves other programs to their usual resolver.
pub fn program_for(program: &Path) -> Option<io::Result<PathBuf>> {
    program_for_with_wake(program, None, None)
}

/// For command-line entry points and background workers.
pub fn program_for_worker(program: &Path) -> Option<io::Result<PathBuf>> {
    selected_program(program, None, true, None)
}

pub fn program_for_with_wake(
    program: &Path,
    wake: Option<Wake>,
    batch_timeouts: Option<&std::collections::HashSet<PathBuf>>,
) -> Option<io::Result<PathBuf>> {
    selected_program(program, wake, false, batch_timeouts)
}

fn verified_selection(
    state: &FollowState,
    program: &Path,
    batch_timeouts: Option<&std::collections::HashSet<PathBuf>>,
) -> Option<io::Result<PathBuf>> {
    if !state.enabled || !owns_path(&state.own, program) {
        return None;
    }
    if batch_timeouts.is_some_and(|paths| paths.contains(program)) {
        return Some(Err(VerificationTimeout::error(program)));
    }
    let stamp = ProbeStamp::read(program).ok()?;
    let probes = PROBES.lock().unwrap_or_else(|e| e.into_inner());
    let version = match probes.iter().find(|(cached, _)| *cached == stamp).and_then(|(_, probe)| probe.result.get()) {
        Some(Ok(verified)) => verified.version.clone(),
        _ => return None,
    };
    drop(probes);
    if state.own.is_withdrawn(&version, &state.checked) {
        return None;
    }
    Some(Ok(program.to_path_buf()))
}

fn selected_program(
    program: &Path,
    wake: Option<Wake>,
    wait: bool,
    batch_timeouts: Option<&std::collections::HashSet<PathBuf>>,
) -> Option<io::Result<PathBuf>> {
    let state = selection()?;
    if let Some(verified) = verified_selection(&state, program, batch_timeouts) {
        return Some(verified);
    }
    (state.enabled && crate::term::is_claude_program(program) || owns_path(&state.own, program)).then(|| {
        platform().ok_or_else(|| io::Error::other(UNSUPPORTED))?;
        state.own.launch_program(&state.checked, wake, wait, batch_timeouts)
    })
}

fn owns_path(own: &Own, program: &Path) -> bool {
    program
        .strip_prefix(own.versions())
        .ok()
        .is_some_and(|p| p.components().count() == 2 && p.file_name().is_some_and(|name| name == PROGRAM))
}

pub fn is_own(program: &Path) -> bool {
    selection().is_some_and(|state| owns_path(&state.own, program))
}

/// The last check before executing a private path. Pins the verified executable (and its release
/// directories on Windows) until the returned guard is dropped after process creation.
pub(crate) fn guard_spawn(program: &Path) -> io::Result<Option<SpawnGuard>> {
    if !is_own(program) {
        return Ok(None);
    }
    let hint = |why| io::Error::other(format!("{why}. {REINSTALL}"));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut pinned = pin_executable(program).map_err(hint)?;
    let stamp = ProbeStamp::from_pinned(program, &pinned.file).map_err(hint)?;
    let verified = {
        let probes = PROBES.lock().unwrap_or_else(|e| e.into_inner());
        match probes.iter().find(|(cached, _)| *cached == stamp).and_then(|(_, probe)| probe.result.get()) {
            Some(Ok(verified)) => verified.clone(),
            Some(Err(ProbeError::HashTimeout)) => return Err(VerificationTimeout::error(program)),
            Some(Err(ProbeError::Failed(why))) => return Err(hint(why.clone())),
            None => return Err(hint("Switch's Claude Code has not been verified for this launch".into())),
        }
    };
    if let Some(state) = selection()
        && state.own.is_withdrawn(&verified.version, &state.checked)
    {
        return Err(hint(format!("Claude Code {} was withdrawn from the checked list", verified.version)));
    }
    #[cfg(unix)]
    {
        pinned.ensure_snapshot(program, &verified.checksum, verified.size).map_err(hint)?;
        if pinned.exec_path().is_none() {
            return Err(hint("Switch's Claude Code could not be pinned for execution".into()));
        }
    }
    Ok(Some(pinned))
}

/// Keeps a headless private Claude Code invocation pinned through process creation.
pub struct Headless<'a> {
    path: &'a Path,
    env: &'static [(&'static str, &'static str)],
    guard: Option<SpawnGuard>,
}

impl<'a> Headless<'a> {
    pub fn program(&self) -> claude_switch_core::naming::Program<'_> {
        let path = self.guard.as_ref().and_then(|g| g.exec_path()).unwrap_or(self.path);
        claude_switch_core::naming::Program { path, env: self.env }
    }
}

pub fn headless(program: &Path) -> Result<Headless<'_>, String> {
    let guard = guard_spawn(program).map_err(|e| e.to_string())?;
    Ok(Headless { path: program, env: if is_own(program) { &[NO_SELF_UPDATE] } else { &[] }, guard })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocked_hash_returns_a_repairable_failure_with_its_own_deadline() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let error = hash_phase(Duration::from_millis(10), move |_| {
            let _ = blocked.recv();
            Ok(())
        })
        .unwrap_err();
        assert_eq!(error, ProbeError::HashTimeout);
        drop(release);
        assert_eq!(hash_phase(Duration::from_secs(5), |_| Ok(())), Ok(()));
    }

    #[test]
    fn verifies_the_manifest_size_and_digest_before_the_binary_can_run() {
        let version: Version = "2.1.340".parse().unwrap();
        let checksum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let manifest = json!({
            "version": "2.1.340",
            "platforms": {"test": {"binary": super::super::install::PROGRAM, "checksum": checksum, "size": 3}},
        });
        let (checksum, size) = manifest_asset(manifest.to_string().as_bytes(), &version, "test").unwrap();
        let mut staged = Vec::new();
        verified_copy(&mut &b"abc"[..], &mut staged, size, &checksum, &|| false).unwrap();
        assert_eq!(staged, b"abc");
        for body in [b"abd".as_slice(), b"ab", b"abcd"] {
            assert!(verified_copy(&mut &body[..], &mut Vec::new(), size, &checksum, &|| false).is_err());
        }
        assert!(manifest_asset(manifest.to_string().as_bytes(), &"2.1.339".parse().unwrap(), "test").is_err());
    }

    #[test]
    fn a_stale_publication_cannot_replace_another_install() {
        let dir = crate::testing::Scratch::created("cs-cc-stale");
        let own = Own { home: dir.join("own") };
        let before = own.snapshot().unwrap();
        let winner = own.stage().unwrap();
        let loser = own.stage().unwrap();
        let first = Own::staged_program(&winner);
        let second = Own::staged_program(&loser);
        fs::write(&first, b"current").unwrap();
        fs::write(&second, b"discard").unwrap();
        own.publish(&before, false, winner, &"2.1.340".parse().unwrap()).unwrap();
        assert!(own.publish(&before, false, loser, &"2.1.339".parse().unwrap()).is_err());
        assert_eq!(own.program(&own.snapshot().unwrap().current.unwrap()), first);
        assert_eq!(fs::read(first).unwrap(), b"current");
        assert!(!second.exists());
    }

    #[test]
    fn startup_cleanup_keeps_selected_running_and_staged_releases() {
        let dir = crate::testing::Scratch::created("cs-cc-cleanup");
        let own = Own { home: dir.join("own") };
        let lock = own.install_lock().unwrap();
        for version in ["2.1.339", "2.1.340"] {
            let before = own.snapshot().unwrap();
            let stage = own.stage().unwrap();
            fs::write(Own::staged_program(&stage), b"verified").unwrap();
            own.publish(&before, true, stage, &version.parse().unwrap()).unwrap();
        }
        let orphan = own.stage().unwrap().keep();
        let running = own.stage().unwrap().keep();
        let image = running.join(PROGRAM);
        fs::write(&image, b"running").unwrap();
        let stage = own.stage().unwrap();
        own.cleanup_at_start();
        assert!(orphan.exists());
        assert!(stage.path().exists());
        drop(stage);
        drop(lock);
        let _lock = own.install_lock().unwrap();
        own.cleanup(Some(vec![(1, Some(image))]));
        assert!(!orphan.exists());
        assert!(running.exists());
        let state = own.snapshot().unwrap();
        assert!(own.program(&state.current.unwrap()).is_file());
        assert!(own.program(&state.previous.unwrap()).is_file());
        own.cleanup(Some(Vec::new()));
        assert!(!running.exists());
    }

    #[test]
    fn guard_spawn_pins_the_verified_executable_through_process_creation() {
        let dir = crate::testing::Scratch::created("cs-cc-pin-spawn");
        let own = Own { home: dir.join("own") };
        let stage = own.stage().unwrap();
        let program = Own::staged_program(&stage);
        let version: Version = "2.1.340".parse().unwrap();
        #[cfg(windows)]
        fs::write(&program, "@echo 2.1.340 (Claude Code)\r\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::write(&program, "#!/bin/sh\necho '2.1.340 (Claude Code)'\n").unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        }
        record_for_test(&program, &version).unwrap();
        own.publish(&Default::default(), false, stage, &version).unwrap();
        follow(Some(own.clone()), true);

        let selected = program_for_worker(Path::new("claude")).unwrap().unwrap();
        assert_eq!(selected, program);
        let guard = guard_spawn(&program).unwrap().expect("private executable must be pinned");

        #[cfg(windows)]
        {
            assert!(fs::write(&program, b"@echo tampered\r\n").is_err(), "pinned file must deny writes");
            assert!(fs::remove_file(&program).is_err(), "pinned file must deny deletion");
            assert!(fs::rename(&program, program.with_file_name("moved.cmd")).is_err(), "pinned file must deny rename");
            let release_dir = program.parent().unwrap();
            assert!(
                fs::rename(release_dir, release_dir.with_file_name("moved-dir")).is_err(),
                "pinned release directory must deny rename"
            );
        }

        #[cfg(unix)]
        {
            let exec = guard.exec_path().expect("Unix guard must expose a pinned execution path").to_path_buf();
            assert_ne!(exec, program, "Unix must never execute the mutable release pathname");
            // Replacing the release pathname while the guard is held must not affect the pinned object.
            fs::write(&program, "#!/bin/sh\necho '9.9.9 (Claude Code)'\n").unwrap();
            let reported = lookup::read_own_version(&program, Some(&exec), lookup::VERSION_LIMIT).unwrap();
            assert_eq!(reported, version);
            drop(guard);
            assert!(!exec.exists(), "snapshot is cleaned up when the guard drops");
            assert!(guard_spawn(&program).is_err());
        }

        #[cfg(windows)]
        {
            // Spawning the pinned executable still works while the guard is held.
            let reported = lookup::read_own_version(&program, guard.exec_path(), lookup::VERSION_LIMIT).unwrap();
            assert_eq!(reported, version);
            drop(guard);

            // Once dropped, tampering is possible again and the next guard_spawn refuses it.
            fs::write(&program, b"tampered").unwrap();
            assert!(guard_spawn(&program).is_err());
        }
        follow(None, false);
    }
}
