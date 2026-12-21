//! Small private helpers shared by the modules: tolerant JSON reading, writing a file in one step, and
//! the temporary folders of the tests.

use crate::Refusal;
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A lock on a file, held until this is dropped. Dropping it unlocks before the file is closed:
/// on Unix a process started on another thread at that moment holds a copy of the handle until it
/// runs its program, and the lock, which belongs to the handle and all its copies, would stay
/// taken until then.
#[derive(Debug)]
#[must_use = "the lock is let go when this is dropped"]
pub struct Held(std::fs::File);

impl std::ops::Deref for Held {
    type Target = std::fs::File;

    fn deref(&self) -> &std::fs::File {
        &self.0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub fn lock_beside(path: &Path) -> Result<Held, Refusal> {
    lock_beside_until(path, std::time::Instant::now(), || true).map_err(|error| match error {
        LockError::Refused(error) => error,
        LockError::Busy => io_refusal("lock", path, &"another window is writing"),
    })
}

pub(crate) enum LockError {
    Busy,
    Refused(Refusal),
}

pub(crate) fn lock_beside_until(
    path: &Path,
    deadline: std::time::Instant,
    enabled: impl Fn() -> bool,
) -> Result<Held, LockError> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let lock = PathBuf::from(name);
    ensure_parent(&lock).map_err(LockError::Refused)?;
    regular_target(&lock).map_err(LockError::Refused)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .map_err(|e| LockError::Refused(io_refusal("open the lock", &lock, &e)))?;
    let mut retried = false;
    loop {
        if !enabled() || (retried && std::time::Instant::now() >= deadline) {
            return Err(LockError::Busy);
        }
        match file.try_lock() {
            Ok(()) => return Ok(Held(file)),
            Err(std::fs::TryLockError::WouldBlock) => {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return Err(LockError::Busy);
                }
                std::thread::sleep(left.min(std::time::Duration::from_millis(10)));
                retried = true;
            }
            Err(e) => return Err(LockError::Refused(io_refusal("lock", &lock, &e))),
        }
    }
}

/// Makes the lock file at `path` when it is missing and takes its lock, which lasts for as long
/// as the returned file is kept (the system frees it when the process ends, however it ends).
/// `None` when another holder has it, or the file cannot be made.
///
/// Whoever finds a lock file free may remove it ([`remove_free_lock`]). Between opening the file
/// here and locking it, such a remover could take the name away, and the lock would then be on a
/// file nobody else can find by its name. So the name is looked up again once the lock is held,
/// and when it is gone the whole step is done again.
pub fn hold_lock(path: &Path) -> Option<Held> {
    hold_lock_with(path, || {})
}

fn hold_lock_with(path: &Path, mut between: impl FnMut()) -> Option<Held> {
    let pause = || std::thread::sleep(std::time::Duration::from_millis(2));
    for _ in 0..5 {
        let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
        else {
            // A name being removed cannot be opened for a moment.
            pause();
            continue;
        };
        let file = Held(file);
        between();
        match file.try_lock() {
            Ok(()) if named_lock(&file, path) => return Some(file),
            // Locked, but the name went meanwhile: again, with a new file.
            Ok(()) => {}
            // Held: by its owner, or for a moment by a window that looks whether it is free.
            Err(std::fs::TryLockError::WouldBlock) => pause(),
            Err(_) => return None,
        }
    }
    None
}

fn named_lock(file: &std::fs::File, path: &Path) -> bool {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !reparse(&m)) {
        return false;
    }
    let handle = file.try_clone().and_then(same_file::Handle::from_file);
    matches!((handle, same_file::Handle::from_path(path)), (Ok(a), Ok(b)) if a == b)
}

/// True when the lock file at `path` exists and its lock is held (by a process that still runs).
pub fn lock_held(path: &Path) -> bool {
    match std::fs::OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file.try_lock().is_err(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Removes the lock file at `path` when nobody holds its lock: the lock is taken first and kept
/// until the name is gone, so a holder that opened the file a moment before either finds it
/// held, or finds its name gone ([`hold_lock`]). True when it was removed.
pub fn remove_free_lock(path: &Path) -> bool {
    let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(path) else { return false };
    file.try_lock().is_ok() && named_lock(&file, path) && std::fs::remove_file(path).is_ok()
}

pub fn read_bounded(path: &Path, max: usize) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    read_file_bounded_raw(&file, max).map(|(bytes, _)| bytes)
}

fn read_file_bounded_raw(file: &std::fs::File, max: usize) -> std::io::Result<(Vec<u8>, std::fs::Metadata)> {
    use std::io::Read as _;
    let meta = file.metadata()?;
    let too_large = || std::io::Error::new(std::io::ErrorKind::InvalidData, "file exceeds its size limit");
    if meta.len() > max as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(too_large());
    }
    Ok((bytes, meta))
}

