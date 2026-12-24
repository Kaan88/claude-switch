//! One-writer lock checks for native agent session transcripts.
//!
//! Matches `claude_switch_agent::history::LockedWriter`: locks byte `1 << 30` on Windows (leaving
//! the owner hint at offset 0 readable) and uses `File::try_lock` on Unix on the `<session>.lock`
//! sidecar. The lock file is never unlinked so two processes cannot lock different inodes.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

/// Maximum byte length of a native session id.
pub const MAX_ID_LEN: usize = 256;

/// Valid native session id: starts with `ses_`, non-empty suffix, bounded, ASCII alphanumeric plus
/// `_` and `-`. Never accepts Claude UUIDs or arbitrary filenames.
pub fn valid_native_id(id: &str) -> bool {
    id.starts_with("ses_")
        && id.len() > 4
        && id.len() <= MAX_ID_LEN
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Exclusive writer lock held over a native transcript's `.lock` sidecar.
pub struct NativeLock {
    _file: File,
}

#[cfg(not(windows))]
impl Drop for NativeLock {
    fn drop(&mut self) {
        let _ = self._file.unlock();
    }
}

/// Maps a lock error from `lock_file` into a user-facing refusal. Always fails closed when
/// locking is unavailable (e.g. `Unsupported` or `ENOLCK`) so destructive operations never proceed
/// without an exclusive writer lock.
fn map_lock_error(error: &io::Error, file: &mut File) -> String {
    if error.kind() == io::ErrorKind::WouldBlock {
        let owner = read_owner(file);
        let detail = if owner.is_empty() { String::new() } else { format!(" ({owner})") };
        format!("This session is in use by another writer{detail}. Close it there first.")
    } else if locking_unsupported(error) {
        "File locking is not available on this filesystem; cannot safely modify or delete this session.".into()
    } else {
        format!("Could not lock the session: {error}. Nothing was changed.")
    }
}

/// Acquires the exclusive writer lock for `transcript` without blocking. Returns an error naming
/// the current lock owner when another writer holds it, or refusing if locking is unavailable.
pub fn try_lock(transcript: &Path) -> Result<NativeLock, String> {
    let sidecar = transcript.with_extension("lock");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&sidecar)
        .map_err(|e| format!("Could not open the session lock: {e}. Nothing was changed."))?;
    match lock_file(&file) {
        Ok(()) => Ok(NativeLock { _file: file }),
        Err(e) => Err(map_lock_error(&e, &mut file)),
    }
}

/// Where the headless program keeps its sessions, in [`headless_folder`].
pub const SESSIONS: &str = "sessions";
/// Where it notes, while it runs, a session kept in another folder (`--session-dir`): a lock and a
/// first line of the same form, so that Housekeeping sees every headless agent.
pub const ELSEWHERE: &str = "elsewhere";

/// The headless program's own folder.
pub fn headless_folder() -> Option<std::path::PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")?
    } else if cfg!(target_os = "macos") {
        var("HOME")?.join("Library").join("Application Support")
    } else {
        var("XDG_STATE_HOME").or_else(|| Some(var("HOME")?.join(".local").join("state")))?
    };
    Some(base.join("claude-switch-headless"))
}

/// [`lock_state`], with a lock that cannot be tried counting as free.
pub fn lock_owner(transcript: &Path) -> Option<String> {
    lock_state(transcript).ok().flatten()
}

/// Non-intrusive probe: if `<transcript>.lock` already exists and another writer holds the lock,
/// returns the owner hint (or an empty string if none was written). Never creates a lock file. An
/// error when the lock cannot be tried, which says nothing about a writer.
pub fn lock_state(transcript: &Path) -> io::Result<Option<String>> {
    let sidecar = transcript.with_extension("lock");
    let mut file = match OpenOptions::new().read(true).write(true).open(&sidecar) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match lock_file(&file) {
        Ok(()) => {
            #[cfg(not(windows))]
            let _ = file.unlock();
            Ok(None)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(Some(read_owner(&mut file))),
        Err(e) => Err(e),
    }
}

fn read_owner(file: &mut File) -> String {
    let mut owner = String::new();
    let _ = file.take(256).read_to_string(&mut owner);
    owner.trim().to_owned()
}

fn writer_busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "This session is open for writing elsewhere.")
}

#[cfg(not(windows))]
fn lock_file(file: &File) -> io::Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(writer_busy()),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(windows)]
fn lock_file(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
    let mut at = OVERLAPPED {
        Anonymous: OVERLAPPED_0 { Anonymous: OVERLAPPED_0_0 { Offset: 0, OffsetHigh: 1 << 30 } },
        ..OVERLAPPED::default()
    };
    // SAFETY: the file handle is live, synchronous, and owns the lock until it closes.
    if unsafe {
        LockFileEx(file.as_raw_handle(), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, 1, 0, &mut at)
    } != 0
    {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) { Err(writer_busy()) } else { Err(error) }
}

fn locking_unsupported(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    if matches!(error.raw_os_error(), Some(libc::ENOLCK | libc::ENOSYS)) {
        return true;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        if matches!(error.raw_os_error().map(|e| e as u32), Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_native_id_requires_ses_prefix_and_rejects_uuids() {
        assert!(valid_native_id("ses_abc123"));
        assert!(!valid_native_id("ses_"));
        assert!(!valid_native_id("11111111-2222-4333-8444-555555555555"));
        assert!(!valid_native_id("../ses_escape"));
    }

    #[test]
    fn unsupported_lock_errors_fail_closed() {
        let dir = crate::util::testing::TempDir::new("native-lock-unsupported");
        let path = dir.0.join("ses_x.lock");
        let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).unwrap();
        let err = io::Error::new(io::ErrorKind::Unsupported, "no locks");
        let msg = map_lock_error(&err, &mut f);
        assert!(msg.contains("locking is not available"), "unexpected message: {msg}");
        #[cfg(unix)]
        {
            let enolck = io::Error::from_raw_os_error(libc::ENOLCK);
            assert!(map_lock_error(&enolck, &mut f).contains("locking is not available"));
        }
    }
}
