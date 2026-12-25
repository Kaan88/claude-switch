//! Deleting a session: its transcript, and the folder beside it that belongs only to it
//! (`<session id>/`: subagents, tool results), go to the Recycle Bin. Unattended deletions
//! (handed-over cleanup, copy/handover after-deletes) only recycle and refuse before anything
//! moves if the Recycle Bin cannot take an item. A manual Delete asks the user explicitly before
//! removing anything permanently. The desktop app's own records are not touched. Marks and kept
//! summaries are the window's to remove (`Marks::forget`, `meaning::Cache`). See DESIGN.md,
//! "Deleting a session".

use std::io;
use std::path::{Path, PathBuf};

use crate::{Config, Refusal, Roots};

/// Where deleted files go. The real one is the Recycle Bin; tests use a folder of their own, so
/// no test ever touches the real Recycle Bin.
pub trait Bin: Send + Sync {
    /// Moves one file or folder (with everything in it) out of the way, recoverably. Does not ask
    /// whether there is room: [`Bin::recycle_only_if`] and the deletion of a session do.
    fn recycle(&self, path: &Path) -> io::Result<()>;

    /// Moves one file or folder to the Recycle Bin only, never falling back to a permanent delete.
    fn recycle_only(&self, path: &Path) -> io::Result<()> {
        self.recycle_only_if(path, &|| Ok(()))
    }

    /// Run the caller's last check after the bin's own (possibly slow) preflight.
    fn recycle_only_if(&self, path: &Path, last: &dyn Fn() -> io::Result<()>) -> io::Result<()> {
        self.check_recycle_only(path)?;
        let _one = one_move();
        // A large folder takes seconds to measure, so that comes before `last`, which refuses a
        // folder that changed since. The bin, and a file that grew, are looked at once more.
        let size = check_room(self, &[path])?;
        last()?;
        room_for(self, path, || Ok(size.max(std::fs::symlink_metadata(path)?.len())))?;
        self.move_only(path)
    }

    /// The move of [`Bin::recycle_only_if`] itself, once every check passed.
    fn move_only(&self, path: &Path) -> io::Result<()> {
        self.recycle(path)
    }

    /// How full the bin that would take `path` is; `None` where a bin has no limit. An error keeps
    /// the item.
    fn room(&self, _path: &Path) -> io::Result<Option<Room>> {
        Ok(None)
    }

    /// Before anything moves: whether these can go there without the shell asking to delete
    /// them permanently instead (no Recycle Bin on the drive, too large for it). A deletion can
    /// start from a timer (after a handover), where such a question would hold the window: the
    /// session is then kept, with the reason (release review of 0.1.17, 4).
    fn check(&self, _paths: &[&Path]) -> io::Result<()> {
        Ok(())
    }

    /// Checks whether one file or folder can go to the Recycle Bin without ever falling back to a
    /// permanent delete.
    fn check_recycle_only(&self, path: &Path) -> io::Result<()> {
        self.check(&[path])
    }

    /// Removes one file or folder permanently (only after the user explicitly confirmed permanent
    /// deletion). Never called by unattended deletions.
    fn remove_permanently(&self, path: &Path) -> io::Result<()> {
        remove_for_good(path)
    }

    /// Verifies that `final_path` (the live path of the verified file handle after
    /// `recycle_only`) actually resides inside this Recycle Bin. Defaults to `false` so
    /// unverified destinations fail safe.
    #[cfg(windows)]
    fn contains_recycled(&self, _original: &Path, _final_path: &Path) -> bool {
        false
    }
}

/// How full the Recycle Bin of one drive is, in bytes. Past its limit Windows deletes the oldest
/// things in it for good, without a question.
#[derive(Clone, Debug)]
pub struct Room {
    /// The drive as a message names it (`C:\`).
    pub drive: String,
    pub used: u64,
    pub limit: u64,
}

/// Refuses when the bin has no room for all of `paths`, which lie in one folder, or when that cannot
/// be told; else their size. It is no reason to offer a permanent delete: emptying the bin helps.
pub fn check_room<B: Bin + ?Sized>(bin: &B, paths: &[&Path]) -> io::Result<u64> {
    let Some(first) = paths.first() else { return Ok(0) };
    room_for(bin, first, || paths.iter().try_fold(0u64, |sum, path| Ok(sum.saturating_add(measure(path)?))))
}

/// [`check_room`] for something of the size that `size` tells, which goes where `path` goes. Where
/// a bin has no limit nothing is measured.
fn room_for<B: Bin + ?Sized>(bin: &B, path: &Path, size: impl Fn() -> io::Result<u64>) -> io::Result<u64> {
    let Some(Room { drive, used, limit }) = bin.room(path)? else { return Ok(0) };
    let size = size().map_err(|e| io::Error::other(format!("its size could not be read: {e}")))?;
    if used.saturating_add(size) <= limit {
        return Ok(size);
    }
    let text = crate::housekeeping::size_text;
    Err(io::Error::other(format!(
        "the Recycle Bin of the drive {drive} has no room for it: it needs {}, and {} of {} are taken. Windows would \
         delete older things there for good. Empty the Recycle Bin or raise its limit, then try again",
        text(size),
        text(used),
        text(limit)
    )))
}

/// Held from the look at the bin to the move: two moves at once that each fit could pass the limit
/// together.
fn one_move() -> std::sync::MutexGuard<'static, ()> {
    static MOVING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    MOVING.lock().unwrap_or_else(|e| e.into_inner())
}

/// As [`size_of`], but what cannot be read is an error, and a folder that a cloud drive keeps (a
/// reparse point, but no link) is looked into.
fn measure(path: &Path) -> io::Result<u64> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut size = 0u64;
    for entry in std::fs::read_dir(path)? {
        size = size.saturating_add(measure(&entry?.path())?);
    }
    Ok(size)
}

/// A file or folder kept open from its inspection to its move, so that what moves is what was
/// inspected: while it is open no other thing can get its identity.
pub(crate) struct Held {
    pub path: PathBuf,
    file: std::fs::File,
    id: crate::util::FileId,
}

impl Held {
    pub(crate) fn identity(&self) -> String {
        self.id.key()
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            };
            options
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
        }
        #[cfg(not(windows))]
        options.read(true);
        let file = options.open(path)?;
        let id = crate::util::file_id(&file).ok_or_else(|| io::Error::other("it has no identity on this drive"))?;
        Ok(Self { path: path.to_owned(), file, id })
    }

    fn in_place(&self) -> bool {
        Self::open(&self.path).is_ok_and(|now| now.id == self.id)
    }

    /// Moves it to the Recycle Bin and nowhere else, and checks that it arrived.
    pub fn recycle(&self, bin: &dyn Bin, check: impl Fn() -> Result<(), String>) -> Result<(), String> {
        let same = || {
            if self.in_place() { Ok(()) } else { Err(io::Error::other("Something else is in its place now.")) }
        };
        bin.recycle_only_if(&self.path, &|| {
            same()?;
            check().map_err(io::Error::other)?;
            same()
        })
        .map_err(|e| format!("It could not be moved to the Recycle Bin ({e})."))?;
        if self.in_place() {
            return Err("It is still there.".into());
        }
        #[cfg(windows)]
        if !crate::duplicates::hidden::rename::final_path(&self.file)
            .is_ok_and(|now| bin.contains_recycled(&self.path, &now))
        {
            return Err("It is gone from its place, but Switch did not find it in the Recycle Bin. Look there.".into());
        }
        #[cfg(not(windows))]
        let _ = &self.file;
        Ok(())
    }
}

