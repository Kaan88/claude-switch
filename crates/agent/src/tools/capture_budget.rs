use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

pub(super) const COMMAND: u64 = 200_000_000;
pub(super) const FOLDER: u64 = 2_000_000_000;
pub(super) const FREE: u64 = 5_000_000_000;

pub(super) fn lock(dir: &Path) -> io::Result<File> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(".quota"))?;
    file.lock()?;
    Ok(file)
}

pub(super) fn name_is_capture(name: &str) -> bool {
    name.strip_prefix("bash-").and_then(|s| s.strip_suffix(".log")).is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
}

pub(super) fn lease(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().read(true).write(true).create_new(true).open(path.with_extension("active"))?;
    file.lock()?;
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

pub(super) fn reserve(root: &Path, growth: u64, free: u64, limit: u64, floor: u64) -> io::Result<()> {
    if free.saturating_sub(growth) < floor {
        return Err(io::Error::other("less than 5 GB of free disk space"));
    }

    let mut files = Vec::<(_, PathBuf, u64)>::new();
    for path in logs(root)? {
        let meta = fs::metadata(&path)?;
        files.push((meta.modified()?, path, meta.len()));
    }
    let mut used = files.iter().map(|(_, _, len)| len).sum::<u64>();
    if used.saturating_add(growth) <= limit {
        return Ok(());
    }
    files.sort_unstable();
    for (_, path, len) in files {
        if remove_finished(&path)? {
            used -= len;
            if used.saturating_add(growth) <= limit {
                return Ok(());
            }
        }
    }
    Err(io::Error::other("the command output folder has reached its 2 GB limit"))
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
