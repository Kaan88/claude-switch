//! Detach the verified transcript from its live path before calling the Windows shell.

use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_RENAME_INFO, FILE_SHARE_READ, FileRenameInfo, GetFileInformationByHandle, SetFileInformationByHandle,
};

use super::{recycle_confirmed, shell_path, too_long_for_bin, transcript_kept};
use crate::Refusal;

pub(super) fn recycle_staged(
    source: &Path,
    backup: &Path,
    verify: &mut dyn FnMut(&File) -> Result<(), String>,
    recycle: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), Refusal> {
    let directory = backup.join("staged");
    let staged = directory.join(source.file_name().unwrap_or_default());
    let kept = |e: io::Error| transcript_kept(&format!("The transcript could not be staged ({e})."), backup);
    if too_long_for_bin(&staged) {
        return Err(kept(io::Error::other("the staging path is too long for the Recycle Bin")));
    }
    private_directory(&directory).map_err(kept)?;
    let file = open_for_staging(source).map_err(kept)?;
    verify(&file).map_err(|why| transcript_kept(&why, backup))?;
    rename_open_file(&file, &shell_path(&staged)).map_err(kept)?;
    drop(file);

    let moved = recycle(&staged);
    match std::fs::symlink_metadata(&staged) {
        Ok(_) => Err(Refusal::RecycleUnconfirmed(format!(
            concat!(
                "The verified transcript is still staged at {}. The Recycle Bin move was unconfirmed ({}). ",
                "A backup is kept at {}."
            ),
            staged.display(),
            moved.err().map_or_else(|| "the staged file still exists".into(), |e| e.to_string()),
            backup.display(),
        ))),
        Err(_) => recycle_confirmed(moved, &staged, backup)
            .map_err(|why| Refusal::RecycleUnconfirmed(format!("Staged path {}. {why}", staged.display()))),
    }?;
    match std::fs::symlink_metadata(source) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(Refusal::RecycleUnconfirmed(format!(
            concat!(
                "The verified transcript entered the Recycle Bin, but its original path could not be confirmed empty. ",
                "A backup is kept at {}."
            ),
            backup.display()
        ))),
    }
}

fn private_directory(path: &Path) -> io::Result<()> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // Protected DACL granting access to the owner and SYSTEM only.
    let sddl: Vec<u16> = "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)".encode_utf16().chain([0]).collect();
    let mut descriptor = ptr::null_mut();
    // SAFETY: NUL-terminated input and a writable pointer for Windows' allocated descriptor.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: the path and security descriptor remain live for CreateDirectoryW.
    let created = unsafe { CreateDirectoryW(name.as_ptr(), &attrs) };
    let result = if created == 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
    // SAFETY: Windows allocated the descriptor with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    result
}

fn open_for_staging(path: &Path) -> io::Result<File> {
    let file = File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is live and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if !meta.is_file() || super::is_reparse(&meta) || info.nNumberOfLinks != 1 {
        return Err(io::Error::other("the transcript is not a plain file with a single name"));
    }
    Ok(file)
}

fn rename_open_file(file: &File, destination: &Path) -> io::Result<()> {
    let name: Vec<u16> = destination.as_os_str().encode_wide().chain([0]).collect();
    let offset = offset_of!(FILE_RENAME_INFO, FileName);
    let size = offset + size_of_val(name.as_slice());
    // Allocate an aligned header followed by the entire variable-length filename.
    let mut buffer = vec![FILE_RENAME_INFO::default(); size.div_ceil(size_of::<FILE_RENAME_INFO>())];
    buffer[0].FileNameLength = (size_of_val(name.as_slice()) - size_of::<u16>()) as u32;
    let header = buffer.as_mut_ptr();
    // SAFETY: the buffer is aligned, includes the NUL-terminated name, and lives for the call.
    // The zeroed ReplaceIfExists and RootDirectory fields request a no-replace absolute rename.
    unsafe {
        ptr::copy_nonoverlapping(name.as_ptr(), header.cast::<u8>().add(offset).cast::<u16>(), name.len());
        if SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfo, header.cast(), size as u32) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, put};
    use std::io::Read as _;

    #[test]
    fn staging_denies_writes_and_renames_and_retains_a_refused_recycle() {
        let tmp = TempDir::new("stage");
        let source = tmp.0.join("original.jsonl");
        let backup = tmp.0.join("backup");
        let staged = backup.join("staged").join("original.jsonl");
        put(&source, "verified transcript");
        put(&backup.join("original.jsonl"), "verified transcript");
        let outcome = recycle_staged(
            &source,
            &backup,
            &mut |mut file| {
                let mut exact = String::new();
                file.read_to_string(&mut exact).unwrap();
                assert_eq!(exact, "verified transcript");
                assert!(File::options().append(true).open(&source).is_err());
                assert!(std::fs::rename(&source, tmp.0.join("other.jsonl")).is_err());
                Ok(())
            },
            |path| {
                assert_eq!(path, staged);
                assert!(!source.exists());
                assert_eq!(std::fs::read_to_string(path)?, "verified transcript");
                // A writer returning to the original name can only change the replacement.
                put(&source, "new transcript");
                Err(io::Error::other("test bin refused"))
            },
        );
        let Err(Refusal::RecycleUnconfirmed(why)) = outcome else { panic!("{outcome:?}") };
        assert!(why.contains(&staged.display().to_string()), "{why}");
        assert_eq!(std::fs::read_to_string(&staged).unwrap(), "verified transcript");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "new transcript");
    }

    #[test]
    fn staging_rename_failure_leaves_the_original_and_never_calls_recycle() {
        let tmp = TempDir::new("stage-fail");
        let source = tmp.0.join("original.jsonl");
        let backup = tmp.0.join("backup");
        let occupied = backup.join("staged/original.jsonl");
        put(&source, "verified transcript");
        put(&backup.join("original.jsonl"), "verified transcript");
        let outcome = recycle_staged(
            &source,
            &backup,
            &mut |_| {
                put(&occupied, "another file");
                Ok(())
            },
            |_| panic!("recycle ran after staging failed"),
        );
        let Err(Refusal::Invalid(why)) = outcome else { panic!("{outcome:?}") };
        assert!(why.contains("could not be staged"), "{why}");
        assert_eq!(std::fs::read_to_string(source).unwrap(), "verified transcript");
        assert_eq!(std::fs::read_to_string(occupied).unwrap(), "another file");
    }
}