/// The size of a file, or of a folder with everything in it (links not followed).
pub fn size_of(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    if meta.is_dir() && !is_link(&meta) {
        std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| size_of(&e.path())).sum()
    } else {
        meta.len()
    }
}

/// The Windows Recycle Bin, through the shell (`SHFileOperationW` with `FOF_ALLOWUNDO`). Where
/// the shell would have to delete permanently (no Recycle Bin on the drive, or a file too large
/// for it), it asks first (`FOF_WANTNUKEWARNING`); declining keeps the file and is reported.
pub struct RecycleBin;

impl Bin for RecycleBin {
    #[cfg(windows)]
    fn recycle(&self, path: &Path) -> io::Result<()> {
        let plain = shell_path(path);
        if !plain.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a full path"));
        }
        // The Recycle Bin takes no name near MAX_PATH; never fall back to permanent deletion here
        // (owner, 2026-12-15). Unattended deletions keep the item; manual Delete asks first.
        if longest_path(path) >= TOO_LONG {
            return Err(io::Error::other("its path is too long for the Recycle Bin"));
        }
        if let Some(why) = windows_bin::refuses(&plain, size_of(path)) {
            return Err(io::Error::other(why));
        }
        recycle_windows_shell(&plain)
    }

    #[cfg(windows)]
    fn move_only(&self, path: &Path) -> io::Result<()> {
        windows_recycle_only::recycle_only(&exact_shell_path(path)?)
    }

    #[cfg(windows)]
    fn room(&self, path: &Path) -> io::Result<Option<Room>> {
        windows_bin::room(&shell_path(path)).map(Some)
    }

    /// The freedesktop Trash (`~/.local/share/Trash`, or the drive's own `.Trash-<uid>`).
    #[cfg(target_os = "linux")]
    fn recycle(&self, path: &Path) -> io::Result<()> {
        if !path.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a full path"));
        }
        trash::delete(path).map_err(|e| io::Error::other(format!("it was not moved to the Trash ({e})")))
    }

    /// Only a rename into the home Trash. The `trash` crate copies to another drive and then deletes
    /// the original, and what is written meanwhile would be lost.
    #[cfg(target_os = "linux")]
    fn recycle_only_if(&self, path: &Path, last: &dyn Fn() -> io::Result<()>) -> io::Result<()> {
        let absolute = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let data = absolute("XDG_DATA_HOME")
            .or_else(|| Some(absolute("HOME")?.join(".local/share")))
            .ok_or_else(|| io::Error::other("there is no home folder for the Trash"))?;
        rename_into_trash(path, &data.join("Trash"), last)
    }

    /// The macOS Trash, through NSFileManager: no Finder scripting, so no permission to ask
    /// for and no sound (the Finder's "Put Back" may not be offered for it).
    #[cfg(target_os = "macos")]
    fn recycle(&self, path: &Path) -> io::Result<()> {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        if !path.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a full path"));
        }
        let mut trash = trash::TrashContext::default();
        trash.set_delete_method(DeleteMethod::NsFileManager);
        trash.delete(path).map_err(|e| io::Error::other(format!("it was not moved to the Trash ({e})")))
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    fn recycle(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "there is no Recycle Bin here"))
    }

    fn check(&self, paths: &[&Path]) -> io::Result<()> {
        #[cfg(windows)]
        for path in paths {
            if longest_path(path) >= TOO_LONG {
                return Err(io::Error::other("its path is too long for the Recycle Bin"));
            }
            if let Some(why) = windows_bin::refuses(&shell_path(path), size_of(path)) {
                return Err(io::Error::other(why));
            }
        }
        #[cfg(not(windows))]
        let _ = paths;
        Ok(())
    }

    fn check_recycle_only(&self, path: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            let plain = exact_shell_path(path)?;
            if longest_path(&plain) >= TOO_LONG {
                return Err(io::Error::other("a path in it is too long for the Recycle Bin"));
            }
            if let Some(why) = windows_bin::refuses(&plain, size_of(path)) {
                return Err(io::Error::other(why));
            }
        }
        #[cfg(not(windows))]
        let _ = path;
        Ok(())
    }

    #[cfg(windows)]
    fn contains_recycled(&self, original: &Path, final_path: &Path) -> bool {
        is_windows_recycle_bin_path(original, final_path) && has_recycle_metadata(final_path)
    }
}

/// Moves `path` into the freedesktop Trash at `trash` by a rename alone, with the note that says
/// where it was. Across drives it fails and nothing changed.
#[cfg(target_os = "linux")]
fn rename_into_trash(path: &Path, trash: &Path, last: &dyn Fn() -> io::Result<()>) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::DirBuilderExt as _;
    let name = path.file_name().filter(|_| path.is_absolute());
    let name = name.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a full path"))?;
    let (files, info) = (trash.join("files"), trash.join("info"));
    for dir in [&files, &info] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let mut from = String::new();
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            from.push(byte as char);
        } else {
            from.push_str(&format!("%{byte:02X}"));
        }
    }
    for n in 1..10_000 {
        let mut own = name.to_owned();
        if n > 1 {
            own.push(format!(".{n}"));
        }
        let to = files.join(&own);
        own.push(".trashinfo");
        let note = info.join(&own);
        // Reserve the metadata first, then claim the file name in the rename itself.
        let mut claimed = match std::fs::OpenOptions::new().write(true).create_new(true).open(&note) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let moved = writeln!(claimed, "[Trash Info]\nPath={from}\nDeletionDate={}", local_time())
            .and_then(|()| last())
            .and_then(|()| rename_trash_entry(path, &to));
        if moved.is_err() {
            let _ = std::fs::remove_file(&note);
        }
        match moved {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                return Err(io::Error::other("it is on another drive than the Trash"));
            }
            other => return other,
        }
    }
    Err(io::Error::other("the Trash has too many things of its name"))
}