/// Opens a regular file for reading without following symlinks or Windows reparse points.
pub(crate) fn open_regular_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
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
    if !meta.is_file() || reparse(&meta) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a regular file"));
    }
    Ok(file)
}

/// Reads an already-opened regular file up to `max` bytes, verifying the handle's metadata.
pub(crate) fn read_file_bounded(file: &std::fs::File, max: usize) -> std::io::Result<(Vec<u8>, std::fs::Metadata)> {
    let meta = file.metadata()?;
    if !meta.is_file() || reparse(&meta) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "not a regular file"));
    }
    let too_large = || std::io::Error::new(std::io::ErrorKind::InvalidData, "file exceeds its size limit");
    if meta.len() > max as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(file, max as u64 + 1), &mut bytes)?;
    if bytes.len() > max {
        return Err(too_large());
    }
    Ok((bytes, meta))
}

/// Opens a regular non-link file once and reads up to `max` bytes from that handle.
pub(crate) fn read_regular_bounded(path: &Path, max: usize) -> std::io::Result<(Vec<u8>, std::fs::Metadata)> {
    let file = open_regular_file(path)?;
    read_file_bounded(&file, max)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId {
    #[cfg(windows)]
    volume: u32,
    #[cfg(windows)]
    index_high: u32,
    #[cfg(windows)]
    index_low: u32,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileId {
    /// Stable opaque filesystem identity key (`volume + file index` on Windows, `dev + ino` on Unix)
    /// used to separate folder permission grants across case-sensitive directories and symlinks (Blocker 14).
    pub fn key(&self) -> String {
        #[cfg(windows)]
        {
            format!("win:{:08x}:{:08x}:{:08x}", self.volume, self.index_high, self.index_low)
        }
        #[cfg(unix)]
        {
            format!("unix:{:016x}:{:016x}", self.dev, self.ino)
        }
        #[cfg(not(any(windows, unix)))]
        {
            String::new()
        }
    }
}

/// File identity of an already-opened handle.
pub(crate) fn file_id(file: &std::fs::File) -> Option<FileId> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
        // SAFETY: file handle is valid and info is a valid out-pointer for BY_HANDLE_FILE_INFORMATION.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return None;
        }
        // SAFETY: GetFileInformationByHandle succeeded and initialized info.
        let info = unsafe { info.assume_init() };
        Some(FileId {
            volume: info.dwVolumeSerialNumber,
            index_high: info.nFileIndexHigh,
            index_low: info.nFileIndexLow,
        })
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = file.metadata().ok()?;
        Some(FileId { dev: meta.dev(), ino: meta.ino() })
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = file;
        None
    }
}

/// File identity of `path` without reading its contents.
pub(crate) fn path_file_id(path: &Path) -> Option<FileId> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
        let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).open(path).ok()?;
        file_id(&file)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::metadata(path).ok()?;
        Some(FileId { dev: meta.dev(), ino: meta.ino() })
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        None
    }
}

/// Directory identity of `path` (follows links to the resolved destination directory).
pub fn dir_id(path: &Path) -> Option<FileId> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES};
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()?;
        if !file.metadata().ok()?.is_dir() {
            return None;
        }
        file_id(&file)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_dir() {
            return None;
        }
        Some(FileId { dev: meta.dev(), ino: meta.ino() })
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = path;
        None
    }
}

