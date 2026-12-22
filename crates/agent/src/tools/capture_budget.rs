use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) const COMMAND: u64 = 200_000_000;
pub(super) const FOLDER: u64 = 2_000_000_000;
pub(super) const FREE: u64 = 5_000_000_000;
const RECOUNT_BYTES: u64 = 16 * 1024 * 1024;
/// How long a caller waits for the cache's lock. Every Switch process shares it, so a command goes
/// on without its saved log rather than wait longer.
pub(super) const LOCK_WAIT: Duration = Duration::from_secs(2);

/// The cache's lock, or `WouldBlock` once [`LOCK_WAIT`] has passed. Never held over a scan.
pub(super) fn lock(dir: &Path) -> io::Result<File> {
    let shared = super::capture::quota_root(dir);
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(shared.join(".quota-v2"))?;
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "the command output cache is busy"));
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

pub(super) fn name_is_capture(name: &str) -> bool {
    name.strip_prefix("bash-")
        .or_else(|| name.strip_prefix("ledger-"))
        .and_then(|s| s.strip_suffix(".log"))
        .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
}

pub(super) fn lease(path: &Path) -> io::Result<File> {
    // Under the quota lock, a leftover sidecar can be reused only if its owner is gone.
    let file =
        OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path.with_extension("active"))?;
    file.try_lock()?;
    Ok(file)
}