#[cfg(target_os = "linux")]
fn rename_trash_entry(path: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let from = CString::new(path.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: the two NUL-terminated names stay live through the call. Claiming
    // the .trashinfo file does not reserve the destination against other programs.
    let rc =
        unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// The local time as the Trash writes it.
#[cfg(target_os = "linux")]
fn local_time() -> String {
    // SAFETY: both structures are plain values owned here.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    let (year, month) = (tm.tm_year + 1900, tm.tm_mon + 1);
    format!("{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}", tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Past this full-path length (UTF-16 units) the Recycle Bin is not guaranteed to accept a path
/// without offering permanent deletion: MAX_PATH less room for its own folder
/// (`C:\$Recycle.Bin\<SID>\$R…`).
pub const TOO_LONG: usize = 200;

/// The longest full path in `path` and below it (links not followed).
pub fn longest_path(path: &Path) -> usize {
    let own = path.as_os_str().to_string_lossy().encode_utf16().count();
    let Ok(meta) = std::fs::symlink_metadata(path) else { return own };
    if !meta.is_dir() || is_link(&meta) {
        return own;
    }
    std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| longest_path(&e.path())).fold(own, usize::max)
}

/// Symlinks and Windows reparse points, including NTFS junctions.
pub(crate) fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Removes a file, or a folder with everything in it, without the Recycle Bin.
/// Only called after explicit user confirmation for a manual delete (owner, 2026-12-15).
pub fn remove_for_good(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() && !is_link(&meta) { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

/// What the shell would do with a file on its drive instead of moving it to the Recycle Bin:
/// the drive has none, is set to delete at once ("Don't move files to the Recycle Bin", per drive
/// or for all), or its bin is smaller than the file.
#[cfg(windows)]
mod windows_bin {
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
    };
    use windows_sys::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};

    const BIT_BUCKET: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// The group policy "Do not move deleted files to the Recycle Bin", for the user or the machine.
    const POLICY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";

    fn dword(key: &str, name: &str) -> Option<u32> {
        dword_in(HKEY_CURRENT_USER, key, name)
    }

    fn dword_in(root: HKEY, key: &str, name: &str) -> Option<u32> {
        let (key, name) = (wide(key), wide(name));
        let mut value = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: both strings are NUL-terminated; `value` is a DWORD and `size` says so.
        let status = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut value as *mut u32).cast(),
                &mut size,
            )
        };
        (status == 0).then_some(value)
    }

    fn path_wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    /// The bytes in the Recycle Bin of the drive `root` (NUL-terminated).
    fn used(root: &[u16]) -> Option<u64> {
        let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
        // SAFETY: `root` is NUL-terminated and `info` is sized as the call expects.
        let status = unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut info) };
        let size = info.i64Size;
        if status < 0 { None } else { u64::try_from(size).ok() }
    }

    /// Where the shell keeps its settings for the Recycle Bin of the drive `root` (NUL-terminated).
    fn settings(root: &[u16]) -> Option<String> {
        let mut volume = [0u16; 64];
        // SAFETY: `root` ends in a backslash and a NUL; `volume` holds the 50 characters asked.
        if unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), volume.as_mut_ptr(), 64) } == 0 {
            return None;
        }
        let volume = String::from_utf16_lossy(&volume[..volume.iter().position(|&c| c == 0)?]);
        let guid = volume.get(volume.find('{')?..=volume.find('}')?)?;
        Some(format!(r"{BIT_BUCKET}\Volume\{guid}"))
    }

    pub(super) fn room(path: &Path) -> io::Result<super::Room> {
        let root = path.ancestors().last().unwrap_or(path);
        let shown = root.display();
        let (path_wide, root_wide) = (path_wide(path), path_wide(root));
        // A drive mounted in a folder has a bin of its own, which the drive letter does not tell.
        let mut mount = [0u16; 512];
        // SAFETY: `path_wide` is NUL-terminated and `mount` is as long as said.
        let told = unsafe { GetVolumePathNameW(path_wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } != 0;
        let mount = String::from_utf16_lossy(&mount[..mount.iter().position(|&c| c == 0).unwrap_or(0)]);
        if !told || !root.to_str().is_some_and(|root| root.eq_ignore_ascii_case(&mount)) {
            return Err(io::Error::other("Switch could not tell which drive's Recycle Bin would take it"));
        }
        let used = used(&root_wide).ok_or_else(|| {
            io::Error::other(format!("Switch could not read how full the Recycle Bin of the drive {shown} is"))
        })?;
        // A policy with a limit of its own overrides the one set for the drive.
        let policy = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .any(|root| dword_in(root, POLICY, "RecycleBinSize").is_some());
        let limit = settings(&root_wide).filter(|_| !policy).and_then(|key| dword(&key, "MaxCapacity"));
        let limit = limit.ok_or_else(|| {
            io::Error::other(format!("Switch could not read how much the Recycle Bin of the drive {shown} may hold"))
        })?;
        Ok(super::Room { drive: shown.to_string(), used, limit: u64::from(limit) * 1024 * 1024 })
    }

    pub(super) fn refuses(path: &Path, size: u64) -> Option<String> {
        let root = path.ancestors().last()?;
        let shown = root.display();
        let root_wide = path_wide(root);
        if used(&root_wide).is_none() {
            return Some(format!("the drive {shown} has no Recycle Bin"));
        }
        let policy = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .any(|root| dword_in(root, POLICY, "NoRecycleFiles") == Some(1));
        if policy {
            return Some("a policy on this computer deletes files at once instead of using the Recycle Bin".into());
        }
        let key = settings(&root_wide);
        let nuke = key.as_deref().and_then(|k| dword(k, "NukeOnDelete")).or_else(|| dword(BIT_BUCKET, "NukeOnDelete"));
        if nuke == Some(1) {
            return Some(format!("the drive {shown} is set to delete files at once, not to the Recycle Bin"));
        }
        let capacity = key.as_deref().and_then(|k| dword(k, "MaxCapacity"));
        if let Some(mb) = capacity.filter(|mb| size > u64::from(*mb) * 1024 * 1024) {
            return Some(format!(
                "it is larger ({} MB) than the Recycle Bin of the drive {shown} ({mb} MB)",
                size / (1024 * 1024)
            ));
        }
        None
    }
}

/// The shell takes no `\\?\` prefix, which `canonicalize` adds.
#[cfg(windows)]
fn shell_path(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

#[cfg(windows)]
fn recycle_windows_shell(plain: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };
    // A list of paths, each ended by a NUL, the whole list by another.
    let mut from: Vec<u16> = plain.as_os_str().encode_wide().collect();
    if from.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path holds a NUL"));
    }
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
        ..Default::default()
    };
    // SAFETY: `op` points at `from`, a double-NUL-terminated list that outlives the call.
    let code = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted != 0 {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "it was not moved (cancelled)"));
    }
    if code != 0 {
        return Err(io::Error::other(format!("the shell refused it (code 0x{code:x})")));
    }
    Ok(())
}

/// Strips `\\?\` for the Windows shell only when Win32 path normalization preserves every
/// component's exact spelling (no trailing dot or space, no reserved device name, no UNC,
/// and shorter than [`TOO_LONG`]).
#[cfg(windows)]
pub(crate) fn exact_shell_path(path: &Path) -> io::Result<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    use std::path::Component;

    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path holds a NUL"));
    }
    const VERBATIM: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    const VERBATIM_UNC: [u16; 8] =
        [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16, b'U' as u16, b'N' as u16, b'C' as u16, b'\\' as u16];
    if wide.starts_with(&VERBATIM_UNC) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "network paths cannot safely be sent to the Recycle Bin",
        ));
    }
    let stripped_wide = wide.strip_prefix(&VERBATIM).unwrap_or(&wide);
    let stripped = PathBuf::from(OsString::from_wide(stripped_wide));
    if !stripped.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a full path"));
    }
    // Require a local drive prefix (`X:\`) so Win32 never treats it as UNC or device syntax.
    if !(stripped_wide.len() >= 3
        && is_ascii_alpha_u16(stripped_wide[0])
        && stripped_wide[1] == b':' as u16
        && stripped_wide[2] == b'\\' as u16)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only local drive paths can safely be sent to the Recycle Bin",
        ));
    }
    for component in stripped.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {}
            Component::CurDir | Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "relative path components cannot safely be sent to the Recycle Bin",
                ));
            }
            Component::Normal(part) => {
                let units: Vec<u16> = part.encode_wide().collect();
                if units.is_empty()
                    || matches!(units.last().copied(), Some(u) if u == b'.' as u16 || u == b' ' as u16)
                    || is_windows_device_name(part)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the path requires verbatim Windows spelling and cannot safely be sent to the Recycle Bin",
                    ));
                }
            }
        }
    }
    if stripped_wide.len() >= TOO_LONG {
        return Err(io::Error::other("the path is too long for the Recycle Bin"));
    }
    Ok(stripped)
}

