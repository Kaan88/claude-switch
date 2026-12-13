//! Deleting a session: its transcript, and the folder beside it that belongs only to it
//! (`<session id>/`: subagents, tool results), go to the Windows Recycle Bin, never further.
//! The desktop app's own records are not touched. Marks and kept summaries are the window's to
//! remove (`Marks::forget`, `meaning::Cache`). See DESIGN.md, "Deleting a session".

use std::io;
use std::path::{Path, PathBuf};

use crate::{Config, Refusal, Roots};

#[cfg(windows)]
mod recycle_only;

/// Where deleted files go. The real one is the Recycle Bin; tests use a folder of their own, so
/// no test ever touches the real Recycle Bin.
pub trait Bin: Send + Sync {
    /// Moves one file or folder (with everything in it) out of the way, recoverably.
    fn recycle(&self, path: &Path) -> io::Result<()>;

    /// Before anything moves: whether these can go there without the shell asking to delete
    /// them permanently instead (no Recycle Bin on the drive, too large for it). A deletion can
    /// start from a timer (after a handover), where such a question would hold the window: the
    /// session is then kept, with the reason (release review of 0.1.17, 4).
    fn check(&self, _paths: &[&Path]) -> io::Result<()> {
        Ok(())
    }

    /// Preflight for a recycle-only deletion ("Clean up duplicates…"): refuses anything that
    /// could not enter the Recycle Bin (including a path too long for it on Windows).
    fn check_recycle_only(&self, paths: &[&Path]) -> io::Result<()> {
        self.check(paths)
    }

    /// Fail-closed move to the Recycle Bin only ("Clean up duplicates…"): never falls back to a
    /// permanent delete, and fails if the item cannot be placed in the Recycle Bin at move time.
    fn recycle_only(&self, path: &Path) -> io::Result<()> {
        self.check_recycle_only(&[path])?;
        self.recycle(path)
    }
}

/// The size of a file, or of a folder with everything in it (links not followed).
pub fn size_of(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return 0 };
    if meta.is_dir() && !meta.file_type().is_symlink() {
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
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::UI::Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING,
            SHFILEOPSTRUCTW, SHFileOperationW,
        };
        let plain = shell_path(path);
        if !plain.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a full path"));
        }
        // The Recycle Bin takes no name near MAX_PATH: the shell asks to delete the item for good
        // and then leaves the long names behind. Such an item is removed here instead, whole and
        // without a question (owner, 2026-12-07).
        if longest_path(path) >= TOO_LONG {
            return remove_for_good(path);
        }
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

    /// The freedesktop Trash (`~/.local/share/Trash`, or the drive's own `.Trash-<uid>`).
    #[cfg(target_os = "linux")]
    fn recycle(&self, path: &Path) -> io::Result<()> {
        if !path.is_absolute() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a full path"));
        }
        trash::delete(path).map_err(|e| io::Error::other(format!("it was not moved to the Trash ({e})")))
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
                continue; // removed without a question (`recycle`)
            }
            if let Some(why) = windows_bin::refuses(&shell_path(path), size_of(path)) {
                return Err(io::Error::other(why));
            }
        }
        #[cfg(not(windows))]
        let _ = paths;
        Ok(())
    }

    fn check_recycle_only(&self, paths: &[&Path]) -> io::Result<()> {
        #[cfg(windows)]
        for path in paths {
            if too_long_for_bin(path) {
                return Err(io::Error::other(TOO_LONG_KEPT));
            }
            if let Some(why) = windows_bin::refuses(&shell_path(path), size_of(path)) {
                return Err(io::Error::other(why));
            }
        }
        #[cfg(not(windows))]
        let _ = paths;
        Ok(())
    }

    fn recycle_only(&self, path: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            let plain = shell_path(path);
            if !plain.is_absolute() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a full path"));
            }
            if too_long_for_bin(path) {
                return Err(io::Error::other(TOO_LONG_KEPT));
            }
            if let Some(why) = windows_bin::refuses(&plain, size_of(path)) {
                return Err(io::Error::other(why));
            }
            recycle_only::move_to_recycle_bin(&plain)
        }
        #[cfg(not(windows))]
        {
            self.recycle(path)
        }
    }
}