/// Call with the folder's quota lock held so a new capture cannot race eviction.
pub(super) fn remove_finished(path: &Path) -> io::Result<bool> {
    let lease_path = path.with_extension("active");
    let lease = match OpenOptions::new().read(true).write(true).open(&lease_path) {
        Ok(file) => match file.try_lock() {
            Ok(()) => Some(file),
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Error(error)) => return Err(error),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    drop(lease);
    let _ = fs::remove_file(lease_path);
    Ok(true)
}

pub(super) fn logs(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        let entries = match fs::read_dir(&dir) {
            Err(error) if dir != root && error.kind() == io::ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let kind = match entry.file_type() {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                kind => kind?,
            };
            if kind.is_file() && name.to_str().is_some_and(name_is_capture) {
                files.push(entry.path());
            } else if kind.is_dir()
                && name
                    .to_str()
                    .and_then(|s| s.strip_prefix("session-"))
                    .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
            {
                dirs.push(entry.path());
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
pub(super) fn reserve(root: &Path, growth: u64, free: u64, limit: u64, floor: u64) -> io::Result<()> {
    if free.saturating_sub(growth) < floor {
        return Err(io::Error::other("less than 5 GB of free disk space"));
    }

    recount([root.to_owned()], growth, limit).map(|_| ())
}

/// Counts and makes room in one go, for a caller that holds the lock.
#[cfg(test)]
fn recount(roots: impl IntoIterator<Item = PathBuf>, growth: u64, limit: u64) -> io::Result<u64> {
    evict(scan(roots)?, growth, limit)
}

/// The logs of one scan: when each was last written, its names and its size.
type Scanned = Vec<(SystemTime, Vec<PathBuf>, u64)>;

#[cfg(test)]
thread_local! {
    /// Runs in the middle of a scan of this thread.
    static SCANNING: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}

/// Lists and measures every log, without the lock: a large cache takes seconds.
fn scan(roots: impl IntoIterator<Item = PathBuf>) -> io::Result<Scanned> {
    let mut listed = Vec::new();
    for root in roots {
        listed.extend(logs(&root)?);
    }
    #[cfg(test)]
    SCANNING.with_borrow(|hook| {
        if let Some(hook) = hook {
            hook();
        }
    });
    measure(listed)
}

/// A log can go after it was listed (evicted, or discarded as empty): it takes no room, and must
/// not fail the write that asked.
fn measure(listed: Vec<PathBuf>) -> io::Result<Scanned> {
    let mut files = Vec::<(_, Vec<PathBuf>, u64)>::new();
    let mut links = std::collections::HashMap::new();
    for path in listed {
        // A busy cache can contain more archives than the process fd limit.
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&path).map(|metadata| (metadata.dev(), metadata.ino()))
        };
        #[cfg(not(unix))]
        let identity = same_file::Handle::from_path(&path);
        match identity {
            Ok(identity) => links.entry(identity).or_insert_with(Vec::new).push(path),
            Err(_) if !path.exists() => {}
            Err(error) => return Err(error),
        }
    }
    for paths in links.into_values() {
        match fs::metadata(&paths[0]) {
            Ok(meta) => files.push((meta.modified()?, paths, meta.len())),
            Err(_) if !paths[0].exists() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(files)
}

/// Removes finished logs, oldest first, until `growth` fits beside what is left; what is left is
/// returned. Call with the lock held: a new capture cannot race the removal, and one in use
/// holds its lease and is kept.
fn evict(mut files: Scanned, growth: u64, limit: u64) -> io::Result<u64> {
    let mut used = files.iter().map(|(_, _, len)| len).sum::<u64>();
    if used.saturating_add(growth) <= limit {
        return Ok(used);
    }
    files.sort_unstable();
    for (_, paths, len) in files {
        let mut gone = true;
        for path in paths {
            gone &= remove_finished(&path)?;
        }
        if gone {
            used -= len;
            if used.saturating_add(growth) <= limit {
                return Ok(used);
            }
        }
    }
    Err(io::Error::other("the command output folder has reached its 2 GB limit"))
}

/// The locked counter is shared by every process using the cache. Charge growth
/// before writing so an interrupted writer can only overcount until the next scan.
pub(super) fn grow<T>(root: &Path, path: &Path, growth: u64, write: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    grow_with_free(root, path, growth, || free_space(root), write)
}

fn grow_with_free<T>(
    root: &Path,
    path: &Path,
    growth: u64,
    free: impl FnOnce() -> io::Result<u64>,
    write: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let mut quota = lock(root)?;
    if free()?.saturating_sub(growth) < FREE {
        return Err(io::Error::other("less than 5 GB of free disk space"));
    }
    let state = read_state(&mut quota);
    let cached = state.is_some();
    let [mut used, mut bytes, mut checked] = state.unwrap_or_default();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    if !cached || bytes >= RECOUNT_BYTES || now.saturating_sub(checked) >= 60 || used.saturating_add(growth) > FOLDER {
        let mut roots = vec![root.to_owned()];
        if root.file_name().and_then(|s| s.to_str()).is_some_and(|name| name.starts_with(super::capture::OUTPUT_DIR)) {
            for other in super::capture::existing_roots() {
                if !roots.contains(&other) {
                    roots.push(other);
                }
            }
        }
        // Claimed, so that no one else scans for the same reason meanwhile.
        if cached {
            write_state(&mut quota, [used, 0, now])?;
        }
        drop(quota);
        let scanned = scan(roots)?;
        quota = lock(root)?;
        // What was charged during the scan may be in it or not: charging it twice errs safely.
        let meanwhile = read_state(&mut quota).map_or(0, |state| state[0].saturating_sub(used));
        used = evict(scanned, growth.saturating_add(meanwhile), FOLDER)?.saturating_add(meanwhile);
        (bytes, checked) = (0, now);
    }
    let size_before = fs::metadata(path)?.len();
    let mut save = |total: u64| write_state(&mut quota, [total, bytes.saturating_add(growth), checked]);
    save(used.saturating_add(growth))?;
    let result = write();
    let size_after = fs::metadata(path)?.len();
    save(used.saturating_sub(size_before).saturating_add(size_after))?;
    result
}

/// The bytes used, those written since they were counted, and when they were.
fn read_state(quota: &mut File) -> Option<[u64; 3]> {
    let mut state = [0; 24];
    quota.rewind().ok()?;
    quota.read_exact(&mut state).ok()?;
    let count = |at| u64::from_le_bytes(state[at..at + 8].try_into().unwrap());
    Some([count(0), count(8), count(16)])
}

fn write_state(quota: &mut File, values: [u64; 3]) -> io::Result<()> {
    quota.rewind()?;
    let mut state = [0; 24];
    for (slot, value) in state.as_chunks_mut::<8>().0.iter_mut().zip(values) {
        *slot = value.to_le_bytes();
    }
    quota.write_all(&state)
}

#[cfg(unix)]
pub(super) fn free_space(dir: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let path = CString::new(dir.as_os_str().as_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is NUL-terminated and statvfs initializes stats on success.
    unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let stats = stats.assume_init();
        Ok(u64::try_from(u128::from(stats.f_bavail) * u128::from(stats.f_frsize)).unwrap_or(u64::MAX))
    }
}

#[cfg(windows)]
pub(super) fn free_space(dir: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt as _;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    // SAFETY: path is NUL-terminated and available is writable for the duration of the call.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, null_mut(), null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_that_goes_between_listing_and_counting_fails_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let [kept, gone] = [(); 2].map(|()| dir.path().join(format!("bash-{}.log", uuid::Uuid::new_v4())));
        fs::write(&kept, "12345").unwrap();
        assert_eq!(evict(measure(vec![kept.clone(), gone.clone()]).unwrap(), 1, 100).unwrap(), 5);
        assert!(remove_finished(&gone).unwrap());
    }

    #[test]
    fn a_large_cache_is_scanned_without_the_lock_and_keeps_its_limit_and_what_is_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_owned();
        let log = |folder: &Path| folder.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        for _ in 0..2000 {
            let folder = root.join(format!("session-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&folder).unwrap();
            fs::write(log(&folder), "x").unwrap();
        }
        // Older than all of them, and as large as the folder may be: one is in use, one is not.
        let [used, finished] = [(); 2].map(|()| {
            let path = log(&root);
            let file = File::create(&path).unwrap();
            file.set_len(FOLDER / 2).unwrap();
            file.set_modified(UNIX_EPOCH).unwrap();
            path
        });
        let pin = lease(&used).unwrap();
        let written = log(&root);
        File::create(&written).unwrap();
        let free = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (seen, shared) = (free.clone(), root.clone());
        SCANNING.set(Some(Box::new(move || {
            seen.store(lock(&shared).is_ok(), std::sync::atomic::Ordering::SeqCst);
        })));
        let write = || OpenOptions::new().append(true).open(&written)?.write_all(b"y");
        grow_with_free(&root, &written, 1, || Ok(u64::MAX), write).unwrap();
        SCANNING.set(None);
        assert!(free.load(std::sync::atomic::Ordering::SeqCst), "the lock was held during the scan");
        assert!(used.exists() && !finished.exists(), "in use: kept; finished and oldest: evicted");
        let total = read_state(&mut lock(&root).unwrap()).unwrap()[0];
        assert!(total <= FOLDER, "{total}");
        drop(pin);
    }

    #[test]
    fn a_held_lock_is_given_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let _held = lock(dir.path()).unwrap();
        let start = Instant::now();
        assert_eq!(lock(dir.path()).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(start.elapsed() >= LOCK_WAIT && start.elapsed() < LOCK_WAIT * 5, "{:?}", start.elapsed());
    }

    #[test]
    fn reclaim_only_an_unlocked_copy_lease() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.log");
        let _quota = lock(dir.path()).unwrap();
        let pin = lease(&path).unwrap();
        assert!(lease(&path).is_err());
        drop(pin);
        assert!(lease(&path).is_ok());
    }

    #[test]
    fn linked_archives_cost_one_quota_charge() {
        let dir = tempfile::tempdir().unwrap();
        let name = || dir.path().join(format!("ledger-{}.log", uuid::Uuid::new_v4()));
        let (a, b) = (name(), name());
        fs::write(&a, [0; 8]).unwrap();
        fs::hard_link(&a, &b).unwrap();
        assert_eq!(recount([dir.path().to_owned()], 0, 8).unwrap(), 8);
        assert!(a.exists() && b.exists());
    }
    #[test]
    fn a_recount_evicts_across_both_output_roots() {
        let primary = tempfile::tempdir().unwrap();
        let fallback = tempfile::tempdir().unwrap();
        let old = primary.path().join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        let new = fallback.path().join(format!("ledger-{}.log", uuid::Uuid::new_v4()));
        fs::write(&old, [0; 8]).unwrap();
        File::options().write(true).open(&old).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        fs::write(&new, [0; 8]).unwrap();
        assert_eq!(recount([primary.path().to_owned(), fallback.path().to_owned()], 1, 16).unwrap(), 8);
        assert!(!old.exists() && new.exists());
    }

    #[test]
    fn shared_quota_reuses_its_count_until_recount_is_due() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let first = root.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        let external = root.join(format!("ledger-{}.log", uuid::Uuid::new_v4()));
        File::create(&first).unwrap();
        let write = || OpenOptions::new().append(true).open(&first)?.write_all(b"x");
        let count = || {
            let state = fs::read(root.join(".quota-v2")).unwrap();
            u64::from_le_bytes(state[..8].try_into().unwrap())
        };
        let free = || Ok(u64::MAX);
        grow_with_free(root, &first, 1, free, write).unwrap();
        fs::write(external, b"abc").unwrap();
        grow_with_free(root, &first, 1, free, write).unwrap();
        assert_eq!(count(), 2);
        let mut quota = lock(root).unwrap();
        quota.seek(io::SeekFrom::Start(8)).unwrap();
        quota.write_all(&RECOUNT_BYTES.to_le_bytes()).unwrap();
        drop(quota);
        grow_with_free(root, &first, 1, free, write).unwrap();
        assert_eq!(count(), 6);
    }
}