/// Pure path check that `final_path` is a `$Recycle.Bin` data entry (`$R…`) on the same local
/// drive as `original`.
#[cfg(windows)]
pub(crate) fn is_windows_recycle_bin_path(original: &Path, final_path: &Path) -> bool {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    use std::path::Component;

    fn strip_local(path: &Path) -> Option<(u8, PathBuf)> {
        const VERBATIM: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
        const VERBATIM_UNC: [u16; 8] = [
            b'\\' as u16,
            b'\\' as u16,
            b'?' as u16,
            b'\\' as u16,
            b'U' as u16,
            b'N' as u16,
            b'C' as u16,
            b'\\' as u16,
        ];
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.starts_with(&VERBATIM_UNC) {
            return None;
        }
        let stripped = wide.strip_prefix(&VERBATIM).unwrap_or(&wide);
        if stripped.len() < 3
            || !is_ascii_alpha_u16(stripped[0])
            || stripped[1] != b':' as u16
            || stripped[2] != b'\\' as u16
        {
            return None;
        }
        let drive = (stripped[0] as u8).to_ascii_uppercase();
        Some((drive, PathBuf::from(OsString::from_wide(stripped))))
    }

    let Some((orig_drive, _)) = strip_local(original) else { return false };
    let Some((final_drive, final_stripped)) = strip_local(final_path) else { return false };
    if orig_drive != final_drive {
        return false;
    }
    let mut normals = Vec::new();
    for component in final_stripped.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {}
            Component::CurDir | Component::ParentDir => return false,
            Component::Normal(part) => normals.push(part),
        }
    }
    if normals.len() < 2 {
        return false;
    }
    if !normals[0].to_str().is_some_and(|s| s.eq_ignore_ascii_case("$Recycle.Bin")) {
        return false;
    }
    let Some(name) = normals.last().and_then(|s| s.to_str()) else { return false };
    let bytes = name.as_bytes();
    bytes.len() > 2 && bytes[0] == b'$' && bytes[1].eq_ignore_ascii_case(&b'R')
}

/// Checks that the Windows Recycle Bin metadata file (`$I…`) exists alongside a recycled `$R…`
/// data file.
#[cfg(windows)]
fn has_recycle_metadata(final_path: &Path) -> bool {
    let Some(name) = final_path.file_name().and_then(|n| n.to_str()) else { return false };
    let Some(rest) = name.strip_prefix("$R").or_else(|| name.strip_prefix("$r")) else { return false };
    if rest.is_empty() {
        return false;
    }
    let meta_path = final_path.with_file_name(format!("$I{rest}"));
    std::fs::symlink_metadata(&meta_path).is_ok_and(|m| m.is_file() && !is_link(&m))
}

/// Recycle-only deletion through `IFileOperation` (`FOFX_RECYCLEONDELETE`) with a progress sink
/// that aborts any attempt by the shell to permanently delete instead of recycling.
#[cfg(windows)]
mod windows_recycle_only {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use windows_sys::Win32::Foundation::{E_ABORT, E_NOINTERFACE, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows_sys::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_NORECURSION, FOF_SILENT,
        SHCreateItemFromParsingName,
    };
    use windows_sys::core::{GUID, HRESULT};

    const FOFX_RECYCLEONDELETE: u32 = 0x0008_0000;
    const FOFX_EARLYFAILURE: u32 = 0x0010_0000;
    const FOFX_ADDUNDORECORD: u32 = 0x2000_0000;
    const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x0080;