/// Past this full-path length (UTF-16 units) the Recycle Bin refuses a name: MAX_PATH less room
/// for its own folder (`C:\$Recycle.Bin\<SID>\$R…`).
pub const TOO_LONG: usize = 200;

/// Why [`Bin::check_recycle_only`] and [`Bin::recycle_only`] keep a session with a name that long.
pub const TOO_LONG_KEPT: &str = "its folder holds a name too long for the Recycle Bin";

/// Whether `path`, or anything below it, has a name the Windows Recycle Bin refuses ([`TOO_LONG`]).
pub fn too_long_for_bin(path: &Path) -> bool {
    #[cfg(windows)]
    {
        longest_path_strict(path) >= TOO_LONG
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

#[cfg(windows)]
fn longest_path_strict(path: &Path) -> usize {
    let own = shell_path(path).as_os_str().to_string_lossy().encode_utf16().count();
    let Ok(meta) = std::fs::symlink_metadata(path) else { return own };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return own;
    }
    let Ok(entries) = std::fs::read_dir(path) else { return usize::MAX };
    let mut max = own;
    for entry in entries {
        let Ok(entry) = entry else { return usize::MAX };
        max = max.max(longest_path_strict(&entry.path()));
    }
    max
}

/// The longest full path in `path` and below it (links not followed).
pub fn longest_path(path: &Path) -> usize {
    let own = path.as_os_str().to_string_lossy().encode_utf16().count();
    let Ok(meta) = std::fs::symlink_metadata(path) else { return own };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return own;
    }
    std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| longest_path(&e.path())).fold(own, usize::max)
}