/// Resolve only the trusted profile directory, leaving every app-owned component for the
/// strict parent checks. A first run can have missing profile subdirectories.
pub(crate) fn resolve_profile(path: &Path) -> PathBuf {
    if !path.is_absolute() {
        return path.into();
    }
    let mut base = path;
    loop {
        match std::fs::canonicalize(base) {
            Ok(dir) => return dir.join(path.strip_prefix(base).expect("profile ancestor")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let Some(parent) = base.parent() else { return path.into() };
                base = parent;
            }
            Err(_) => return path.into(),
        }
    }
}
/// The JSON in a file, `None` when it is missing or does not parse.
pub(crate) fn read_json(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A string field of a JSON object, `None` when missing, not a string or empty.
pub(crate) fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// A [`Refusal::Io`] naming the path and the reason.
pub(crate) fn io_refusal(what: &str, path: &Path, err: &dyn std::fmt::Display) -> Refusal {
    Refusal::Io(format!("Could not {what} {}: {err}.", path.display()))
}

/// A name beside `path` that no other call, of this process or another running one, uses.
pub(crate) fn temp_beside(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    PathBuf::from(tmp)
}

/// How old a temporary file of [`temp_beside`] must be before [`sweep_app_temp`] takes it for one
/// a write left behind (the app ended between creating and renaming it). A write in flight in
/// another window lasts milliseconds to seconds; this leaves it a wide margin.
pub const STALE_TEMP: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// A name [`temp_beside`] makes: `<name>.<process id>.<counter>.tmp`.
fn temp_name(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    let Some(rest) = name.strip_suffix(".tmp") else { return false };
    let mut parts = rest.rsplitn(3, '.');
    let (Some(counter), Some(pid), Some(base)) = (parts.next(), parts.next(), parts.next()) else { return false };
    digits(counter) && digits(pid) && !base.is_empty()
}

/// Removes temporary files that [`write_atomic`] and its kin left behind, in this app's own folder
/// (`config.json`'s) and the folders directly in it: only names of [`temp_beside`]'s form, only
/// regular files, and only those not changed for `age`, so another window's write under way is
/// never touched. Returns how many were removed.
pub fn sweep_app_temp(roots: &crate::Roots, age: std::time::Duration) -> usize {
    let Some(dir) = roots.config_file().parent().map(Path::to_owned) else { return 0 };
    let plain_dir = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !reparse(&m));
    if !plain_dir(&dir) {
        return 0;
    }
    let subdirs = std::fs::read_dir(&dir).into_iter().flatten().filter_map(Result::ok).map(|e| e.path());
    let dirs: Vec<PathBuf> = std::iter::once(dir.clone()).chain(subdirs.filter(|p| plain_dir(p))).collect();
    let mut removed = 0;
    for dir in dirs {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().filter_map(Result::ok) {
            let ours = entry.file_name().to_str().is_some_and(temp_name);
            let stale = entry.metadata().ok().filter(|m| m.is_file() && !reparse(m)).and_then(|m| m.modified().ok());
            let stale = stale.and_then(|t| t.elapsed().ok()).is_some_and(|e| e >= age);
            if ours && stale && std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Atomically publishes a new sensitive file (settings, `.claude.json`, backups): on Unix readable
/// by the owner alone (`0600`).
pub(crate) fn publish_new_private(path: &Path, bytes: &[u8]) -> Result<(), Refusal> {
    ensure_parent(path)?;
    write_new_private(path, bytes)
}

/// Inspect a regular file without following links, including dangling links.
pub(crate) fn regular_file(path: &Path) -> Result<Option<std::fs::Metadata>, Refusal> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_refusal("inspect", path, &e)),
    };
    if !metadata.is_file() || reparse(&metadata) {
        return Err(io_refusal("inspect", path, &"not a regular file"));
    }
    Ok(Some(metadata))
}

pub(crate) fn regular_target(path: &Path) -> Result<(), Refusal> {
    let Some(metadata) = regular_file(path)? else { return Ok(()) };
    // Windows refuses to rename over a read-only file; elsewhere the rename would go through, so
    // a file the user marked read-only is refused here alike, on every system.
    if cfg!(not(windows)) && metadata.permissions().readonly() {
        return Err(io_refusal("replace", path, &"the file is read-only"));
    }
    Ok(())
}

pub(crate) fn reparse(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

/// A link the system keeps directly under `/`, which only root can change: macOS's `/var`,
/// `/tmp` and `/etc` (links to `/private/…`, so `$TMPDIR` is under one), or `/bin` and `/lib` on
/// a merged-`/usr` Linux. A walk that refuses links in a path's folders follows these: replacing
/// one needs root, which could change any folder anyway.
pub fn system_link(path: &Path, metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.file_type().is_symlink()
            && metadata.uid() == 0
            && path.parent() == Some(Path::new("/"))
            && std::fs::metadata(path).is_ok_and(|m| m.is_dir())
    }
    #[cfg(not(unix))]
    {
        _ = (path, metadata);
        false
    }
}

/// Unix: the mode of the app's own folders, and of its private files (handover notes, saved
/// tabs, marks): the owner's alone, whatever the umask lets others read.
#[cfg(unix)]
const PRIVATE_DIR: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE: u32 = 0o600;

/// Makes the folder `dir` (its parent must exist), on Unix readable by its owner alone.
pub(crate) fn private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, PRIVATE_DIR);
    builder.create(dir)
}

/// Makes a new file at `path` for writing; with `private`, on Unix readable by its owner alone.
pub(crate) fn create_new(path: &Path, private: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, PRIVATE_FILE);
    }
    #[cfg(not(unix))]
    let _ = private;
    options.open(path)
}

/// Unix: makes this app's own folder (`config.json`'s) readable by its owner alone, when it is
/// a plain folder of the user's and is not so already: one made by earlier versions took the
/// umask's mode (0755). Folders made since are made so ([`private_dir`]). Elsewhere nothing.
pub fn private_app_folder(roots: &crate::Roots) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let Some(dir) = roots.config_file().parent().map(Path::to_owned) else { return };
        let Ok(meta) = std::fs::symlink_metadata(&dir) else { return };
        // SAFETY: getuid takes nothing and cannot fail.
        let mine = meta.uid() == unsafe { libc::getuid() };
        if meta.is_dir() && !reparse(&meta) && mine && meta.mode() & 0o077 != 0 {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(PRIVATE_DIR));
        }
    }
    #[cfg(not(unix))]
    let _ = roots;
}