    const CLSID_FILE_OPERATION: GUID = GUID::from_u128(0x3ad05575_8857_4850_9277_11b85bdb8e09);
    const IID_IFILE_OPERATION: GUID = GUID::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
    const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
    const IID_IFILE_OPERATION_PROGRESS_SINK: GUID = GUID::from_u128(0x04b0f1a7_9490_44bc_96e1_4296a31252e2);
    const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);

    #[repr(C)]
    struct IUnknownVtbl {
        query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct IFileOperationVtbl {
        base: IUnknownVtbl,
        advise: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut u32) -> HRESULT,
        unadvise: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
        set_operation_flags: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
        set_progress_message: *const c_void,
        set_progress_dialog: *const c_void,
        set_properties: *const c_void,
        set_owner_window: *const c_void,
        apply_properties_to_item: *const c_void,
        apply_properties_to_items: *const c_void,
        rename_item: *const c_void,
        rename_items: *const c_void,
        move_item: *const c_void,
        move_items: *const c_void,
        copy_item: *const c_void,
        copy_items: *const c_void,
        delete_item: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT,
        delete_items: *const c_void,
        new_item: *const c_void,
        perform_operations: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        get_any_operations_aborted: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT,
    }

    #[repr(C)]
    struct IFileOperationProgressSinkVtbl {
        base: IUnknownVtbl,
        start_operations: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        finish_operations: unsafe extern "system" fn(*mut c_void, HRESULT) -> HRESULT,
        pre_rename_item: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *const u16) -> HRESULT,
        post_rename_item:
            unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *const u16, HRESULT, *mut c_void) -> HRESULT,
        pre_move_item: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void, *const u16) -> HRESULT,
        post_move_item: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *mut c_void,
            *mut c_void,
            *const u16,
            HRESULT,
            *mut c_void,
        ) -> HRESULT,
        pre_copy_item: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void, *const u16) -> HRESULT,
        post_copy_item: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *mut c_void,
            *mut c_void,
            *const u16,
            HRESULT,
            *mut c_void,
        ) -> HRESULT,
        pre_delete_item: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT,
        post_delete_item: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, HRESULT, *mut c_void) -> HRESULT,
        pre_new_item: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *const u16) -> HRESULT,
        post_new_item: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *mut c_void,
            *const u16,
            *const u16,
            u32,
            HRESULT,
            *mut c_void,
        ) -> HRESULT,
        update_progress: unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT,
        reset_timer: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        pause_timer: unsafe extern "system" fn(*mut c_void) -> HRESULT,
        resume_timer: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    }

    #[derive(Default)]
    struct SinkState {
        /// How often the shell set out to delete something. A folder goes as one thing: a second
        /// call means that it would go through the contents instead.
        items: AtomicU32,
        refused_nuke: AtomicBool,
        recycled: AtomicBool,
    }

    #[repr(C)]
    struct RecycleOnlySink {
        vtbl: *const IFileOperationProgressSinkVtbl,
        refs: AtomicU32,
        state: Arc<SinkState>,
    }

    fn guid_eq(a: GUID, b: GUID) -> bool {
        a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
    }

    unsafe extern "system" fn sink_qi(this: *mut c_void, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        if ppv.is_null() {
            return E_NOINTERFACE;
        }
        // SAFETY: `riid` is provided by COM; compare by value against known IIDs.
        let iid = unsafe { *riid };
        if guid_eq(iid, IID_IUNKNOWN) || guid_eq(iid, IID_IFILE_OPERATION_PROGRESS_SINK) {
            unsafe {
                *ppv = this;
                sink_add_ref(this);
            }
            S_OK
        } else {
            unsafe { *ppv = ptr::null_mut() };
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn sink_add_ref(this: *mut c_void) -> u32 {
        // SAFETY: `this` is a live `RecycleOnlySink` allocated by `Box::into_raw`.
        let sink = unsafe { &*(this as *const RecycleOnlySink) };
        sink.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn sink_release(this: *mut c_void) -> u32 {
        // SAFETY: `this` is a live `RecycleOnlySink` allocated by `Box::into_raw`.
        let prev = unsafe { (&*(this as *const RecycleOnlySink)).refs.fetch_sub(1, Ordering::Release) };
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            // SAFETY: refcount reached zero; reclaim the allocation once.
            unsafe { drop(Box::from_raw(this as *mut RecycleOnlySink)) };
            0
        } else {
            prev - 1
        }
    }

    unsafe extern "system" fn sink_ok_0(_: *mut c_void) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn sink_ok_1(_: *mut c_void, _: HRESULT) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn sink_ok_2(_: *mut c_void, _: u32, _: u32) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn sink_ok_3(_: *mut c_void, _: u32, _: *mut c_void, _: *const u16) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn sink_ok_4(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: *mut c_void,
        _: *const u16,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn sink_ok_5(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: *const u16,
        _: HRESULT,
        _: *mut c_void,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn sink_ok_6(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: *mut c_void,
        _: *const u16,
        _: HRESULT,
        _: *mut c_void,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn sink_ok_7(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: *const u16,
        _: *const u16,
        _: u32,
        _: HRESULT,
        _: *mut c_void,
    ) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn sink_pre_delete(this: *mut c_void, flags: u32, _item: *mut c_void) -> HRESULT {
        // SAFETY: `this` is a live `RecycleOnlySink`.
        let sink = unsafe { &*(this as *const RecycleOnlySink) };
        let first = sink.state.items.fetch_add(1, Ordering::AcqRel) == 0;
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE == 0 || !first {
            sink.state.refused_nuke.store(true, Ordering::Release);
            return E_ABORT;
        }
        S_OK
    }

    unsafe extern "system" fn sink_post_delete(
        this: *mut c_void,
        _flags: u32,
        _item: *mut c_void,
        hr_delete: HRESULT,
        newly_created: *mut c_void,
    ) -> HRESULT {
        // SAFETY: `this` is a live `RecycleOnlySink`.
        let sink = unsafe { &*(this as *const RecycleOnlySink) };
        if hr_delete >= 0 && !newly_created.is_null() {
            sink.state.recycled.store(true, Ordering::Release);
        }
        S_OK
    }

    static SINK_VTBL: IFileOperationProgressSinkVtbl = IFileOperationProgressSinkVtbl {
        base: IUnknownVtbl { query_interface: sink_qi, add_ref: sink_add_ref, release: sink_release },
        start_operations: sink_ok_0,
        finish_operations: sink_ok_1,
        pre_rename_item: sink_ok_3,
        post_rename_item: sink_ok_5,
        pre_move_item: sink_ok_4,
        post_move_item: sink_ok_6,
        pre_copy_item: sink_ok_4,
        post_copy_item: sink_ok_6,
        pre_delete_item: sink_pre_delete,
        post_delete_item: sink_post_delete,
        pre_new_item: sink_ok_3,
        post_new_item: sink_ok_7,
        update_progress: sink_ok_2,
        reset_timer: sink_ok_0,
        pause_timer: sink_ok_0,
        resume_timer: sink_ok_0,
    };

    struct ComPtr(*mut c_void);

    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid COM interface pointer with an `IUnknownVtbl` at slot 0.
                unsafe {
                    let vtbl = *(self.0 as *const *const IUnknownVtbl);
                    ((*vtbl).release)(self.0);
                }
            }
        }
    }

    struct ComInit(bool);

    impl Drop for ComInit {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: matches a successful `CoInitializeEx` on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    pub(super) fn recycle_only(plain: &Path) -> io::Result<()> {
        let wide: Vec<u16> = plain.as_os_str().encode_wide().chain([0]).collect();
        if wide[..wide.len() - 1].contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path holds a NUL"));
        }
        // SAFETY: initializing COM STA for this call.
        let init_hr =
            unsafe { CoInitializeEx(ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
        if init_hr == RPC_E_CHANGED_MODE {
            let owned = plain.to_path_buf();
            return std::thread::spawn(move || recycle_only(&owned))
                .join()
                .map_err(|_| io::Error::other("Recycle Bin worker panicked"))?;
        }
        if init_hr != S_OK && init_hr != S_FALSE {
            return Err(io::Error::other(format!("could not initialize Windows shell (0x{:08x})", init_hr as u32)));
        }
        let _com = ComInit(true);

        let mut raw_op = ptr::null_mut();
        // SAFETY: valid CLSID, IID and out pointer with COM initialized.
        let hr = unsafe {
            CoCreateInstance(&CLSID_FILE_OPERATION, ptr::null_mut(), CLSCTX_ALL, &IID_IFILE_OPERATION, &mut raw_op)
        };
        if hr < 0 || raw_op.is_null() {
            return Err(io::Error::other(format!("could not create Windows file operation (0x{:08x})", hr as u32)));
        }
        let op = ComPtr(raw_op);

        let mut raw_item = ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated; `raw_item` receives an owned `IShellItem`.
        let hr =
            unsafe { SHCreateItemFromParsingName(wide.as_ptr(), ptr::null_mut(), &IID_ISHELL_ITEM, &mut raw_item) };
        if hr < 0 || raw_item.is_null() {
            return Err(io::Error::other(format!("the shell could not open the path (0x{:08x})", hr as u32)));
        }
        let item = ComPtr(raw_item);

        let state = Arc::new(SinkState::default());
        let sink = ComPtr(Box::into_raw(Box::new(RecycleOnlySink {
            vtbl: &SINK_VTBL,
            refs: AtomicU32::new(1),
            state: state.clone(),
        })) as *mut c_void);

        // A file named `x.html` would otherwise take a folder `x_files` beside it along, and the
        // folder the file.
        let whole = if plain.is_dir() { 0 } else { FOF_NORECURSION };
        let flags = (FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_NO_CONNECTED_ELEMENTS | whole)
            | FOFX_RECYCLEONDELETE
            | FOFX_EARLYFAILURE
            | FOFX_ADDUNDORECORD;

        // SAFETY: `op.0` is a valid `IFileOperation`, `item.0` is a valid `IShellItem`, and `sink.0`
        // is a valid `IFileOperationProgressSink`.
        unsafe {
            let vtbl = *(op.0 as *const *const IFileOperationVtbl);
            let hr = ((*vtbl).set_operation_flags)(op.0, flags);
            if hr < 0 {
                return Err(io::Error::other(format!("could not configure Recycle Bin flags (0x{:08x})", hr as u32)));
            }
            let hr = ((*vtbl).delete_item)(op.0, item.0, sink.0);
            if hr < 0 {
                return Err(io::Error::other(format!("could not queue Recycle Bin move (0x{:08x})", hr as u32)));
            }
            let hr = ((*vtbl).perform_operations)(op.0);
            if state.refused_nuke.load(Ordering::Acquire) {
                return Err(io::Error::other(
                    "the shell would have deleted it permanently instead of moving it to the Recycle Bin",
                ));
            }
            if hr < 0 {
                return Err(io::Error::other(format!("the shell refused to recycle it (0x{:08x})", hr as u32)));
            }
            let mut aborted = 0i32;
            let hr = ((*vtbl).get_any_operations_aborted)(op.0, &mut aborted);
            if hr < 0 || aborted != 0 {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "it was not moved (cancelled)"));
            }
        }
        if !state.recycled.load(Ordering::Acquire) {
            return Err(io::Error::other("the shell did not confirm a Recycle Bin entry"));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn progress_sink_aborts_permanent_delete_and_requires_recycled_item() {
            let state = Arc::new(SinkState::default());
            let sink = ComPtr(Box::into_raw(Box::new(RecycleOnlySink {
                vtbl: &SINK_VTBL,
                refs: AtomicU32::new(1),
                state: state.clone(),
            })) as *mut c_void);

            // Without TSF_DELETE_RECYCLE_IF_POSSIBLE, PreDeleteItem must abort with E_ABORT.
            // SAFETY: `sink.0` is a live `RecycleOnlySink`.
            let hr = unsafe { sink_pre_delete(sink.0, 0, ptr::null_mut()) };
            assert_eq!(hr, E_ABORT);
            assert!(state.refused_nuke.load(Ordering::Acquire));

            // With TSF_DELETE_RECYCLE_IF_POSSIBLE, PreDeleteItem allows recycling.
            state.refused_nuke.store(false, Ordering::Release);
            state.items.store(0, Ordering::Release);
            let hr = unsafe { sink_pre_delete(sink.0, TSF_DELETE_RECYCLE_IF_POSSIBLE, ptr::null_mut()) };
            assert_eq!(hr, S_OK);
            assert!(!state.refused_nuke.load(Ordering::Acquire));
            // The shell going on to a second item takes a folder apart.
            // SAFETY: as above.
            let hr = unsafe { sink_pre_delete(sink.0, TSF_DELETE_RECYCLE_IF_POSSIBLE, ptr::null_mut()) };
            assert_eq!(hr, E_ABORT);

            // PostDeleteItem with NULL newly_created (permanent delete) does not confirm recycling.
            let hr = unsafe {
                sink_post_delete(sink.0, TSF_DELETE_RECYCLE_IF_POSSIBLE, ptr::null_mut(), S_OK, ptr::null_mut())
            };
            assert_eq!(hr, S_OK);
            assert!(!state.recycled.load(Ordering::Acquire));

            // PostDeleteItem with non-NULL newly_created and S_OK confirms recycling.
            let sentinel = ptr::dangling_mut::<c_void>();
            let hr =
                unsafe { sink_post_delete(sink.0, TSF_DELETE_RECYCLE_IF_POSSIBLE, ptr::null_mut(), S_OK, sentinel) };
            assert_eq!(hr, S_OK);
            assert!(state.recycled.load(Ordering::Acquire));
        }
    }
}

#[cfg(windows)]
fn is_ascii_alpha_u16(u: u16) -> bool {
    (b'A' as u16..=b'Z' as u16).contains(&u) || (b'a' as u16..=b'z' as u16).contains(&u)
}

#[cfg(windows)]
fn is_windows_device_name(part: &std::ffi::OsStr) -> bool {
    let Some(text) = part.to_str() else { return false };
    let stem = text.split('.').next().unwrap_or(text).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// What deleting a session moves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The one real transcript file, after following links: the same transcript reached from
    /// several accounts through the shared `projects` junction is this one file.
    pub transcript: PathBuf,
    /// `<session id>/` (or `<session id>.undo/` for native sessions) beside the transcript, when it is a real folder.
    pub folder: Option<PathBuf>,
    /// That folder is a link (a junction or symbolic link): left in place, never followed.
    pub linked_folder: Option<PathBuf>,
    /// Extra sidecar folders owned exclusively by this session (e.g. `<session id>.agents/` for native sessions).
    pub extra_dirs: Vec<PathBuf>,
    /// Extra sidecar files owned exclusively by this session (e.g. `<session id>.parts` for native sessions).
    pub extra_files: Vec<PathBuf>,
}

/// What deleting `id`, whose transcript the index found at `file`, would move. Refuses anything
/// that is not a session transcript in a `projects/<folder>/` folder: a different id, a link, a
/// folder, a missing file.
pub fn plan(file: &Path, id: &str) -> Result<Plan, Refusal> {
    crate::launch::validate_session_id(id)?;
    let named = file.file_stem().and_then(|s| s.to_str()).is_some_and(|stem| stem.eq_ignore_ascii_case(id))
        && file.extension().is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
    if !named {
        return Err(Refusal::Invalid("That file is not this session's transcript. Nothing was deleted.".into()));
    }
    let gone = |e: io::Error| Refusal::Io(format!("Could not read {}: {e}. Nothing was deleted.", file.display()));
    let meta = std::fs::symlink_metadata(file).map_err(gone)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(Refusal::Invalid(format!(
            "{} is not a plain file (a link or a folder). Nothing was deleted.",
            file.display()
        )));
    }
    let transcript = std::fs::canonicalize(file).map_err(gone)?;
    let folder_of =
        transcript.parent().filter(|p| p.parent().and_then(Path::file_name).is_some_and(|n| n == "projects"));
    let Some(parent) = folder_of else {
        return Err(Refusal::Invalid(format!(
            "{} is not in a Claude Code projects folder. Nothing was deleted.",
            transcript.display()
        )));
    };
    let own = parent.join(transcript.file_stem().unwrap_or_default());
    let (folder, linked_folder) = match std::fs::symlink_metadata(&own) {
        Ok(m) if is_link(&m) => (None, Some(own)),
        Ok(m) if m.is_dir() => (Some(own), None),
        _ => (None, None),
    };
    Ok(Plan { transcript, folder, linked_folder, extra_dirs: Vec::new(), extra_files: Vec::new() })
}

/// Canonical `<settings>/native` root when it exists.
pub fn native_root(roots: &Roots) -> Option<PathBuf> {
    std::fs::canonicalize(roots.config_file().with_file_name("native")).ok()
}

/// True when `canonical_transcript` lives directly inside `<native_root>/<folder>/`.
pub fn in_native_root(canonical_transcript: &Path, root: &Path) -> bool {
    canonical_transcript.parent().and_then(Path::parent) == Some(root)
}

/// Plans deletion of a native agent transcript (`<settings>/native/<folder>/<id>.jsonl`), its
/// `.undo` and `.agents` folders (when real directories) and `.parts` sidecar (when a plain file).
/// Never touches `<id>.lock`.
pub fn plan_native(roots: &Roots, file: &Path, id: &str) -> Result<Plan, Refusal> {
    if !crate::native_lock::valid_native_id(id) {
        return Err(Refusal::Invalid("That session id is not valid. Nothing was deleted.".into()));
    }
    let named = file.file_stem().and_then(|s| s.to_str()).is_some_and(|stem| stem.eq_ignore_ascii_case(id))
        && file.extension().is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
    if !named {
        return Err(Refusal::Invalid("That file is not this session's transcript. Nothing was deleted.".into()));
    }
    let gone = |e: io::Error| Refusal::Io(format!("Could not read {}: {e}. Nothing was deleted.", file.display()));
    let meta = std::fs::symlink_metadata(file).map_err(gone)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(Refusal::Invalid(format!(
            "{} is not a plain file (a link or a folder). Nothing was deleted.",
            file.display()
        )));
    }
    let transcript = std::fs::canonicalize(file).map_err(gone)?;
    let _root = native_root(roots).filter(|r| in_native_root(&transcript, r)).ok_or_else(|| {
        Refusal::Invalid(format!("{} is not in the native sessions folder. Nothing was deleted.", transcript.display()))
    })?;
    let undo = transcript.with_extension("undo");
    let (folder, mut linked_folder) = match std::fs::symlink_metadata(&undo) {
        Ok(m) if is_link(&m) => (None, Some(undo)),
        Ok(m) if m.is_dir() => (Some(undo), None),
        Ok(_) => (None, None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (None, None),
        Err(e) => {
            return Err(Refusal::Io(format!(
                "Could not inspect undo sidecar {}: {e}. Nothing was deleted.",
                undo.display()
            )));
        }
    };
    let mut extra_dirs = Vec::new();
    let agents = transcript.with_extension("agents");
    match std::fs::symlink_metadata(&agents) {
        Ok(m) if is_link(&m) => {
            if linked_folder.is_none() {
                linked_folder = Some(agents);
            }
        }
        Ok(m) if m.is_dir() => extra_dirs.push(agents),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(Refusal::Io(format!(
                "Could not inspect subagents folder {}: {e}. Nothing was deleted.",
                agents.display()
            )));
        }
    }
    let mut extra_files = Vec::new();
    let parts = transcript.with_extension("parts");
    match std::fs::symlink_metadata(&parts) {
        Ok(m) if m.is_file() && !is_link(&m) => extra_files.push(parts),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(Refusal::Io(format!(
                "Could not inspect summary cache {}: {e}. Nothing was deleted.",
                parts.display()
            )));
        }
    }
    Ok(Plan { transcript, folder, linked_folder, extra_dirs, extra_files })
}