/// Removes a file, or a folder with everything in it, without the Recycle Bin.
pub fn remove_for_good(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// What the shell would do with a file on its drive instead of moving it to the Recycle Bin:
/// the drive has none, is set to delete at once ("Don't move files to the Recycle Bin", per drive
/// or for all), or its bin is smaller than the file.
#[cfg(windows)]
mod windows_bin {
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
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

    pub(super) fn refuses(path: &Path, size: u64) -> Option<String> {
        let root = path.ancestors().last()?;
        let shown = root.display();
        let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
        let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
        // SAFETY: `root_wide` is NUL-terminated and `info` is sized as the call expects.
        if unsafe { SHQueryRecycleBinW(root_wide.as_ptr(), &mut info) } < 0 {
            return Some(format!("the drive {shown} has no Recycle Bin"));
        }
        let policy = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .any(|root| dword_in(root, POLICY, "NoRecycleFiles") == Some(1));
        if policy {
            return Some("a policy on this computer deletes files at once instead of using the Recycle Bin".into());
        }
        let mut volume = [0u16; 64];
        // SAFETY: `root_wide` ends in a backslash and a NUL; `volume` holds the 50 characters asked.
        let named = unsafe { GetVolumeNameForVolumeMountPointW(root_wide.as_ptr(), volume.as_mut_ptr(), 64) } != 0;
        let volume = String::from_utf16_lossy(&volume[..volume.iter().position(|&c| c == 0).unwrap_or(0)]);
        let guid =
            named.then(|| volume.find('{').zip(volume.find('}')).map(|(a, b)| volume[a..=b].to_owned())).flatten();
        let key = guid.map(|guid| format!(r"{BIT_BUCKET}\Volume\{guid}"));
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

/// What deleting a session moves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The one real transcript file, after following links: the same transcript reached from
    /// several accounts through the shared `projects` junction is this one file.
    pub transcript: PathBuf,
    /// `<session id>/` beside the transcript, when it is a real folder.
    pub folder: Option<PathBuf>,
    /// That folder is a link (a junction or symbolic link): left in place, never followed.
    pub linked_folder: Option<PathBuf>,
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
    if !meta.is_file() || meta.file_type().is_symlink() {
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
        Ok(m) if m.file_type().is_symlink() => (None, Some(own)),
        Ok(m) if m.is_dir() => (Some(own), None),
        _ => (None, None),
    };
    Ok(Plan { transcript, folder, linked_folder })
}

/// What a deletion did: the transcript is in the Recycle Bin; the folder may not be.
#[derive(Debug)]
pub struct Outcome {
    pub plan: Plan,
    /// Why the session's own folder was not moved, when it was not.
    pub folder_error: Option<String>,
}

/// Deletes session `id` (transcript at `file`) into `bin`. Under the launch lock, the running
/// check of every account is made again, then `also` (the window's own checks: pins, tabs);
/// any of them refuses and nothing is moved. The transcript goes first: if it does not move,
/// nothing else does. A folder that then does not move is reported in [`Outcome::folder_error`].
pub fn delete(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
) -> Result<Outcome, Refusal> {
    delete_as(roots, config, id, file, bin, also, false)
}

/// As [`delete`], started by Switch itself (after a handover, from a timer) rather than by the
/// user's Delete: what the shell could not put in the Recycle Bin ([`Bin::check`]) is kept, with
/// the reason, before anything moves, so no question about deleting for good can come up.
pub fn delete_unattended(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
) -> Result<Outcome, Refusal> {
    delete_as(roots, config, id, file, bin, also, true)
}

/// Recycle-only deletion for "Clean up duplicates…": runs under the launch lock, checks `also`,
/// validates the plan, runs [`Bin::check_recycle_only`], runs `verify` right before moving (after
/// the bin check, so content digests and sibling folders are re-verified at the last moment), and
/// moves only via [`Bin::recycle_only`] (never falling back to a permanent delete).
pub fn delete_to_bin(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
    verify: impl FnOnce(&Plan) -> Result<(), String>,
) -> Result<Outcome, Refusal> {
    crate::launch::with_delete_check(roots, config, id, || {
        also().map_err(Refusal::Invalid)?;
        let plan = plan(file, id)?;
        let items: Vec<&Path> = std::iter::once(plan.transcript.as_path()).chain(plan.folder.as_deref()).collect();
        bin.check_recycle_only(&items).map_err(|e| {
            Refusal::Io(format!("It was kept: {e}, so it cannot be moved to the Recycle Bin. Nothing was deleted."))
        })?;
        verify(&plan).map_err(Refusal::Invalid)?;
        recycle_with(|p| bin.recycle_only(p), &plan.transcript).map_err(|e| {
            Refusal::Io(format!("The transcript was not moved to the Recycle Bin ({e}). Nothing was deleted."))
        })?;
        let folder_error =
            plan.folder.as_ref().and_then(|f| recycle_with(|p| bin.recycle_only(p), f).err()).map(|e| e.to_string());
        Ok(Outcome { plan, folder_error })
    })
}

fn delete_as(
    roots: &Roots,
    config: &Config,
    id: &str,
    file: &Path,
    bin: &dyn Bin,
    also: impl FnOnce() -> Result<(), String>,
    unattended: bool,
) -> Result<Outcome, Refusal> {
    crate::launch::with_delete_check(roots, config, id, || {
        also().map_err(Refusal::Invalid)?;
        let plan = plan(file, id)?;
        if unattended {
            let items: Vec<&Path> = std::iter::once(plan.transcript.as_path()).chain(plan.folder.as_deref()).collect();
            bin.check(&items).map_err(|e| {
                Refusal::Io(format!(
                    "It was kept: {e}, so it would be deleted for good. Delete it from the list to be asked. Nothing was deleted."
                ))
            })?;
        }
        recycle(bin, &plan.transcript).map_err(|e| {
            Refusal::Io(format!("The transcript was not moved to the Recycle Bin ({e}). Nothing was deleted."))
        })?;
        let folder_error = plan.folder.as_ref().and_then(|f| recycle(bin, f).err()).map(|e| e.to_string());
        Ok(Outcome { plan, folder_error })
    })
}

/// Moves `path` and checks it is gone.
fn recycle(bin: &dyn Bin, path: &Path) -> io::Result<()> {
    recycle_with(|p| bin.recycle(p), path)
}

fn recycle_with(move_fn: impl FnOnce(&Path) -> io::Result<()>, path: &Path) -> io::Result<()> {
    move_fn(path)?;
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
    /// Refuse paths whose name is this (a failure to report).
    pub refuse: Option<String>,
}

impl FolderBin {
    pub fn new(dir: PathBuf, allowed: PathBuf) -> Self {
        Self { dir, allowed, moved: Default::default(), refuse: None }
    }

    pub fn moved(&self) -> Vec<PathBuf> {
        self.moved.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Bin for FolderBin {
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
}

#[cfg(test)]
mod tests;
