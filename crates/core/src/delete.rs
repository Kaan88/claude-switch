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
    /// Moves one file or folder (with everything in it) out of the way, recoverably.
    fn recycle(&self, path: &Path) -> io::Result<()>;

    /// Moves one file to the Recycle Bin only, never falling back to a permanent delete.
    fn recycle_only(&self, path: &Path) -> io::Result<()> {
        self.recycle(path)
    }

    /// Before anything moves: whether these can go there without the shell asking to delete
    /// them permanently instead (no Recycle Bin on the drive, too large for it). A deletion can
    /// start from a timer (after a handover), where such a question would hold the window: the
    /// session is then kept, with the reason (release review of 0.1.17, 4).
    fn check(&self, _paths: &[&Path]) -> io::Result<()> {
        Ok(())
    }

    /// Checks whether a single file can go to the Recycle Bin without ever falling back to a
    /// permanent delete.
    fn check_recycle_only(&self, path: &Path) -> io::Result<()> {
        self.check(&[path])
    }

    /// Removes one file or folder permanently (only after the user explicitly confirmed permanent
    /// deletion). Never called by unattended deletions.
    fn remove_permanently(&self, path: &Path) -> io::Result<()> {
        remove_for_good(path)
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
    fn recycle_only(&self, path: &Path) -> io::Result<()> {
        let plain = exact_shell_path(path)?;
        recycle_windows_shell(&plain)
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
            if let Some(why) = windows_bin::refuses(&plain, size_of(path)) {
                return Err(io::Error::other(why));
            }
        }
        #[cfg(not(windows))]
        let _ = path;
        Ok(())
    }
}

/// Past this full-path length (UTF-16 units) the Recycle Bin refuses a folder tree: MAX_PATH less
/// room for its own folder (`C:\$Recycle.Bin\<SID>\$R…`).
pub const TOO_LONG: usize = 200;

/// Maximum single-file path length (UTF-16 units) accepted by `SHFileOperationW` (`MAX_PATH - 1`).
/// A single recycled file is stored flat as `$Rxxxxxx.<ext>` inside `$Recycle.Bin`, so only the
/// input path itself is bounded by `MAX_PATH`.
#[cfg(windows)]
pub(crate) const MAX_SHELL_FILE_PATH: usize = 259;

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
/// and within [`MAX_SHELL_FILE_PATH`]).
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
    if stripped_wide.len() > MAX_SHELL_FILE_PATH {
        return Err(io::Error::other("the path is too long for the Recycle Bin"));
    }
    Ok(stripped)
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
    Ok(Plan { transcript, folder, linked_folder })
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
    NeedsPermanent { why: String, plan: Plan },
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
        let items: Vec<&Path> = std::iter::once(plan.transcript.as_path()).chain(plan.folder.as_deref()).collect();
        match mode {
            Mode::ManualRecycle => {
                if let Err(e) = bin.check(&items) {
                    return Ok(Err(ManualError::NeedsPermanent { why: e.to_string(), plan }));
                }
                recycle(bin, &plan.transcript).map_err(|e| {
                    Refusal::Io(format!("The transcript was not moved to the Recycle Bin ({e}). Nothing was deleted."))
                })?;
                let folder_error = plan.folder.as_ref().and_then(|f| recycle(bin, f).err()).map(|e| e.to_string());
                Ok(Ok(Outcome { plan, folder_error, permanent: false }))
            }
            Mode::Unattended => {
                bin.check(&items).map_err(|e| {
                    Refusal::Io(format!(
                        "It was kept: {e}, so it cannot go to the Recycle Bin. Delete it from the list to be asked about deleting it permanently. Nothing was deleted."
                    ))
                })?;
                recycle(bin, &plan.transcript).map_err(|e| {
                    Refusal::Io(format!("The transcript was not moved to the Recycle Bin ({e}). Nothing was deleted."))
                })?;
                let folder_error = plan.folder.as_ref().and_then(|f| recycle(bin, f).err()).map(|e| e.to_string());
                Ok(Ok(Outcome { plan, folder_error, permanent: false }))
            }
            Mode::ManualPermanent => {
                remove_permanently(bin, &plan.transcript).map_err(|e| {
                    Refusal::Io(format!("The transcript was not deleted permanently ({e}). Nothing was deleted."))
                })?;
                let folder_error =
                    plan.folder.as_ref().and_then(|f| remove_permanently(bin, f).err()).map(|e| e.to_string());
                Ok(Ok(Outcome { plan, folder_error, permanent: true }))
            }
        }
    });
    match inner {
        Ok(result) => result,
        Err(refusal) => Err(ManualError::Refused(refusal)),
    }
}

/// Moves `path` and checks it is gone.
fn recycle(bin: &dyn Bin, path: &Path) -> io::Result<()> {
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
}

impl FolderBin {
    pub fn new(dir: PathBuf, allowed: PathBuf) -> Self {
        Self { dir, allowed, moved: Default::default(), removed_permanently: Default::default(), refuse: None }
    }

    pub fn moved(&self) -> Vec<PathBuf> {
        self.moved.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn removed_permanently(&self) -> Vec<PathBuf> {
        self.removed_permanently.lock().unwrap_or_else(|e| e.into_inner()).clone()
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
}

#[cfg(test)]
mod tests;