fn is_native_path(roots: &Roots, file: &Path) -> bool {
    let Some(root) = native_root(roots) else { return false };
    std::fs::canonicalize(file).is_ok_and(|canonical| in_native_root(&canonical, &root))
}

/// Canonical `projects/` roots for every configured account.
pub fn account_projects_roots(config: &Config) -> Vec<PathBuf> {
    config.accounts.iter().filter_map(|a| std::fs::canonicalize(a.cli_dir.join("projects")).ok()).collect()
}

/// True when `canonical_transcript` lives directly inside `<account>/projects/<project>/`.
pub fn in_account_projects(canonical_transcript: &Path, projects_roots: &[PathBuf]) -> bool {
    let Some(projects_dir) = canonical_transcript.parent().and_then(Path::parent) else {
        return false;
    };
    projects_dir.file_name().is_some_and(|n| n == "projects")
        && projects_roots.iter().any(|root| projects_dir == root.as_path())
}

/// What a deletion did: the transcript is in the Recycle Bin (or deleted permanently when
/// `permanent` is true); the folder may not be.
#[derive(Debug)]
pub struct Outcome {
    pub plan: Plan,
    /// Why the session's own folder was not moved, when it was not.
    pub folder_error: Option<String>,
    /// True when the item was deleted permanently after explicit user confirmation.
    pub permanent: bool,
}