/// This app's own folder (`<appdata>/claude-switch`, [`crate::Roots::config_file`]'s), which
/// [`check_parent`] makes the owner's alone; the folders inside it are covered by it. Any other
/// folder it makes (under `~/.claude`, in a project) takes the umask's mode, as the user's own.
fn app_folder(dir: &Path) -> bool {
    dir.file_name() == Some(std::ffi::OsStr::new("claude-switch"))
}

pub(crate) fn ensure_parent(path: &Path) -> Result<(), Refusal> {
    check_parent(path, true)
}

pub(crate) fn check_parent(path: &Path, create: bool) -> Result<(), Refusal> {
    let dirs: Vec<_> = path.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty()).collect();
    for dir in dirs.into_iter().rev() {
        let check = || std::fs::symlink_metadata(dir);
        let meta = match check() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !create => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let made = if app_folder(dir) { private_dir(dir) } else { std::fs::create_dir(dir) };
                match made {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(io_refusal("create the folder", dir, &e)),
                }
                check().map_err(|e| io_refusal("inspect", dir, &e))?
            }
            Err(e) => return Err(io_refusal("inspect", dir, &e)),
        };
        if (!meta.is_dir() || reparse(&meta)) && !system_link(dir, &meta) {
            return Err(io_refusal("use the folder", dir, &"not a regular directory"));
        }
    }
    Ok(())
}

/// Never resolves the destination; rename replaces the entry, not a link target.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), Refusal> {
    write_atomic_as(path, bytes, false)
}

/// [`write_atomic`] for a file of the user's own (marks, saved tabs): on Unix readable by its
/// owner alone, also when it replaces one that was not.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), Refusal> {
    write_atomic_as(path, bytes, true)
}

fn write_atomic_as(path: &Path, bytes: &[u8], private: bool) -> Result<(), Refusal> {
    ensure_parent(path)?;
    regular_target(path)?;
    let tmp = temp_beside(path);
    write_through_temp(path, &tmp, bytes, private)
}

/// [`write_private`], and a flush after the rename. For the app's own files that bring work back
/// after a crash (saved tabs, the window's file, a handover's unopened mark).
pub fn write_recovery_file(path: &Path, bytes: &[u8]) -> Result<(), Refusal> {
    write_private(path, bytes)?;
    settle(path);
    Ok(())
}

pub fn replace_if_unchanged(path: &Path, baseline: Option<&[u8]>, bytes: &[u8]) -> Result<(), Refusal> {
    let _lock = lock_beside(path)?;
    regular_target(path)?;
    let current = match read_bounded(path, APP_FILE_LIMIT) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_refusal("read", path, &e)),
    };
    if current.as_deref() != baseline {
        return Err(Refusal::Invalid("Saved tabs changed in another window; the newer snapshot was kept.".into()));
    }
    write_recovery_file(path, bytes)
}

/// After a rename put a new file in place: flushes that file, which makes the file system write
/// its log, so the rename itself is on disk when this returns rather than some seconds later (a
/// power cut in between would bring the file before back). Best effort: a failure changes
/// nothing, the file is already in place.
pub(crate) fn settle(path: &Path) {
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.sync_all();
    }
}

pub const APP_FILE_LIMIT: usize = 8 * 1024 * 1024;

fn write_through_temp(path: &Path, tmp: &Path, bytes: &[u8], private: bool) -> Result<(), Refusal> {
    let mut file = create_new(tmp, private).map_err(|e| io_refusal("create temporary file", tmp, &e))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    written
        .map_err(|e| io_refusal("write", tmp, &e))
        .and_then(|()| regular_target(path))
        .and_then(|()| std::fs::rename(tmp, path).map_err(|e| io_refusal("replace", path, &e)))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(tmp);
        })
}

/// Same-directory staging, but atomically publish only if the user-chosen destination is absent.
pub(crate) fn write_new_atomic(path: &Path, bytes: &[u8]) -> Result<(), Refusal> {
    write_new_as(path, bytes, false)
}

/// [`write_new_atomic`] for a file of the user's own (a handover note): on Unix readable by its
/// owner alone.
pub(crate) fn write_new_private(path: &Path, bytes: &[u8]) -> Result<(), Refusal> {
    write_new_as(path, bytes, true)
}

