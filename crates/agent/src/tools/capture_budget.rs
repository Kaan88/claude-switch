use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

pub(super) const COMMAND: u64 = 200_000_000;
pub(super) const FOLDER: u64 = 2_000_000_000;
pub(super) const FREE: u64 = 5_000_000_000;
const RECOUNT_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn lock(dir: &Path) -> io::Result<File> {
    let shared = super::capture::quota_root(dir);
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(shared.join(".quota-v2"))?;
    file.lock()?;
    Ok(file)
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
    fs::remove_file(path)?;
    drop(lease);
    let _ = fs::remove_file(lease_path);
    Ok(true)
}

pub(super) fn logs(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut dirs = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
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

fn recount(roots: impl IntoIterator<Item = PathBuf>, growth: u64, limit: u64) -> io::Result<u64> {
    let mut files = Vec::<(_, Vec<PathBuf>, u64)>::new();
    let mut links = std::collections::HashMap::new();
    for root in roots {
        for path in logs(&root)? {
            // A busy cache can contain more archives than the process fd limit.
            #[cfg(unix)]
            let identity = {
                use std::os::unix::fs::MetadataExt;
                let metadata = fs::metadata(&path)?;
                (metadata.dev(), metadata.ino())
            };
            #[cfg(not(unix))]
            let identity = same_file::Handle::from_path(&path)?;
            let group = links.entry(identity).or_insert_with(Vec::new);
            group.push(path);
        }
    }
    for paths in links.into_values() {
        let meta = fs::metadata(&paths[0])?;
        files.push((meta.modified()?, paths, meta.len()));
    }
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
    let mut state = [0; 24];
    let cached = quota.read_exact(&mut state).is_ok();
    let count = |at| u64::from_le_bytes(state[at..at + 8].try_into().unwrap());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let (mut used, mut bytes, mut checked) = (count(0), count(8), count(16));
    if !cached || bytes >= RECOUNT_BYTES || now.saturating_sub(checked) >= 60 || used.saturating_add(growth) > FOLDER {
        let mut roots = vec![root.to_owned()];
        if root.file_name().and_then(|s| s.to_str()).is_some_and(|name| name.starts_with(super::capture::OUTPUT_DIR)) {
            for other in super::capture::existing_roots() {
                if !roots.contains(&other) {
                    roots.push(other);
                }
            }
        }
        used = recount(roots, growth, FOLDER)?;
        bytes = 0;
        checked = now;
    }
    let size_before = fs::metadata(path)?.len();
    let mut save = |total: u64| -> io::Result<()> {
        quota.rewind()?;
        let mut state = [0; 24];
        for (slot, value) in state.as_chunks_mut::<8>().0.iter_mut().zip([total, bytes.saturating_add(growth), checked])
        {
            *slot = value.to_le_bytes();
        }
        quota.write_all(&state)
    };
    save(used.saturating_add(growth))?;
    let result = write();
    let size_after = fs::metadata(path)?.len();
    save(used.saturating_sub(size_before).saturating_add(size_after))?;
    result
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
