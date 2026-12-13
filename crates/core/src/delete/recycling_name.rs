//! Detach the verified transcript from its live path before calling the Windows shell.

use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_RENAME_INFO,
    FILE_SHARE_READ, FileRenameInfo, GetFileInformationByHandle, SetFileInformationByHandle,
};

use super::{RecyclingRecovery, recycle_confirmed, shell_path, transcript_kept};
use crate::{Config, Refusal, Roots};

const SUFFIX: &str = ".switch-recycling";

pub(super) fn marked_path(source: &Path) -> PathBuf {
    let mut marked = source.as_os_str().to_owned();
    marked.push(SUFFIX);
    marked.into()
}

pub(super) fn recycle_renamed(
    source: &Path,
    backup: &Path,
    verify: &mut dyn FnMut(&File) -> Result<(), String>,
    recycle: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), Refusal> {
    let marked = marked_path(source);
    let kept =
        |e: io::Error| transcript_kept(&format!("The transcript could not be renamed for recycling ({e})."), backup);
    let file = open_for_rename(source).map_err(kept)?;
    verify(&file).map_err(|why| transcript_kept(&why, backup))?;
    rename_open_file(&file, &shell_path(&marked)).map_err(kept)?;
    drop(file);

    let moved = recycle(&marked);
    if std::fs::symlink_metadata(&marked).is_ok() {
        let why = moved.err().map_or_else(|| "the renamed file still exists".into(), |e| e.to_string());
        return Err(Refusal::RecycleUnconfirmed(format!(
            "The transcript is still at {} ({why}). Switch checks this name at startup. A backup is kept at {}.",
            marked.display(),
            backup.display(),
        )));
    }
    recycle_confirmed(moved, &marked, backup).map_err(Refusal::RecycleUnconfirmed)?;
    match std::fs::symlink_metadata(source) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(Refusal::RecycleUnconfirmed(format!(
            "The transcript entered the Recycle Bin. Its original path may be occupied. A backup is kept at {}.",
            backup.display(),
        ))),
    }
}

fn original_path(marker: &Path) -> Option<PathBuf> {
    let original = Path::new(marker.file_name()?.to_str()?.strip_suffix(SUFFIX)?);
    if !original.extension()?.eq_ignore_ascii_case("jsonl") {
        return None;
    }
    crate::launch::validate_session_id(original.file_stem()?.to_str()?).ok()?;
    Some(marker.with_file_name(original))
}

/// Enumerates the same two project levels as the ordinary session scan. Shared projects roots
/// can be junctions. Work only on real paths where duplicate cleanup itself can rename files.
pub(super) fn recover(roots: &Roots, config: &Config) -> RecyclingRecovery {
    use std::collections::HashSet;

    let mut report = RecyclingRecovery::default();
    let mut seen = HashSet::new();
    for account in &config.accounts {
        let Ok(projects) = account.cli_dir.join("projects").canonicalize() else { continue };
        if !seen.insert(projects.clone()) {
            continue;
        }
        let Ok(dirs) = std::fs::read_dir(&projects) else { continue };
        for dir in dirs.flatten() {
            if dir.file_name() == "subagents" || crate::naming::is_private_project(&dir.file_name()) {
                continue;
            }
            let Ok(dir) = dir.path().canonicalize() else { continue };
            if !dir.parent().and_then(Path::file_name).is_some_and(|name| name == "projects")
                || !seen.insert(dir.clone())
            {
                continue;
            }
            let Ok(files) = std::fs::read_dir(dir) else { continue };
            for file in files.flatten() {
                let marker = file.path();
                let Some(original) = original_path(&marker) else { continue };
                // Share the launch/delete lock so another Switch cannot restore a live move.
                // The kernel's no-replace rename also covers Claude Code recreating the file.
                let restored = (|| -> Result<bool, String> {
                    let _lock = crate::lock_app_file(&crate::launch::history_file(roots)).map_err(|e| e.to_string())?;
                    let handle = match open_for_rename(&marker) {
                        Ok(file) => file,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
                        Err(e) => return Err(e.to_string()),
                    };
                    match std::fs::symlink_metadata(&original) {
                        Ok(_) => return Err(format!("{} already exists", original.display())),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.to_string()),
                    }
                    rename_open_file(&handle, &shell_path(&original)).map_err(|e| e.to_string())?;
                    Ok(true)
                })();
                match restored {
                    Ok(true) => report.restored += 1,
                    Ok(false) => {}
                    Err(why) => report.issues.push(format!("{} was left in place because {why}.", marker.display())),
                }
            }
        }
    }
    report
}

fn open_for_rename(path: &Path) -> io::Result<File> {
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
    if !destination.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the rename destination is not an absolute path"));
    }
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