fn write_new_as(path: &Path, bytes: &[u8], private: bool) -> Result<(), Refusal> {
    let dir = path.parent().ok_or_else(|| io_refusal("save", path, &"missing parent folder"))?;
    let name = path.file_name().ok_or_else(|| io_refusal("save", path, &"missing file name"))?;
    let dir = std::fs::canonicalize(dir).map_err(|e| io_refusal("read the destination folder", dir, &e))?;
    let path = dir.join(name);
    let tmp = temp_beside(&path);
    let mut file = create_new(&tmp, private).map_err(|e| io_refusal("create", &tmp, &e))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.map_err(|e| io_refusal("write", &tmp, &e)).and_then(|()| {
        publish_without_replacing(&tmp, &path)
            .map_err(|e| io_refusal("save a new file (choose an unused name)", &path, &e))
    });
    if !cfg!(windows) || result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(windows)]
pub(crate) fn publish_without_replacing(staged: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;

    let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let (staged, target) = (wide(staged), wide(path));
    // SAFETY: both buffers are live NUL-terminated UTF-16 paths; MoveFileW fails if the
    // destination already exists. Both names resolve within the same canonicalized directory.
    if unsafe { MoveFileW(staged.as_ptr(), target.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn publish_without_replacing(staged: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::hard_link(staged, path)
}

/// Writes a JSON value, pretty-printed, with [`write_atomic`].
pub(crate) fn write_json(path: &Path, value: &Value) -> Result<(), Refusal> {
    write_atomic(path, &json_bytes(path, value)?)
}

pub(crate) fn json_bytes(path: &Path, value: &Value) -> Result<Vec<u8>, Refusal> {
    let mut text = serde_json::to_string_pretty(value).map_err(|e| io_refusal("encode", path, &e))?;
    text.push('\n');
    Ok(text.into_bytes())
}

/// White space runs as one space, trimmed, cut to `max` characters.
pub(crate) fn squeeze(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    for word in text.split_whitespace() {
        if count > 0 {
            if count >= max {
                break;
            }
            out.push(' ');
            count += 1;
        }
        for c in word.chars() {
            if count >= max {
                break;
            }
            out.push(c);
            count += 1;
        }
    }
    out.truncate(out.trim_end().len());
    out
}

#[cfg(test)]
mod tests {
    /// The system's own links under `/` are followed (macOS's `/var` and `/tmp`, where the temp
    /// folder is; `/bin` on a merged-`/usr` Linux); a link of the user's in a path's folders is
    /// still refused.
    #[cfg(unix)]
    #[test]
    fn a_system_link_under_the_root_is_followed_and_a_users_link_is_not() {
        use std::path::Path;
        for top in ["/var", "/tmp", "/bin"] {
            let meta = std::fs::symlink_metadata(top).unwrap();
            if meta.file_type().is_symlink() {
                assert!(super::system_link(Path::new(top), &meta), "{top}");
                assert!(super::check_parent(&Path::new(top).join("x").join("y"), false).is_ok(), "{top}");
            }
        }
        let t = super::testing::TempDir::new("user-link");
        let real = t.0.join("real");
        std::fs::create_dir(&real).unwrap();
        let link = t.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(!super::system_link(&link, &std::fs::symlink_metadata(&link).unwrap()));
        assert!(super::check_parent(&link.join("file"), false).is_err());
    }

    #[test]
    fn crash_review_recreated_lock_name_cannot_have_two_owners() {
        let t = super::testing::TempDir::new("lock-name-reused");
        let path = t.0.join("window-1-2.lock");
        let mut replacement = None;
        let acquired = super::hold_lock_with(&path, || {
            if replacement.is_none() {
                assert!(super::remove_free_lock(&path));
                replacement = Some(super::hold_lock(&path).unwrap());
            }
        });
        assert!(acquired.is_none(), "a lock on the unlinked file does not own this name");
    }
    #[test]
    fn a_lock_whose_name_was_removed_before_it_was_taken_is_taken_again_under_its_name() {
        let t = super::testing::TempDir::new("lock-race");
        let path = t.0.join("window-1-2.lock");
        // Another window finds the new lock file free and removes it, between this one opening
        // it and locking it.
        let mut raced = 0;
        let lock = super::hold_lock_with(&path, || {
            if raced == 0 {
                assert!(super::remove_free_lock(&path));
            }
            raced += 1;
        });
        assert!(lock.is_some() && raced == 2, "done again with a new file");
        assert!(path.is_file(), "the lock held is the one found by its name");
        assert!(super::lock_held(&path));
        assert!(!super::remove_free_lock(&path) && path.is_file(), "a held lock is never removed");
        assert!(super::hold_lock(&path).is_none(), "nor taken by another");
        drop(lock);
        assert!(!super::lock_held(&path));
        assert!(super::remove_free_lock(&path) && !path.exists());
        assert!(!super::lock_held(&path) && !super::remove_free_lock(&path), "no file: neither");
    }

    #[test]
    fn compare_and_replace_preserves_another_windows_snapshot() {
        let t = super::testing::TempDir::new("snapshot-revision");
        let p = t.0.join("terminal-tabs.json");
        super::replace_if_unchanged(&p, None, b"[1]").unwrap();
        assert!(super::replace_if_unchanged(&p, None, b"[]").is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"[1]");
        super::replace_if_unchanged(&p, Some(b"[1]"), b"[]").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"[]");
        // The flush after the rename is best effort: a missing file or a folder is no error.
        super::settle(&t.0.join("absent.json"));
        super::settle(&t.0);
        assert_eq!(std::fs::read(&p).unwrap(), b"[]");
    }

    #[cfg(windows)]
    #[test]
    fn app_file_writes_refuse_redirected_parent_directories() {
        let t = super::testing::TempDir::new("app-write-junction");
        let real = t.0.join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = t.0.join("alias");
        crate::share::junction::create(&alias, &real).unwrap();
        assert!(super::write_atomic(&alias.join("window.ini"), b"no").is_err());
        assert!(!real.join("window.ini").exists());
        std::fs::remove_dir(alias).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn resolved_profile_parent_is_allowed_but_app_subtree_redirects_are_not() {
        let t = super::testing::TempDir::new("app-write-profile");
        let actual = t.0.join("real");
        std::fs::create_dir(&actual).unwrap();
        let profile = t.0.join("redirected");
        crate::share::junction::create(&profile, &actual).unwrap();
        let roots = crate::Roots { home: t.0.clone(), appdata: profile.join("Roaming") };
        let cfg = crate::config::load(&roots);
        crate::config::save(&roots, &cfg).unwrap();
        let actual_app = actual.join("Roaming/claude-switch");
        assert!(actual_app.join("config.json").is_file());
        let unrelated = t.0.join("unrelated");
        std::fs::create_dir(&unrelated).unwrap();
        let nested = actual_app.join("nested");
        crate::share::junction::create(&nested, &unrelated).unwrap();
        assert!(super::write_atomic(&roots.config_file().with_file_name("nested").join("export.md"), b"x").is_err());
        assert!(!unrelated.join("export.md").exists());
        std::fs::remove_dir(nested).unwrap();
        std::fs::remove_dir(profile).unwrap();
    }
    use super::testing::{TempDir, put};
    use super::*;

    /// The names in a folder, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn every_write_has_its_own_temporary_name_and_leaves_none_behind() {
        let t = TempDir::new("utl-write");
        let file = t.0.join("a.json");
        let (first, second) = (temp_beside(&file), temp_beside(&file));
        assert_ne!(first, second);
        assert!(first.to_string_lossy().contains(&format!(".{}.", std::process::id())));
        assert_eq!(first.parent(), file.parent());
        // A file under the old fixed name is not this write's to touch.
        put(&t.0.join("a.json.tmp"), "another's");
        write_atomic(&file, b"one").unwrap();
        write_atomic(&file, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two");
        assert_eq!(std::fs::read_to_string(t.0.join("a.json.tmp")).unwrap(), "another's");
        assert_eq!(names(&t.0), ["a.json", "a.json.tmp"]);
    }

    #[test]
    fn a_failed_rename_removes_the_temporary_file() {
        let t = TempDir::new("utl-fail");
        let target = t.0.join("taken");
        put(&target.join("inside"), "x");
        assert!(matches!(write_atomic(&target, b"new"), Err(Refusal::Io(_))));
        assert_eq!(names(&t.0), ["taken"]);
    }

    #[test]
    fn a_write_refuses_a_symlink_and_leaves_its_target_alone() {
        let t = TempDir::new("utl-link");
        let real = t.0.join("real").join("a.json");
        put(&real, "old");
        let link = t.0.join("link.json");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&real, &link);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&real, &link);
        // Windows lets only some users make a file symlink; without one there is nothing to check.
        if let Err(e) = made {
            eprintln!("skipped: no file symlink can be made here ({e})");
            return;
        }
        assert!(write_atomic(&link, b"new").is_err());
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "old");
        assert_eq!(names(&t.0.join("real")), ["a.json"]);
    }

    #[test]
    fn a_preexisting_temporary_name_is_not_opened_or_removed() {
        let t = TempDir::new("occupied-temp");
        let tmp = t.0.join("tmp");
        put(&tmp, "keep");
        assert!(write_through_temp(&t.0.join("data"), &tmp, b"new", false).is_err());
        assert_eq!(std::fs::read(&tmp).unwrap(), b"keep");
    }

    /// A dotfile manager's linked `~/.config` (or `$XDG_CONFIG_HOME`) is the profile folder
    /// itself: the app's files are written in the folder it leads to. The no-link rule applies
    /// below it, to the app's own folders.
    #[cfg(unix)]
    #[test]
    fn a_linked_config_folder_holds_the_apps_files() {
        let t = TempDir::new("linked-config");
        let real = t.0.join("dotfiles").join("config");
        std::fs::create_dir_all(&real).unwrap();
        let link = t.0.join(".config");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let roots = crate::Roots { home: t.0.clone(), appdata: link };
        write_atomic(&roots.config_file(), b"{}").unwrap();
        crate::util::write_json(&roots.config_file().with_file_name("marks.json"), &serde_json::json!([])).unwrap();
        assert_eq!(names(&real.join("claude-switch")), ["config.json", "marks.json"]);
    }

    /// A linked `$HOME` (a home moved to another disk, say) is where the user's files are: the
    /// home is resolved once, when the folders are read from the environment, and writes under
    /// `~/.claude` go to the folder it leads to. Links below the home are still refused.
    #[cfg(unix)]
    #[test]
    fn a_linked_home_folder_holds_claude_codes_and_the_apps_files() {
        let t = TempDir::new("linked-home");
        let real = t.0.join("disk").join("me");
        std::fs::create_dir_all(&real).unwrap();
        let link = t.0.join("home");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(write_atomic(&link.join(".claude").join("settings.json"), b"{}").is_err(), "unresolved: refused");
        let roots = crate::Roots::from_home(&link, None);
        assert_eq!(roots.home, std::fs::canonicalize(&real).unwrap());
        write_atomic(&roots.primary_cli_dir().join("settings.json"), b"{}").unwrap();
        crate::util::write_json(&roots.config_file().with_file_name("marks.json"), &serde_json::json!([])).unwrap();
        assert_eq!(names(&real.join(".claude")), ["settings.json"]);
        let marks = roots.config_file().with_file_name("marks.json");
        assert!(marks.is_file() && marks.starts_with(std::fs::canonicalize(&real).unwrap()), "{}", marks.display());
        // A home that is not there yet is kept as given, its existing part resolved.
        let missing = crate::Roots::from_home(&link.join("not-yet"), None);
        assert_eq!(missing.home, std::fs::canonicalize(&real).unwrap().join("not-yet"));
        let inner = real.join(".claude").join("linked");
        std::os::unix::fs::symlink(t.0.join("disk"), &inner).unwrap();
        assert!(write_atomic(&inner.join("x.json"), b"{}").is_err(), "a link below the home is refused");
    }

    /// Unix: the app's folders are the owner's alone, as are its private files (saved tabs, the
    /// window's file, marks, handover notes), whatever the umask.
    #[cfg(unix)]
    #[test]
    fn the_apps_folder_and_private_files_are_the_owners_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let t = TempDir::new("modes");
        let roots = t.roots();
        let app = roots.config_file().parent().unwrap().to_owned();
        write_json(&roots.config_file(), &serde_json::json!({})).unwrap();
        assert_eq!(mode(&app), 0o700, "a folder the app makes");
        let tabs = app.join("terminal-tabs.json");
        put(&tabs, "[]");
        std::fs::set_permissions(&tabs, std::fs::Permissions::from_mode(0o644)).unwrap();
        replace_if_unchanged(&tabs, Some(b"[]"), b"[1]").unwrap();
        assert_eq!(mode(&tabs), 0o600, "saved tabs, also over a file that was not");
        write_recovery_file(&app.join("window.ini"), b"x").unwrap();
        assert_eq!(mode(&app.join("window.ini")), 0o600);
        let mut marks = crate::marks::Marks::load(&roots).unwrap();
        marks.save(&roots).unwrap();
        assert_eq!(mode(&app.join("marks.json")), 0o600, "marks");
        let note = crate::compact::save(&roots, "abc", "note").unwrap();
        assert_eq!(mode(&note), 0o600, "a handover note");
        assert_eq!(mode(note.parent().unwrap()), 0o700, "the handover folder");
        // A folder made by an earlier version, with the umask's mode, is made the owner's alone.
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_app_folder(&roots);
        assert_eq!(mode(&app), 0o700);
        private_app_folder(&TempDir::new("modes-none").roots());
    }

    /// Only the app's own folder is made the owner's alone: a folder it makes under `~/.claude`
    /// or in a project takes the umask's mode, as one the user made would.
    #[cfg(unix)]
    #[test]
    fn a_folder_made_outside_the_apps_own_keeps_the_umask() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let t = TempDir::new("modes-umask");
        let plain = t.0.join("plain");
        std::fs::create_dir(&plain).unwrap();
        let roots = t.roots();
        let rules = roots.primary_cli_dir().join("rules");
        write_atomic(&rules.join("a.md"), b"x").unwrap();
        assert_eq!(mode(&rules), mode(&plain), "a folder under ~/.claude");
        assert_eq!(mode(&roots.primary_cli_dir()), mode(&plain));
        write_json(&roots.config_file(), &serde_json::json!({})).unwrap();
        assert_eq!(mode(roots.config_file().parent().unwrap()), 0o700, "the app's own");
    }

    #[test]
    fn the_sweep_removes_only_stale_temporary_files_of_this_apps_own_naming() {
        let t = TempDir::new("temp-sweep");
        let roots = t.roots();
        let app = roots.config_file().parent().unwrap().to_owned();
        let old = std::time::SystemTime::now() - STALE_TEMP - std::time::Duration::from_secs(60);
        let make = |path: &Path, stale: bool| {
            put(path, "x");
            if stale {
                std::fs::File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
            }
        };
        let stale = app.join("terminal-tabs.json.4242.7.tmp");
        let nested = app.join("handover").join("abc-00000000000000000001.md.4242.8.tmp");
        // Another window's write under way: just made, so spared.
        let fresh = temp_beside(&app.join("window.ini"));
        let others = [app.join("notes.tmp"), app.join("a.x.7.tmp"), app.join("config.json")];
        make(&stale, true);
        make(&nested, true);
        make(&fresh, false);
        for other in &others {
            make(other, true);
        }
        // Outside the app's folder: never looked at.
        let outside = t.0.join("home").join("terminal-tabs.json.4242.9.tmp");
        make(&outside, true);
        assert_eq!(sweep_app_temp(&roots, STALE_TEMP), 2);
        assert!(!stale.exists() && !nested.exists());
        assert!(fresh.exists(), "a fresh temporary file may be another window's write");
        assert!(others.iter().all(|p| p.exists()) && outside.exists());
        assert_eq!(sweep_app_temp(&TempDir::new("temp-sweep-none").roots(), STALE_TEMP), 0, "no folder yet");
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use crate::{Account, Config, Roots};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A folder of its own under the system's temporary folder, removed when dropped.
    pub(crate) struct TempDir(pub PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> TempDir {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let nanos =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
            let dir = std::env::temp_dir().join(format!("cs-core-{tag}-{}-{n}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        /// A short-path temporary folder for tests that stage paths under the 200 UTF-16 unit
        /// Recycle Bin limit even when `TEMP` is deeply nested (e.g. `test-release-workspace.ps1`).
        pub(crate) fn short(tag: &str) -> TempDir {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            const MAX_ROOT_UTF16: usize = 80;
            let base = std::env::temp_dir().canonicalize().unwrap_or_else(|_| std::env::temp_dir());
            let utf16_len = |p: &Path| {
                let text = p.as_os_str().to_string_lossy();
                text.strip_prefix(r"\\?\").unwrap_or(&text).encode_utf16().count()
            };
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos() & 0xffff);
            let name = format!("{tag}{:x}-{n}-{nanos:x}", std::process::id());
            for ancestor in base.ancestors() {
                if ancestor.parent().is_none() {
                    break;
                }
                let candidate = ancestor.join(&name);
                if utf16_len(&candidate) <= MAX_ROOT_UTF16 && std::fs::create_dir(&candidate).is_ok() {
                    return TempDir(candidate);
                }
            }
            let dir = std::env::temp_dir().join(&name);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        pub(crate) fn roots(&self) -> Roots {
            Roots { home: self.0.join("home"), appdata: self.0.join("appdata") }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A fixture path written the Windows way, as this system spells it: as is on Windows, and
    /// elsewhere without the drive and with `/` (`C:\work\repo` is `/work/repo`).
    pub(crate) fn native(windows: &str) -> String {
        if cfg!(windows) {
            return windows.to_string();
        }
        let rest = match windows.as_bytes() {
            [d, b':', ..] if d.is_ascii_alphabetic() => &windows[2..],
            _ => windows,
        };
        rest.replace('\\', "/")
    }

    /// Writes a file, creating its folders.
    pub(crate) fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A further account's value, with the standard folders under `roots`, without touching the disk.
    pub(crate) fn further(roots: &Roots, slug: &str, name: &str) -> Account {
        let base = roots.accounts_dir().join(slug);
        Account {
            slug: slug.into(),
            name: name.into(),
            color: [1, 2, 3],
            primary: false,
            cli_dir: base.join("cli"),
            desktop_dir: base.join("desktop"),
        }
    }

    /// The default config for `roots` plus further accounts.
    pub(crate) fn config_with(roots: &Roots, further_accounts: &[(&str, &str)]) -> Config {
        let mut config = crate::config::load(roots);
        for (slug, name) in further_accounts {
            config.accounts.push(further(roots, slug, name));
        }
        config
    }

    /// Marks an account as logged in, with a fake `.claude.json` and an empty `.credentials.json`.
    pub(crate) fn log_in(roots: &Roots, account: &Account) {
        put(&account.cli_dir.join(".credentials.json"), "{}");
        put(
            &crate::accounts::claude_json(roots, account),
            r#"{"oauthAccount":{"accountUuid":"u-1","emailAddress":"a@example.invalid","displayName":"A"}}"#,
        );
    }
}
