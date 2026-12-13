//! Drives and their free space, for the build output's rows.

use std::path::{Path, PathBuf};

/// A drive (Windows) or mounted file system (elsewhere).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// `D:\`, or the mount point.
    pub root: PathBuf,
    pub free: u64,
    pub total: u64,
}

/// The drive `path` is on: its drive letter or share (Windows), or the mount point of the file
/// system that holds it (elsewhere). A path that cannot be read gives its first component.
pub fn drive_of(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::path::Component;
        let mut root = PathBuf::new();
        for c in path.components() {
            match c {
                Component::Prefix(_) | Component::RootDir => root.push(c.as_os_str()),
                _ => break,
            }
        }
        root
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let path = path.ancestors().find_map(|p| std::fs::canonicalize(p).ok()).unwrap_or_else(|| path.to_owned());
        let Ok(dev) = std::fs::metadata(&path).map(|m| m.dev()) else { return PathBuf::from("/") };
        let mut root = path.as_path();
        while let Some(parent) = root.parent() {
            if std::fs::metadata(parent).map(|m| m.dev()).ok() != Some(dev) {
                break;
            }
            root = parent;
        }
        root.to_owned()
    }
    #[cfg(not(any(windows, unix)))]
    {
        path.ancestors().last().unwrap_or(path).to_owned()
    }
}

/// The free (for this user) and total space of the drive at `root`; `None` when not readable.
pub fn space(root: &Path) -> Option<Drive> {
    let (free, total) = free_total(root)?;
    Some(Drive { root: root.to_owned(), free, total })
}

#[cfg(windows)]
fn free_total(root: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    let (mut free, mut total, mut all_free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is NUL-terminated; the three outputs are u64s that outlive the call.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut all_free) } != 0;
    ok.then_some((free, total))
}

// The field types differ between systems (u32 on macOS, u64 on Linux).
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn free_total(root: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt as _;
    let c = std::ffi::CString::new(root.as_os_str().as_bytes()).ok()?;
    // SAFETY: zeroed is a valid `statvfs`; `c` is NUL-terminated and outlives the call.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: as above; `stat` is written by the call.
    if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let unit = stat.f_frsize as u64;
    Some((stat.f_bavail as u64 * unit, stat.f_blocks as u64 * unit))
}

#[cfg(not(any(windows, unix)))]
fn free_total(_: &Path) -> Option<(u64, u64)> {
    None
}
