//! Same-directory renames with no replacement and no link traversal.

use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::is_reparse;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(super) enum FileIdentity {
    Windows { volume: u64, id: [u8; 16] },
    Unix { device: u64, inode: u64 },
}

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
        self.open_transcript(name, true)
    }

    pub fn read_file(&self, name: &str) -> io::Result<File> {
        self.open_transcript(name, false)
    }

    #[cfg(windows)]
    pub fn open_for_recycle_check(&self, name: &str) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };
        let file = File::options()
            .access_mode(FILE_GENERIC_READ)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(name))?;
        let meta = file.metadata()?;
        if !meta.is_file() || is_reparse(&meta) {
            return Err(io::Error::other("The transcript must be a plain file"));
        }
        Ok(file)
    }

    #[cfg(windows)]
    pub fn create_private_subdir(&self, name: &str) -> io::Result<Self> {
        let target = self.path.join(name);
        std::fs::create_dir(&target)?;
        match self.open_subdir(name) {
            Ok(dir) => Ok(dir),
            Err(e) => {
                let _ = std::fs::remove_dir(&target);
                Err(e)
            }
        }
    }

    pub fn open_subdir(&self, name: &str) -> io::Result<Self> {
        let target = self.path.join(name);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            };
            let file = File::options()
                .access_mode(FILE_LIST_DIRECTORY)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&target)?;
            let meta = file.metadata()?;
            if !meta.is_dir() || is_reparse(&meta) {
                return Err(io::Error::other("Staging directory must be a plain directory"));
            }
            if final_path(&file)? != target {
                return Err(io::Error::other("Staging directory path did not match"));
            }
            Ok(Self { path: target, _parents: vec![file] })
        }
        #[cfg(unix)]
        {
            let handle = open_at(&self.handle, name.as_ref(), libc::O_DIRECTORY)?;
            Ok(Self { path: target, handle })
        }
    }

    fn open_transcript(&self, name: &str, for_rename: bool) -> io::Result<File> {
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{
                DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            };
            let (access, share) = if for_rename {
                (FILE_GENERIC_READ | DELETE, FILE_SHARE_READ)
            } else {
                (FILE_GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            };
            File::options()
                .access_mode(access)
                .share_mode(share)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(self.path.join(name))?
        };
        #[cfg(unix)]
        let file = {
            let _ = for_rename;
            open_at(&self.handle, name.as_ref(), libc::O_NONBLOCK)?
        };
        let meta = file.metadata()?;
        if !meta.is_file() || is_reparse(&meta) {
            return Err(io::Error::other("The transcript must be a plain file"));
        }
        Ok(file)
    }

    pub fn plain_file_exists(&self, name: &str) -> io::Result<bool> {
        #[cfg(windows)]
        let meta = std::fs::symlink_metadata(self.path.join(name));
        #[cfg(unix)]
        let meta = self.open_file(name).and_then(|file| file.metadata());
        match meta {
            Ok(meta) if meta.is_file() && !is_reparse(&meta) => Ok(true),
            Ok(_) => Err(io::Error::other("The transcript must be a plain file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    #[cfg(unix)]
    pub fn rename(&self, file: &File, from: &str, to: &str) -> io::Result<()> {
        self.rename_from(self, file, from, to)
    }

    #[cfg(unix)]
    pub fn rename_from(&self, from_dir: &Directory, file: &File, from: &str, to: &str) -> io::Result<()> {
        use std::ffi::CString;
        use std::os::fd::AsRawFd as _;
        if identity(&from_dir.open_file(from)?)? != identity(file)? {
            return Err(io::Error::other("The transcript name now refers to another file"));
        }
        let from_fd = from_dir.handle.as_raw_fd();
        let to_fd = self.handle.as_raw_fd();
        let from = CString::new(from)?;
        let to = CString::new(to)?;
        // SAFETY: both names are NUL-terminated and relative to the live directory handles.
        #[cfg(target_os = "linux")]
        let result = unsafe { libc::renameat2(from_fd, from.as_ptr(), to_fd, to.as_ptr(), libc::RENAME_NOREPLACE) };
        // SAFETY: live directory handles and valid names; RENAME_EXCL refuses an occupied name.
        #[cfg(target_os = "macos")]
        let result = unsafe { libc::renameatx_np(from_fd, from.as_ptr(), to_fd, to.as_ptr(), libc::RENAME_EXCL) };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let result = {
            let _ = (from_fd, to_fd, from, to);
            return Err(io::Error::new(io::ErrorKind::Unsupported, "No no-overwrite rename on this platform"));
        };
        if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    #[cfg(windows)]
    pub fn rename(&self, file: &File, _from: &str, to: &str) -> io::Result<()> {
        self.rename_to_path(file, &self.path.join(to))
    }

    #[cfg(windows)]
    pub fn rename_from(&self, _from_dir: &Directory, file: &File, _from: &str, to: &str) -> io::Result<()> {
        self.rename_to_path(file, &self.path.join(to))
    }

    #[cfg(windows)]
    pub fn rename_to_path(&self, file: &File, target: &Path) -> io::Result<()> {
        use std::mem::{offset_of, size_of};
        use std::os::windows::{ffi::OsStrExt as _, io::AsRawHandle as _};
        use std::ptr;
        use windows_sys::Win32::Storage::FileSystem::{FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle};

        let name: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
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
pub(super) fn identity(file: &File) -> io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = file.metadata()?;
    if meta.ino() == 0 {
        return Err(io::Error::other("No reliable inode was returned"));
    }
    Ok(FileIdentity::Unix { device: meta.dev(), inode: meta.ino() })
}

#[cfg(windows)]
pub(super) fn identity(file: &File) -> io::Result<FileIdentity> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx};
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the handle is live and info is writable for the duration of the call.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if info.FileId.Identifier == [0; 16] {
        return Err(io::Error::other("No reliable 128-bit file ID was returned"));
    }
    Ok(FileIdentity::Windows { volume: info.VolumeSerialNumber, id: info.FileId.Identifier })
}

#[cfg(windows)]
pub(super) fn reopen_for_recycle(file: &File) -> io::Result<File> {
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ, ReOpenFile,
    };
    // SAFETY: `file` is a live handle; ReOpenFile opens a new owned handle to the exact same
    // file object while denying write sharing so its bytes cannot change during recycling.
    let handle = unsafe {
        ReOpenFile(
            file.as_raw_handle(),
            FILE_GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            FILE_FLAG_OPEN_REPARSE_POINT,
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `ReOpenFile` returned a valid owned handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

#[cfg(windows)]
pub(super) fn final_path(file: &File) -> io::Result<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::{ffi::OsStringExt as _, io::AsRawHandle as _};
    use windows_sys::Win32::Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW};
    let mut buf = vec![0u16; 260];
    loop {
        // SAFETY: `file` is live and `buf` has capacity `buf.len()`.
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, FILE_NAME_NORMALIZED)
        } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len < buf.len() {
            buf.truncate(len);
            return Ok(PathBuf::from(OsString::from_wide(&buf)));
        }
        buf.resize(len + 1, 0);
    }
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