/// Why a manual recycle could not proceed without asking about permanent deletion.
#[derive(Debug)]
pub enum ManualError {
    /// An item in the plan cannot go to the Recycle Bin; nothing was moved.
    NeedsPermanent { why: String, plan: Box<Plan> },
    /// Refused for another reason; nothing was moved.
    Refused(Refusal),
}

impl From<Refusal> for ManualError {
    fn from(r: Refusal) -> Self {
        Self::Refused(r)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Manual Delete: check Recycle Bin first; if it refuses, return `NeedsPermanent` so the UI
    /// asks the user before removing anything for good.
    ManualRecycle,
    /// Manual Delete after the user explicitly confirmed permanent deletion.
    ManualPermanent,
    /// Unattended delete (handed-over cleanup, copy/handover after-delete): Recycle Bin only,
    /// refused before anything moves if the Recycle Bin cannot take it.
    Unattended,
}

/// Deletes session `id` (transcript at `file`) into `bin`. Under the launch lock, the running
/// check of every account is made again, then `also` (the window's own checks: pins, tabs);
/// any of them refuses and nothing is moved. Refuses items outside configured account roots,
/// ambiguous session ids, and items the Recycle Bin cannot take.
pub fn delete(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
) -> Result<Outcome, Refusal> {
    match delete_as(roots, config, id, file, bin, also, Mode::Unattended) {
        Ok(outcome) => Ok(outcome),
        Err(ManualError::Refused(r)) => Err(r),
        Err(ManualError::NeedsPermanent { why, .. }) => {
            Err(Refusal::Io(format!("It was kept: {why}, so it cannot go to the Recycle Bin. Nothing was deleted.")))
        }
    }
}

/// Manual Delete from the list: checks the Recycle Bin before moving anything, and returns
/// [`ManualError::NeedsPermanent`] instead of deleting permanently if the Recycle Bin refuses.
pub fn delete_manual(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
) -> Result<Outcome, ManualError> {
    delete_as(roots, config, id, file, bin, also, Mode::ManualRecycle)
}

/// Manual Delete after the user explicitly confirmed permanent deletion: re-runs every safety
/// check under the delete lock, then removes the transcript and its folder permanently.
pub fn delete_permanently(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
) -> Result<Outcome, Refusal> {
    match delete_as(roots, config, id, file, bin, also, Mode::ManualPermanent) {
        Ok(outcome) => Ok(outcome),
        Err(ManualError::Refused(r)) => Err(r),
        Err(ManualError::NeedsPermanent { why, .. }) => Err(Refusal::Io(why)),
    }
}

/// As [`delete`], started by Switch itself (after a handover, from a timer) rather than by the
/// user's Delete: what the shell could not put in the Recycle Bin ([`Bin::check`]) is kept, with
/// the reason, before anything moves, and never reaches permanent deletion.
pub fn delete_unattended(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
) -> Result<Outcome, Refusal> {
    match delete_as(roots, config, id, file, bin, also, Mode::Unattended) {
        Ok(outcome) => Ok(outcome),
        Err(ManualError::Refused(r)) => Err(r),
        Err(ManualError::NeedsPermanent { why, .. }) => Err(Refusal::Io(format!(
            "It was kept: {why}, so it cannot go to the Recycle Bin. Delete it from the list to be asked about deleting it permanently. Nothing was deleted."
        ))),
    }
}

fn delete_as(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
    mode: Mode,
) -> Result<Outcome, ManualError> {
    let inner = crate::launch::with_delete_check(roots, config, id, || {
        let (plan, _native_lock, _parts_lock) = if is_native_path(roots, file) {
            // Acquire the real exclusive writer lock BEFORE any validation, ambiguity check,
            // sidecar planning, or caller `also()` check so no concurrent writer can sneak a turn
            // in between check and deletion.
            if !crate::native_lock::valid_native_id(id) {
                return Err(Refusal::Invalid("That session id is not valid. Nothing was deleted.".into()));
            }
            let canonical_before = std::fs::canonicalize(file)
                .map_err(|e| Refusal::Io(format!("Could not read {}: {e}. Nothing was deleted.", file.display())))?;
            let root = native_root(roots).filter(|r| in_native_root(&canonical_before, r)).ok_or_else(|| {
                Refusal::Invalid(format!(
                    "{} is not in the native sessions folder. Nothing was deleted.",
                    canonical_before.display()
                ))
            })?;
            let _ = root;
            let lock = crate::native_lock::try_lock(&canonical_before).map_err(Refusal::Invalid)?;
            // B4: unconditionally coordinate with summary-parts cache writers BEFORE planning so
            // even the first concurrent `.parts` creation cannot race with deletion.
            let parts_path = canonical_before.with_extension("parts");
            let parts_lock =
                crate::util::lock_beside_until(&parts_path, std::time::Instant::now(), || true).map_err(|_| {
                    Refusal::Invalid("A summary cache writer is using this session. Try again in a moment.".into())
                })?;
            let (ambiguous, partial) = crate::sessions::ambiguous_native_ids(roots);
            if partial {
                return Err(Refusal::Invalid(
                    "Could not check all native session folders for duplicate session ids. Nothing was deleted.".into(),
                ));
            }
            if ambiguous.contains(&id.to_ascii_lowercase()) {
                return Err(Refusal::Invalid(
                    "Another folder holds a native transcript with the same session id. Nothing was deleted.".into(),
                ));
            }
            let plan = plan_native(roots, file, id)?;
            also().map_err(Refusal::Invalid)?;
            (plan, Some(lock), vec![parts_lock])
        } else {
            also().map_err(Refusal::Invalid)?;
            let plan = plan(file, id)?;
            let projects_roots = account_projects_roots(config);
            if !in_account_projects(&plan.transcript, &projects_roots) {
                return Err(Refusal::Invalid(format!(
                    "{} is outside configured account folders. Nothing was deleted.",
                    plan.transcript.display()
                )));
            }
            let (ambiguous, partial) = crate::sessions::ambiguous_transcript_ids(config);
            if partial {
                return Err(Refusal::Invalid(
                    "Could not check all account folders for duplicate session ids. Nothing was deleted.".into(),
                ));
            }
            if ambiguous.contains(&id.to_ascii_lowercase()) {
                return Err(Refusal::Invalid(
                    "Another account holds a transcript with the same session id. Nothing was deleted.".into(),
                ));
            }
            (plan, None, Vec::new())
        };
        let items: Vec<&Path> = std::iter::once(plan.transcript.as_path())
            .chain(plan.folder.as_deref())
            .chain(plan.extra_dirs.iter().map(PathBuf::as_path))
            .chain(plan.extra_files.iter().map(PathBuf::as_path))
            .collect();
        let collect_sidecars = |op: &dyn Fn(&Path) -> io::Result<()>| -> Option<String> {
            let mut errors = Vec::new();
            if let Some(f) = &plan.folder
                && let Err(e) = op(f)
            {
                errors.push(format!("{}: {e}", f.display()));
            }
            for dir in &plan.extra_dirs {
                if let Err(e) = op(dir) {
                    errors.push(format!("{}: {e}", dir.display()));
                }
            }
            for extra in &plan.extra_files {
                if let Err(e) = op(extra) {
                    errors.push(format!("{}: {e}", extra.display()));
                }
            }
            (!errors.is_empty()).then(|| errors.join("; "))
        };
        match mode {
            Mode::ManualRecycle => {
                if let Err(e) = bin.check(&items) {
                    return Ok(Err(ManualError::NeedsPermanent { why: e.to_string(), plan: Box::new(plan) }));
                }
                check_room(bin, &items).map_err(no_room)?;
                recycle(bin, &plan.transcript).map_err(|e| {
                    Refusal::Io(format!("The transcript was not moved to the Recycle Bin ({e}). Nothing was deleted."))
                })?;
                let folder_error = collect_sidecars(&|p| recycle(bin, p));
                Ok(Ok(Outcome { plan, folder_error, permanent: false }))
            }
            Mode::Unattended => {
                bin.check(&items).map_err(|e| {
                    Refusal::Io(format!(
                        "It was kept: {e}, so it cannot go to the Recycle Bin. Delete it from the list to be asked about deleting it permanently. Nothing was deleted."
                    ))
                })?;
                check_room(bin, &items).map_err(no_room)?;
                recycle(bin, &plan.transcript).map_err(|e| {
                    Refusal::Io(format!("The transcript was not moved to the Recycle Bin ({e}). Nothing was deleted."))
                })?;
                let folder_error = collect_sidecars(&|p| recycle(bin, p));
                Ok(Ok(Outcome { plan, folder_error, permanent: false }))
            }
            Mode::ManualPermanent => {
                remove_permanently(bin, &plan.transcript).map_err(|e| {
                    Refusal::Io(format!("The transcript was not deleted permanently ({e}). Nothing was deleted."))
                })?;
                let folder_error = collect_sidecars(&|p| remove_permanently(bin, p));
                Ok(Ok(Outcome { plan, folder_error, permanent: true }))
            }
        }
    });
    match inner {
        Ok(result) => result,
        Err(refusal) => Err(ManualError::Refused(refusal)),
    }
}

/// A bin without room refuses the whole session, and never leads to the question about deleting it
/// for good.
fn no_room(e: io::Error) -> Refusal {
    Refusal::Io(format!("It was kept: {e}. Nothing was deleted."))
}

/// Moves `path` when the bin has room for it, and checks it is gone.
fn recycle(bin: &dyn Bin, path: &Path) -> io::Result<()> {
    let _one = one_move();
    check_room(bin, &[path])?;
    bin.recycle(path)?;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(io::Error::other("it is still there")),
    }
}

