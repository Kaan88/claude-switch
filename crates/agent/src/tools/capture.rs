//! Local disk capture and bounded previews, adapted from OpenCode c3a0e3dea16b
//! (packages/core/src/shell/capture.ts and tool-output.ts, MIT, copyright 2025 opencode).
//! See tools/notice-assets/opencode-mit.txt.

use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

const BYTES: usize = 50 * 1024;
const LINES: usize = 2_000;
const FILTER_BYTES: u64 = 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(7 * 24 * 3600);

pub(super) struct Capture {
    file: File,
    path: PathBuf,
    size: u64,
    read: u64,
    failure: Option<io::Error>,
}

impl Capture {
    pub fn new(cx: &super::Context) -> io::Result<Self> {
        let dir = directory()?;
        if cx.is_private(&dir) {
            return Err(io::Error::other("command output folder is inside Switch settings"));
        }
        static SWEEPER: OnceLock<()> = OnceLock::new();
        SWEEPER.get_or_init(|| {
            sweep(&dir);
            let dir = dir.clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                    sweep(&dir);
                }
            });
        });
        let path = dir.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        Ok(Self { file: private_file(&path)?, path, size: 0, read: 0, failure: None })
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if self.failure.is_none() {
            match self.file.seek(SeekFrom::Start(self.size)).and_then(|_| self.file.write_all(bytes)) {
                Ok(()) => self.size += bytes.len() as u64,
                Err(error) => self.failure = Some(error),
            }
        }
    }

    pub fn preview(&mut self, unread: bool, consume: bool, filter: Option<&regex::Regex>) -> String {
        let start = if unread { self.read } else { 0 };
        let result = self.preview_from(start, filter);
        if consume && result.is_ok() {
            self.read = self.size;
        }
        let mut text = result.unwrap_or_else(|e| format!("[Command output could not be read: {e}]"));
        if let Some(error) = &self.failure {
            text.push_str(&format!("\n[Command output could not all be saved: {error}]"));
        }
        text
    }

    fn bytes(&mut self, start: u64, len: usize) -> io::Result<Vec<u8>> {
        self.file.seek(SeekFrom::Start(start))?;
        let mut bytes = vec![0; len];
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn preview_from(&mut self, start: u64, filter: Option<&regex::Regex>) -> io::Result<String> {
        let size = self.size - start;
        if let Some(filter) = filter {
            let keep = size.min(FILTER_BYTES);
            let bytes = self.bytes(self.size - keep, keep as usize)?;
            let filtered = String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|line| filter.is_match(line))
                .collect::<Vec<_>>()
                .join("\n");
            let mut text = if filtered.len() <= BYTES && line_count(filtered.as_bytes()) <= LINES {
                filtered
            } else {
                let bytes = filtered.as_bytes();
                retain_ends(
                    bytes,
                    &bytes[bytes.len() - tail_bytes(bytes.len() as u64)..],
                    bytes.len() as u64,
                    &self.path,
                )
            };
            if keep < size {
                let path = super::shown(&self.path);
                text.push_str(&format!("\n[Filter searched the latest 1 MiB. Full command output saved to {path}]"));
            }
            return Ok(text);
        }
        let head = self.bytes(start, size.min(BYTES as u64) as usize)?;
        if size <= BYTES as u64 && line_count(&head) <= LINES {
            let text = String::from_utf8_lossy(&head);
            if text.len() <= BYTES {
                return Ok(text.into_owned());
            }
        }
        // Each end gets half of both budgets. Extra bytes let us find UTF-8 boundaries.
        let tail_len = tail_bytes(size);
        let tail = self.bytes(self.size - tail_len as u64, tail_len)?;
        Ok(retain_ends(&head, &tail, size, &self.path))
    }
}

fn tail_bytes(size: u64) -> usize {
    (size / 2).min((BYTES / 2) as u64) as usize + 3
}

