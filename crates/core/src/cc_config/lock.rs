//! Claude Code's `proper-lockfile` lock is a directory. Never steal one by age:
//! a suspended writer or a replacement lock can still own that name.
use crate::{Refusal, util::io_refusal};
use std::path::Path;

pub(crate) struct ConfigLock {
    #[cfg(windows)]
    _directory: std::fs::File,
    #[cfg(not(windows))]
    directory: std::path::PathBuf,
    /// The directory made, held open so its inode cannot go to another file while the lock is
    /// held: the one removed on drop.
    #[cfg(unix)]
    made: std::fs::File,
}

impl ConfigLock {
    pub(crate) fn take(path: &Path) -> Result<Self, Refusal> {
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        let name = Path::new(&name);
        let busy = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied => {
                Refusal::Invalid("Claude Code's config lock is busy or inaccessible; try again in a moment.".into())
            }
            _ => io_refusal("lock", path, &e),
        };
        #[cfg(windows)]
        return new_directory(name).map(|f| Self { _directory: f }).map_err(busy);
        // Unix has no directory that cannot be removed while held (a `flock` would not keep
        // Claude Code's mkdir lock out either): the directory is made, and on drop removed only
        // while it is still the one made. A taker that thought it stale and made its own keeps it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            std::fs::create_dir(name).map_err(busy)?;
            let made =
                std::fs::File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(name);
            match made {
                Ok(made) => Ok(Self { directory: name.to_owned(), made }),
                Err(e) => {
                    let _ = std::fs::remove_dir(name);
                    Err(io_refusal("lock", path, &e))
                }
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            std::fs::create_dir(name).map_err(busy)?;
            Ok(Self { directory: name.to_owned() })
        }
    }
}

#[cfg(unix)]
impl Drop for ConfigLock {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt as _;
        let id = |m: std::fs::Metadata| (m.dev(), m.ino());
        let made = self.made.metadata().map(id);
        let same =
            made.is_ok_and(|made| std::fs::symlink_metadata(&self.directory).map(id).is_ok_and(|now| now == made));
        if same {
            let _ = std::fs::remove_dir(&self.directory);
        }
    }
}

#[cfg(not(any(windows, unix)))]
impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.directory);
    }
}

/// Create and hold the directory in one operation. Nobody can unlink a live holder's
/// directory, even if the process is paused past the CLI's stale timeout. Windows removes
/// precisely this directory on handle close, including on process exit.
#[cfg(windows)]
fn new_directory(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use std::ptr::{null, null_mut};
    use windows_sys::Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DELETE_ON_CLOSE, FILE_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
        },
    };
    use windows_sys::Win32::{
        Foundation::{OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING},
        Storage::FileSystem::{DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE},
        System::IO::IO_STATUS_BLOCK,
    };
    let invalid = std::io::ErrorKind::InvalidInput;
    let parent = std::fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path.parent().ok_or(invalid)?)?;
    let mut leaf: Vec<u16> = path.file_name().ok_or(invalid)?.encode_wide().collect();
    let len = u16::try_from(leaf.len() * 2).map_err(|_| invalid)?;
    let name = UNICODE_STRING { Length: len, MaximumLength: len, Buffer: leaf.as_mut_ptr() };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the parent handle, UTF-16 leaf, attributes and output pointers stay live for
    // this synchronous create. FILE_CREATE refuses any existing entry, including a reparse point.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            DELETE | SYNCHRONIZE,
            &attributes,
            &mut status,
            null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_CREATE,
            FILE_DIRECTORY_FILE | FILE_DELETE_ON_CLOSE | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if result < 0 {
        // SAFETY: translates a status code without dereferencing any pointer.
        return Err(std::io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(result) } as i32));
    }
    // SAFETY: a successful create returned one owned directory handle.
    Ok(unsafe { std::fs::File::from_raw_handle(handle) })
}
