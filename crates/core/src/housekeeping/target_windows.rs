use super::{Identity, changed, verify_tag};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo,
    GetFileInformationByHandle, SetFileInformationByHandle,
};

fn open(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn identity(file: &File) -> io::Result<Identity> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and info is writable for the duration of the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Identity(
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

fn directory(file: &File) -> io::Result<Identity> {
    let meta = file.metadata()?;
    if !meta.is_dir() || crate::delete::is_link(&meta) {
        return Err(io::Error::other("the path is or goes through a link, or is not a directory"));
    }
    identity(file)
}

/// Keep ancestors open without delete sharing so path-based enumeration cannot be redirected.
fn parents(path: &Path) -> io::Result<Vec<File>> {
    super::super::check_path(path)?;
    let mut chain: Vec<_> = path.ancestors().skip(1).collect();
    chain.reverse();
    chain
        .into_iter()
        .map(|part| {
            let dir = open(part, 0)?;
            directory(&dir)?;
            Ok(dir)
        })
        .collect()
}

fn dispose(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the open handle has DELETE access and the input record lives through the call.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn walk(
    path: &Path,
    dir: &File,
    expected: &Identity,
    checked: &mut BTreeMap<PathBuf, Identity>,
    remove: bool,
    bytes: &mut u64,
) -> io::Result<()> {
    if directory(dir)? != *expected {
        return Err(changed());
    }
    if remove {
        if checked.get(path) != Some(expected) {
            return Err(changed());
        }
    } else {
        checked.insert(path.to_owned(), expected.clone());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name().eq_ignore_ascii_case(".git") {
            return Err(io::Error::other("the target contains Git checkout data"));
        }
        let child = entry.path();
        let before = open(&child, 0)?;
        let expected = identity(&before)?;
        let meta = before.metadata()?;
        let file = if remove {
            drop(before);
            let file = open(&child, DELETE)?;
            if identity(&file)? != expected {
                return Err(changed());
            }
            file
        } else {
            before
        };
        let directory = meta.is_dir() && !crate::delete::is_link(&meta);
        if directory {
            walk(&child, &file, &expected, checked, remove, bytes)?;
        }
        if remove {
            dispose(&file)?;
        }
        if !directory {
            *bytes = bytes.saturating_add(meta.len());
        }
    }
    if directory(dir)? != *expected {
        return Err(changed());
    }
    Ok(())
}

fn tag(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_DATA;
    verify_tag(open(&path.join("CACHEDIR.TAG"), FILE_READ_DATA)?)
}

pub(super) fn inspect(path: &Path) -> io::Result<(Identity, u64)> {
    let _parents = parents(path)?;
    let dir = open(path, 0)?;
    let id = directory(&dir)?;
    tag(path)?;
    let mut bytes = 0;
    walk(path, &dir, &id, &mut BTreeMap::new(), false, &mut bytes)?;
    Ok((id, bytes))
}

pub(super) fn remove(path: &Path, expected: &Identity, removed: &mut u64) -> io::Result<()> {
    let _parents = parents(path)?;
    let dir = open(path, DELETE)?;
    if directory(&dir)? != *expected {
        return Err(changed());
    }
    tag(path)?;
    let mut checked = BTreeMap::new();
    walk(path, &dir, expected, &mut checked, false, &mut 0)?;
    walk(path, &dir, expected, &mut checked, true, removed)?;
    dispose(&dir)
}