fn retain_ends(head: &[u8], tail: &[u8], size: u64, path: &Path) -> String {
    let h = start_end(head, BYTES / 2, LINES / 2);
    let t = end_start(tail, 3, LINES / 2);
    let cut = size - h as u64 - (tail.len() - t) as u64;
    let path = super::shown(path);
    let start = String::from_utf8_lossy(&head[..h]);
    let end = String::from_utf8_lossy(&tail[t..]);
    let start = &start[..start.floor_char_boundary(start.len().min(BYTES / 2))];
    let end = &end[end.ceil_char_boundary(end.len().saturating_sub(BYTES / 2))..];
    format!("{start}\n\n[{cut} bytes cut; full command output saved to {path}]\n\n{end}")
}

fn line_count(bytes: &[u8]) -> usize {
    bytes.strip_suffix(b"\n").unwrap_or(bytes).iter().filter(|&&b| b == b'\n').count() + usize::from(!bytes.is_empty())
}

fn start_end(bytes: &[u8], bound: usize, lines: usize) -> usize {
    let bound = bound.min(bytes.len() / 2);
    let mut breaks = bytes[..bound].iter().enumerate().filter(|&(_, &b)| b == b'\n');
    let mut last = 0;
    for _ in 0..lines {
        let Some((i, _)) = breaks.next() else {
            return if last > bound / 2 {
                last
            } else {
                (0..=bound).rev().find(|&i| !continuation(bytes[i])).unwrap_or(0)
            };
        };
        last = i + 1;
    }
    last
}

fn end_start(bytes: &[u8], from: usize, lines: usize) -> usize {
    let end = bytes.len() - usize::from(bytes.ends_with(b"\n"));
    let mut breaks = (from - 1..end).rev().filter(|&i| bytes[i] == b'\n');
    let mut last = bytes.len();
    for _ in 0..lines {
        let Some(i) = breaks.next() else {
            return if last - from < (bytes.len() - from) / 2 {
                last
            } else {
                (from..bytes.len()).find(|&i| !continuation(bytes[i])).unwrap_or(bytes.len())
            };
        };
        last = i + 1;
    }
    last
}

fn continuation(b: u8) -> bool {
    b & 0xc0 == 0x80
}

fn directory() -> io::Result<PathBuf> {
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
        // SAFETY: geteuid has no arguments and reads the current process identity.
        let uid = unsafe { libc::geteuid() };
        let dir = std::env::temp_dir().join(format!("claude-switch-output-{uid}"));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(&dir)?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(io::Error::other("command output folder is not private"));
        }
        dir
    };
    #[cfg(windows)]
    let dir = {
        let dir = std::env::temp_dir().join("claude-switch-output");
        fs::create_dir_all(&dir)?;
        dir
    };
    fs::canonicalize(dir)
}

fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let owned = name
            .to_str()
            .and_then(|s| s.strip_prefix("bash-")?.strip_suffix(".log"))
            .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok());
        if owned
            && entry.metadata().is_ok_and(|m| {
                m.is_file()
                    && m.modified().ok().and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age >= RETENTION)
            })
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(unix)]
fn private_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new().create_new(true).read(true).write(true).mode(0o600).open(path)
}

#[cfg(windows)]
fn private_file(path: &Path) -> io::Result<File> {
    use std::os::windows::{ffi::OsStrExt as _, io::FromRawHandle as _};
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let filename: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // Protected DACL giving access only to the owner. Set it at creation, before writing.
    let sddl: Vec<u16> = "D:P(A;;GA;;;OW)\0".encode_utf16().collect();
    let mut descriptor = null_mut();
    // SAFETY: all inputs are live and NUL-terminated; the descriptor is freed once after use.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            filename.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        let error = io::Error::last_os_error();
        LocalFree(descriptor);
        if handle == INVALID_HANDLE_VALUE { Err(error) } else { Ok(File::from_raw_handle(handle)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_expired_capture_files_are_swept() {
        let dir = std::env::temp_dir().join(format!("cs-sweep-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let expired = dir.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        let recent = dir.join(format!("bash-{}.log", uuid::Uuid::new_v4()));
        let unrelated = dir.join("unrelated.log");
        let old = SystemTime::now() - RETENTION - Duration::from_secs(3600);
        File::create(&expired).unwrap().set_modified(old).unwrap();
        File::create(&unrelated).unwrap().set_modified(old).unwrap();
        fs::write(&recent, "recent").unwrap();
        sweep(&dir);
        assert!(!expired.exists());
        assert!(recent.exists() && unrelated.exists());
        for path in [recent, unrelated] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