/// Removes `path` permanently and checks it is gone.
fn remove_permanently(bin: &dyn Bin, path: &Path) -> io::Result<()> {
    bin.remove_permanently(path)?;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(io::Error::other("it is still there")),
    }
}

/// A stand-in Recycle Bin for tests: moves into a folder of its own and records what it moved.
/// It refuses paths outside `allowed`, so a test can never move anything else.
#[doc(hidden)]
pub struct FolderBin {
    pub dir: PathBuf,
    pub allowed: PathBuf,
    pub moved: std::sync::Mutex<Vec<PathBuf>>,
    pub removed_permanently: std::sync::Mutex<Vec<PathBuf>>,
    /// Refuse paths whose name is this (a failure to report).
    pub refuse: Option<String>,
    /// The most it holds, in bytes; what lies in `dir` counts. The error is one of reading it.
    pub limit: Option<Result<u64, String>>,
}

impl FolderBin {
    pub fn new(dir: PathBuf, allowed: PathBuf) -> Self {
        let (moved, removed_permanently) = Default::default();
        Self { dir, allowed, moved, removed_permanently, refuse: None, limit: None }
    }

    pub fn with_limit(self, limit: Result<u64, &str>) -> Self {
        Self { limit: Some(limit.map_err(str::to_owned)), ..self }
    }

    pub fn moved(&self) -> Vec<PathBuf> {
        self.moved.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn removed_permanently(&self) -> Vec<PathBuf> {
        self.removed_permanently.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Bin for FolderBin {
    fn room(&self, _path: &Path) -> io::Result<Option<Room>> {
        let Some(limit) = self.limit.clone() else { return Ok(None) };
        let limit = limit.map_err(io::Error::other)?;
        Ok(Some(Room { drive: self.dir.display().to_string(), used: size_of(&self.dir), limit }))
    }

    fn recycle(&self, path: &Path) -> io::Result<()> {
        let allowed = std::fs::canonicalize(&self.allowed)?;
        if !std::fs::canonicalize(path)?.starts_with(&allowed) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "outside the test folder"));
        }
        if self.refuse.as_deref().is_some_and(|name| path.file_name().is_some_and(|n| n == name)) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refused by the test"));
        }
        std::fs::create_dir_all(&self.dir)?;
        let mut moved = self.moved.lock().unwrap_or_else(|e| e.into_inner());
        let to = self.dir.join(format!("{}-{}", moved.len(), path.file_name().unwrap_or_default().to_string_lossy()));
        std::fs::rename(path, &to)?;
        moved.push(path.to_path_buf());
        Ok(())
    }

    fn remove_permanently(&self, path: &Path) -> io::Result<()> {
        let allowed = std::fs::canonicalize(&self.allowed)?;
        if !std::fs::canonicalize(path)?.starts_with(&allowed) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "outside the test folder"));
        }
        if self.refuse.as_deref().is_some_and(|name| path.file_name().is_some_and(|n| n == name)) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refused by the test"));
        }
        remove_for_good(path)?;
        self.removed_permanently.lock().unwrap_or_else(|e| e.into_inner()).push(path.to_path_buf());
        Ok(())
    }

    #[cfg(windows)]
    fn contains_recycled(&self, _original: &Path, final_path: &Path) -> bool {
        let Ok(bin_dir) = std::fs::canonicalize(&self.dir) else { return false };
        final_path != bin_dir && final_path.parent() == Some(bin_dir.as_path())
    }
}

#[cfg(test)]
mod tests;
