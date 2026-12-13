//! Same-directory renames with no replacement and no link traversal.

use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::is_reparse;

pub(super) struct Directory {
    pub path: PathBuf,
    #[cfg(windows)]
    _parents: Vec<File>,
    #[cfg(unix)]
    handle: File,
}

impl Directory {
    pub fn open(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return Err(io::Error::other("Project path is not absolute and direct"));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            };
            let mut parents = Vec::new();
            for parent in path.ancestors().collect::<Vec<_>>().into_iter().rev().filter(|p| p.is_absolute()) {
                let file = File::options()
                    // A metadata-only open does not enforce delete sharing. Hold each ancestor
                    // open for directory reads so it cannot be renamed while resolving child paths.
                    .access_mode(FILE_LIST_DIRECTORY)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(parent)?;
                let meta = file.metadata()?;
                if !meta.is_dir() || is_reparse(&meta) {
                    return Err(io::Error::other("Project directories must be plain directories"));
                }
                parents.push(file);
            }
            Ok(Self { path: path.canonicalize()?, _parents: parents })
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut handle = File::options().read(true).custom_flags(libc::O_DIRECTORY).open("/")?;
            for part in path.components() {
                if let Component::Normal(part) = part {
                    handle = open_at(&handle, part, libc::O_DIRECTORY)?;
                }
            }
            Ok(Self { path: path.components().collect(), handle })
        }
    }

    pub fn open_file(&self, name: &str) -> io::Result<File> {
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{
                DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
            };
            File::options()
                .access_mode(FILE_GENERIC_READ | DELETE)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(self.path.join(name))?
        };
        #[cfg(unix)]
        let file = open_at(&self.handle, name.as_ref(), libc::O_NONBLOCK)?;
        let meta = file.metadata()?;
        if !meta.is_file() || is_reparse(&meta) {
            return Err(io::Error::other("The transcript must be a plain file"));
        }
        Ok(file)
    }

    #[cfg(unix)]
    pub fn rename(&self, file: &File, from: &str, to: &str) -> io::Result<()> {
        use std::ffi::CString;
        use std::os::fd::AsRawFd as _;
        if identity(&self.open_file(from)?)? != identity(file)? {
            return Err(io::Error::other("The transcript name now refers to another file"));
        }
        let fd = self.handle.as_raw_fd();
        let from = CString::new(from)?;
        let to = CString::new(to)?;
        // SAFETY: both names are NUL-terminated and relative to the live directory handle.
        #[cfg(target_os = "linux")]
        let result = unsafe { libc::renameat2(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_NOREPLACE) };
        // SAFETY: same directory handle and valid names; RENAME_EXCL refuses an occupied name.
        #[cfg(target_os = "macos")]
        let result = unsafe { libc::renameatx_np(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_EXCL) };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let result = {
            let _ = (fd, from, to);
            return Err(io::Error::new(io::ErrorKind::Unsupported, "No no-overwrite rename on this platform"));
        };
        if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    #[cfg(windows)]
    pub fn rename(&self, file: &File, _from: &str, to: &str) -> io::Result<()> {
        use std::mem::{offset_of, size_of};
        use std::os::windows::{ffi::OsStrExt as _, io::AsRawHandle as _};
        use std::ptr;
        use windows_sys::Win32::Storage::FileSystem::{FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle};

        let name: Vec<u16> = self.path.join(to).as_os_str().encode_wide().chain([0]).collect();
        let offset = offset_of!(FILE_RENAME_INFO, FileName);
        let size = offset + size_of_val(name.as_slice());
        let mut buffer = vec![FILE_RENAME_INFO::default(); size.div_ceil(size_of::<FILE_RENAME_INFO>())];
        buffer[0].FileNameLength = (size_of_val(name.as_slice()) - size_of::<u16>()) as u32;
        let header = buffer.as_mut_ptr();
        // SAFETY: the buffer is aligned, includes the terminated absolute name and lives for the
        // call. Zero ReplaceIfExists requests no replacement. The verified handle is still live.
        unsafe {
            ptr::copy_nonoverlapping(name.as_ptr(), header.cast::<u8>().add(offset).cast::<u16>(), name.len());
            if SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfo, header.cast(), size as u32) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
pub(super) fn identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is live and info is writable for the duration of the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(info.dwVolumeSerialNumber), (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)))
}

#[cfg(unix)]
fn open_at(dir: &File, name: &std::ffi::OsStr, flags: libc::c_int) -> io::Result<File> {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    use std::os::unix::ffi::OsStrExt as _;
    let name = std::ffi::CString::new(name.as_bytes())?;
    // SAFETY: the directory handle and terminated relative name remain live for openat.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat supplied a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}
