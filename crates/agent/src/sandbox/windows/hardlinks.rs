//! NTFS external hard-link scanner for Windows ProcessContainer auto mode (B8).
//!
//! Windows ProcessContainer restricts paths, not NTFS file IDs (MFT inodes). If a
//! file inside a writable root (`cwd` or an extra writable folder) is already hard-linked
//! to a path outside all writable roots (or to a read-only protected/denied path), a
//! sandboxed command writing to the in-project name would modify the outside file.
//!
//! Files whose hard links ALL lie inside the writable roots (and outside protected/denied
//! paths) are normal — Cargo's `target` directory creates many of them — and are allowed.
//! Any file whose link count or link names cannot be read, or any incomplete scan, fails
//! closed (treated as linked outside so commands ask for approval instead of running
//! automatically).
//!
//! No cross-scan directory-mtime cache is used: creating an external hard link to an
//! existing project file does not modify the project directory's `LastWriteTime` or the
//! file's `LastWriteTime`. Instead, every scan reads live MFT `nNumberOfLinks` in parallel
//! across a bounded worker pool and deduplicates only by `(VolumeSerial, FileIndex)` within
//! the same scan.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
#[cfg(test)]
use std::time::Instant;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_HANDLE_EOF, ERROR_MORE_DATA, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FindClose, FindFirstFileNameW, FindNextFileNameW, GetFileInformationByHandle,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, OPEN_EXISTING,
};

use super::private::{normalize_plain_path, path_contains};
use super::protected::is_protected_name;

const MAX_SCAN_DEPTH: usize = 64;
const MAX_SCAN_ENTRIES: usize = 250_000;
const MAX_WORKERS: usize = 8;
const FILE_BATCH_SIZE: usize = 128;

/// Outcome of scanning all writable roots for hard links escaping the sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HardLinkCheck {
    /// Every file in every writable root was inspected and either has `nNumberOfLinks == 1`
    /// or has every sibling link inside the writable roots (and outside protected/denied paths).
    Clean { files_checked: usize, multi_link_files: usize },
    /// Auto mode must not run automatically for this project. `example_file` (when present)
    /// names the first offending or unreadable file inside the writable roots; `reason` is a
    /// plain-English explanation suitable for the user.
    Unavailable { example_file: Option<PathBuf>, reason: String },
}

impl HardLinkCheck {
    pub(crate) fn into_result(self) -> std::result::Result<(), String> {
        match self {
            Self::Clean { .. } => Ok(()),
            Self::Unavailable { reason, .. } => Err(reason),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ScanBounds {
    pub max_depth: usize,
    pub max_entries: usize,
}

impl Default for ScanBounds {
    fn default() -> Self {
        Self { max_depth: MAX_SCAN_DEPTH, max_entries: MAX_SCAN_ENTRIES }
    }
}

/// Normalized volume-relative prefix for containment checks against `FindFirstFileNameW` output.
#[derive(Debug, Clone)]
struct VolumeScope {
    /// Canonical volume GUID path (e.g. `\\?\Volume{...}\`).
    volume_guid: String,
    /// Lowercase volume-relative path without trailing backslash (e.g. `\users\me\proj`, or empty for volume root).
    rel_lower: String,
}

impl VolumeScope {
    fn contains(&self, volume_guid: &str, candidate_rel_lower: &str) -> bool {
        if !self.volume_guid.eq_ignore_ascii_case(volume_guid) {
            return false;
        }
        if self.rel_lower.is_empty() {
            return candidate_rel_lower.starts_with('\\');
        }
        if candidate_rel_lower == self.rel_lower {
            return true;
        }
        candidate_rel_lower.strip_prefix(&self.rel_lower).is_some_and(|rest| rest.starts_with('\\'))
    }
}

#[derive(Debug, Clone)]
struct RootSpec {
    path: PathBuf,
    norm: String,
    volume_guid: String,
    /// When true (the main project root `cwd`), directories matching `PROTECTED_NAMES` are
    /// carved out as `readonly_paths` in the sandbox policy and skipped during the walk.
    skip_protected_dirs: bool,
}

type FileId = (u32, u64);

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: handle was returned by `CreateFileW` and owned uniquely here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct OwnedFindHandle(HANDLE);

impl Drop for OwnedFindHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: handle was returned by `FindFirstFileNameW` and owned uniquely here.
            unsafe {
                FindClose(self.0);
            }
        }
    }
}

/// Checks `cwd` and all `extra_writable` roots for any file hard-linked outside all writable
/// roots or into a read-only protected or denied path.
pub(crate) fn check_writable_roots(
    cwd: &Path,
    extra_writable: &[PathBuf],
    protected_readonly: &[String],
    denied_paths: &[String],
) -> HardLinkCheck {
    check_writable_roots_with_bounds(cwd, extra_writable, protected_readonly, denied_paths, ScanBounds::default())
}

pub(super) fn check_writable_roots_with_bounds(
    cwd: &Path,
    extra_writable: &[PathBuf],
    protected_readonly: &[String],
    denied_paths: &[String],
    bounds: ScanBounds,
) -> HardLinkCheck {
    let mut roots = Vec::with_capacity(1 + extra_writable.len());
    let mut allowed_scopes = Vec::with_capacity(1 + extra_writable.len());

    let push_root = |path: &Path,
                     skip_protected_dirs: bool,
                     roots: &mut Vec<RootSpec>,
                     allowed_scopes: &mut Vec<VolumeScope>|
     -> std::result::Result<(), HardLinkCheck> {
        let canon = fs::canonicalize(path).map_err(|_| HardLinkCheck::Unavailable {
            example_file: Some(path.to_path_buf()),
            reason: format!(
                "Auto mode is unavailable: cannot resolve writable folder '{}'; commands will ask for approval instead.",
                path.display()
            ),
        })?;
        let norm = normalize_plain_path(&canon).map_err(|why| HardLinkCheck::Unavailable {
            example_file: Some(path.to_path_buf()),
            reason: format!(
                "Auto mode is unavailable: cannot normalize writable folder '{}' ({why}); commands will ask for approval instead.",
                path.display()
            ),
        })?;
        let scope = volume_scope_for_path(Path::new(&norm)).map_err(|why| HardLinkCheck::Unavailable {
            example_file: Some(PathBuf::from(&norm)),
            reason: format!(
                "Auto mode is unavailable: cannot inspect volume for '{}' ({why}); commands will ask for approval instead.",
                norm
            ),
        })?;
        if !roots.iter().any(|r| r.norm.eq_ignore_ascii_case(&norm)) {
            roots.push(RootSpec {
                path: PathBuf::from(&norm),
                norm,
                volume_guid: scope.volume_guid.clone(),
                skip_protected_dirs,
            });
            allowed_scopes.push(scope);
        }
        Ok(())
    };

    if let Err(unavail) = push_root(cwd, true, &mut roots, &mut allowed_scopes) {
        return unavail;
    }
    for extra in extra_writable {
        if let Err(unavail) = push_root(extra, false, &mut roots, &mut allowed_scopes) {
            return unavail;
        }
    }

    // Any link targeting a read-only protected path or a denied path is NOT writable and
    // must be treated as escaping the writable set.
    let mut forbidden_scopes = Vec::new();
    for raw in protected_readonly.iter().chain(denied_paths.iter()) {
        if let Ok(scope) = volume_scope_for_path(Path::new(raw)) {
            forbidden_scopes.push(scope);
        }
    }

    scan_roots_parallel(&roots, &allowed_scopes, &forbidden_scopes, bounds)
}

#[derive(Debug)]
enum ScanWork {
    Dir { path: PathBuf, depth: usize, volume_guid: String, skip_protected_dirs: bool },
    Files { paths: Vec<PathBuf>, volume_guid: String },
}

struct WorkQueue {
    items: VecDeque<ScanWork>,
    active_workers: usize,
}

fn scan_roots_parallel(
    roots: &[RootSpec],
    allowed_scopes: &[VolumeScope],
    forbidden_scopes: &[VolumeScope],
    bounds: ScanBounds,
) -> HardLinkCheck {
    let mut initial = VecDeque::new();
    let mut visited_dirs_init = HashSet::new();
    for root in roots {
        visited_dirs_init.insert(root.norm.to_ascii_lowercase());
        initial.push_back(ScanWork::Dir {
            path: root.path.clone(),
            depth: 0,
            volume_guid: root.volume_guid.clone(),
            skip_protected_dirs: root.skip_protected_dirs,
        });
    }

    let queue = Mutex::new(WorkQueue { items: initial, active_workers: 0 });
    let cv = Condvar::new();
    let visited_dirs = Mutex::new(visited_dirs_init);
    let verified_inodes: Mutex<HashMap<FileId, u32>> = Mutex::new(HashMap::new());
    let failure: Mutex<Option<HardLinkCheck>> = Mutex::new(None);
    let abort = AtomicBool::new(false);
    let entries_seen = AtomicUsize::new(0);
    let files_checked = AtomicUsize::new(0);
    let multi_link_files = AtomicUsize::new(0);

    let worker_count = std::thread::available_parallelism().map(|n| n.get().clamp(1, MAX_WORKERS)).unwrap_or(4);

    let set_failure = |unavail: HardLinkCheck| {
        let mut guard = failure.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(unavail);
        }
        abort.store(true, Ordering::Release);
        cv.notify_all();
    };

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    if abort.load(Ordering::Acquire) {
                        return;
                    }
                    let work = {
                        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if abort.load(Ordering::Acquire) {
                                return;
                            }
                            if let Some(item) = q.items.pop_front() {
                                q.active_workers += 1;
                                break Some(item);
                            }
                            if q.active_workers == 0 {
                                break None;
                            }
                            q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some(work) = work else {
                        cv.notify_all();
                        return;
                    };

                    let mut spawned = Vec::new();
                    let step_result = match work {
                        ScanWork::Dir { path, depth, volume_guid, skip_protected_dirs } => process_directory(
                            &path,
                            depth,
                            &volume_guid,
                            skip_protected_dirs,
                            roots,
                            allowed_scopes,
                            forbidden_scopes,
                            bounds,
                            &abort,
                            &entries_seen,
                            &files_checked,
                            &multi_link_files,
                            &visited_dirs,
                            &verified_inodes,
                            &mut spawned,
                        ),
                        ScanWork::Files { paths, volume_guid } => {
                            let mut res = Ok(());
                            for path in paths {
                                if abort.load(Ordering::Acquire) {
                                    break;
                                }
                                if let Err(unavail) = inspect_file_hardlinks(
                                    &path,
                                    &volume_guid,
                                    allowed_scopes,
                                    forbidden_scopes,
                                    &files_checked,
                                    &multi_link_files,
                                    &verified_inodes,
                                ) {
                                    res = Err(unavail);
                                    break;
                                }
                            }
                            res
                        }
                    };

                    {
                        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                        q.active_workers -= 1;
                        if let Err(unavail) = step_result {
                            drop(q);
                            set_failure(unavail);
                            return;
                        }
                        if !spawned.is_empty() && !abort.load(Ordering::Acquire) {
                            for item in spawned {
                                q.items.push_back(item);
                            }
                            cv.notify_all();
                        } else if q.items.is_empty() && q.active_workers == 0 {
                            cv.notify_all();
                        }
                    }
                }
            });
        }
    });

    if let Some(unavail) = failure.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return unavail;
    }
    HardLinkCheck::Clean {
        files_checked: files_checked.load(Ordering::Acquire),
        multi_link_files: multi_link_files.load(Ordering::Acquire),
    }
}

#[allow(clippy::too_many_arguments)]
fn process_directory(
    dir_path: &Path,
    depth: usize,
    volume_guid: &str,
    skip_protected_dirs: bool,
    roots: &[RootSpec],
    allowed_scopes: &[VolumeScope],
    forbidden_scopes: &[VolumeScope],
    bounds: ScanBounds,
    abort: &AtomicBool,
    entries_seen: &AtomicUsize,
    files_checked: &AtomicUsize,
    multi_link_files: &AtomicUsize,
    visited_dirs: &Mutex<HashSet<String>>,
    verified_inodes: &Mutex<HashMap<FileId, u32>>,
    spawned_out: &mut Vec<ScanWork>,
) -> std::result::Result<(), HardLinkCheck> {
    let entries = fs::read_dir(dir_path).map_err(|err| HardLinkCheck::Unavailable {
        example_file: Some(dir_path.to_path_buf()),
        reason: format!(
            "Auto mode is unavailable: cannot read directory '{}' ({err}); cannot verify hard links, so commands will ask for approval instead.",
            dir_path.display()
        ),
    })?;

    let mut local_files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        if abort.load(Ordering::Acquire) {
            return Ok(());
        }
        let entry = entry.map_err(|err| HardLinkCheck::Unavailable {
            example_file: Some(dir_path.to_path_buf()),
            reason: format!(
                "Auto mode is unavailable: cannot list entries in '{}' ({err}); cannot verify hard links, so commands will ask for approval instead.",
                dir_path.display()
            ),
        })?;

        let prev = entries_seen.fetch_add(1, Ordering::Relaxed);
        if prev >= bounds.max_entries {
            return Err(HardLinkCheck::Unavailable {
                example_file: Some(entry.path()),
                reason: format!(
                    "Auto mode is unavailable: writable folders exceed the hard-link scan limit ({} entries); cannot verify all files, so commands will ask for approval instead.",
                    bounds.max_entries
                ),
            });
        }

        let path = entry.path();
        let name = entry.file_name();
        let kind = entry.file_type().map_err(|err| HardLinkCheck::Unavailable {
            example_file: Some(path.clone()),
            reason: format!(
                "Auto mode is unavailable: cannot inspect '{}' ({err}); cannot verify hard links, so commands will ask for approval instead.",
                path.display()
            ),
        })?;

        if skip_protected_dirs && is_protected_name(&name) {
            // Protected entries inside `cwd` are placed in `readonly_paths` by policy.
            continue;
        }

        if kind.is_symlink() {
            // If this is a directory symlink/junction pointing INSIDE a writable root, traverse
            // its target once (re-querying its volume GUID in case it crosses volumes); symlinks
            // pointing outside writable roots stay read-only under ProcessContainer.
            if let Ok(target) = fs::canonicalize(&path)
                && target.is_dir()
            {
                if let Ok(target_norm) = normalize_plain_path(&target)
                    && roots.iter().any(|r| path_contains(&r.norm, &target_norm))
                {
                    let key = target_norm.to_ascii_lowercase();
                    if visited_dirs.lock().unwrap_or_else(|e| e.into_inner()).insert(key) {
                        if depth + 1 >= bounds.max_depth {
                            return Err(HardLinkCheck::Unavailable {
                                example_file: Some(path),
                                reason: format!(
                                    "Auto mode is unavailable: writable folders exceed maximum scan depth ({}); cannot verify all files for external hard links, so commands will ask for approval instead.",
                                    bounds.max_depth
                                ),
                            });
                        }
                        let target_vol = volume_guid_for_path(Path::new(&target_norm)).map_err(|why| {
                            HardLinkCheck::Unavailable {
                                example_file: Some(path.clone()),
                                reason: format!(
                                    "Auto mode is unavailable: cannot inspect volume for '{}' ({why}); commands will ask for approval instead.",
                                    path.display()
                                ),
                            }
                        })?;
                        spawned_out.push(ScanWork::Dir {
                            path: PathBuf::from(target_norm),
                            depth: depth + 1,
                            volume_guid: target_vol,
                            skip_protected_dirs,
                        });
                    }
                }
                continue;
            }
            // Non-directory symlink/reparse point: inspect its own reparse-point link count.
            local_files.push(path);
            if local_files.len() >= FILE_BATCH_SIZE {
                spawned_out.push(ScanWork::Files {
                    paths: std::mem::take(&mut local_files),
                    volume_guid: volume_guid.to_owned(),
                });
            }
            continue;
        }

        if kind.is_dir() {
            if depth + 1 >= bounds.max_depth {
                return Err(HardLinkCheck::Unavailable {
                    example_file: Some(path),
                    reason: format!(
                        "Auto mode is unavailable: writable folders exceed maximum scan depth ({}); cannot verify all files for external hard links, so commands will ask for approval instead.",
                        bounds.max_depth
                    ),
                });
            }
            let key = normalize_plain_path(&path)
                .unwrap_or_else(|_| path.to_string_lossy().into_owned())
                .to_ascii_lowercase();
            if visited_dirs.lock().unwrap_or_else(|e| e.into_inner()).insert(key) {
                spawned_out.push(ScanWork::Dir {
                    path,
                    depth: depth + 1,
                    volume_guid: volume_guid.to_owned(),
                    skip_protected_dirs,
                });
            }
            continue;
        }

        local_files.push(path);
        if local_files.len() >= FILE_BATCH_SIZE {
            spawned_out
                .push(ScanWork::Files { paths: std::mem::take(&mut local_files), volume_guid: volume_guid.to_owned() });
        }
    }

    // Inspect the trailing small batch inline to avoid queue churn for small directories.
    for path in local_files {
        if abort.load(Ordering::Acquire) {
            return Ok(());
        }
        inspect_file_hardlinks(
            &path,
            volume_guid,
            allowed_scopes,
            forbidden_scopes,
            files_checked,
            multi_link_files,
            verified_inodes,
        )?;
    }

    Ok(())
}

fn inspect_file_hardlinks(
    path: &Path,
    file_vol_guid: &str,
    allowed_scopes: &[VolumeScope],
    forbidden_scopes: &[VolumeScope],
    files_checked: &AtomicUsize,
    multi_link_files: &AtomicUsize,
    verified_inodes: &Mutex<HashMap<FileId, u32>>,
) -> std::result::Result<(), HardLinkCheck> {
    let wide = to_extended_wide(path);
    // SAFETY: `wide` is a NUL-terminated UTF-16 path; `FILE_READ_ATTRIBUTES` only reads MFT metadata.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE || raw.is_null() {
        let code = unsafe { GetLastError() };
        return Err(HardLinkCheck::Unavailable {
            example_file: Some(path.to_path_buf()),
            reason: format!(
                "Auto mode is unavailable: cannot inspect hard links for '{}' (Windows error {code}); commands will ask for approval instead.",
                path.display()
            ),
        });
    }
    let handle = OwnedHandle(raw);

    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `handle.0` is a valid file handle and `info` is valid writable memory.
    let ok = unsafe { GetFileInformationByHandle(handle.0, &mut info) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(HardLinkCheck::Unavailable {
            example_file: Some(path.to_path_buf()),
            reason: format!(
                "Auto mode is unavailable: cannot read hard-link count for '{}' (Windows error {code}); commands will ask for approval instead.",
                path.display()
            ),
        });
    }
    drop(handle);

    files_checked.fetch_add(1, Ordering::Relaxed);

    if info.nNumberOfLinks == 0 {
        return Err(HardLinkCheck::Unavailable {
            example_file: Some(path.to_path_buf()),
            reason: format!(
                "Auto mode is unavailable: '{}' reported zero hard links and cannot be verified; commands will ask for approval instead.",
                path.display()
            ),
        });
    }
    if info.nNumberOfLinks == 1 {
        return Ok(());
    }

    multi_link_files.fetch_add(1, Ordering::Relaxed);
    let file_id: FileId =
        (info.dwVolumeSerialNumber, ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64));
    {
        let guard = verified_inodes.lock().unwrap_or_else(|e| e.into_inner());
        if guard.get(&file_id).is_some_and(|&verified_n| verified_n >= info.nNumberOfLinks) {
            return Ok(());
        }
    }

    let links = enumerate_hardlink_names(path, &wide).map_err(|why| HardLinkCheck::Unavailable {
        example_file: Some(path.to_path_buf()),
        reason: format!(
            "Auto mode is unavailable: cannot read all hard-link names for '{}' ({why}); treating as linked outside the writable folders, so commands will ask for approval instead.",
            path.display()
        ),
    })?;

    // Fail closed if Windows returned fewer link names than nNumberOfLinks (e.g. a sibling link
    // in a directory the user cannot traverse or an incomplete enumeration).
    if links.len() < info.nNumberOfLinks as usize {
        return Err(HardLinkCheck::Unavailable {
            example_file: Some(path.to_path_buf()),
            reason: format!(
                "Auto mode is unavailable: '{}' has {} hard links but only {} link name(s) could be read; treating as linked outside the writable folders, so commands will ask for approval instead.",
                path.display(),
                info.nNumberOfLinks,
                links.len()
            ),
        });
    }

    for rel_link in &links {
        let rel_lower = normalize_volume_relative(rel_link);
        let inside_writable = allowed_scopes.iter().any(|s| s.contains(file_vol_guid, &rel_lower));
        let inside_forbidden = forbidden_scopes.iter().any(|s| s.contains(file_vol_guid, &rel_lower));
        if !inside_writable || inside_forbidden {
            let detail = if !inside_writable {
                "has a hard link outside the writable folders"
            } else {
                "has a hard link to a protected or private path"
            };
            return Err(HardLinkCheck::Unavailable {
                example_file: Some(path.to_path_buf()),
                reason: format!(
                    "Auto mode is unavailable: '{}' {detail} (writing to it in the sandbox could modify a file outside the allowed writable scope). Commands will ask for approval instead.",
                    path.display()
                ),
            });
        }
    }

    let mut guard = verified_inodes.lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(file_id).or_insert(0);
    if info.nNumberOfLinks > *entry {
        *entry = info.nNumberOfLinks;
    }
    Ok(())
}

fn enumerate_hardlink_names(path: &Path, wide: &[u16]) -> std::result::Result<Vec<String>, String> {
    let mut buf: Vec<u16> = vec![0u16; 512];
    let mut len: u32 = buf.len() as u32;
    // SAFETY: `wide` is NUL-terminated UTF-16; `buf` has capacity `len` u16 elements.
    let mut handle = unsafe { FindFirstFileNameW(wide.as_ptr(), 0, &mut len, buf.as_mut_ptr()) };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let err = unsafe { GetLastError() };
        if err == ERROR_MORE_DATA && len > 0 {
            buf.resize(len as usize + 1, 0);
            len = buf.len() as u32;
            handle = unsafe { FindFirstFileNameW(wide.as_ptr(), 0, &mut len, buf.as_mut_ptr()) };
        }
    }
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let err = unsafe { GetLastError() };
        return Err(format!("FindFirstFileNameW failed for '{}' with Windows error {err}", path.display()));
    }
    let find = OwnedFindHandle(handle);

    let mut names = Vec::new();
    names.push(wide_slice_to_string(&buf, len));

    loop {
        len = buf.len() as u32;
        // SAFETY: `find.0` is an open `FindFirstFileNameW` handle and `buf` has capacity `len`.
        let ok = unsafe { FindNextFileNameW(find.0, &mut len, buf.as_mut_ptr()) };
        if ok != 0 {
            names.push(wide_slice_to_string(&buf, len));
            continue;
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_MORE_DATA && len > 0 {
            buf.resize(len as usize + 1, 0);
            len = buf.len() as u32;
            let retry = unsafe { FindNextFileNameW(find.0, &mut len, buf.as_mut_ptr()) };
            if retry != 0 {
                names.push(wide_slice_to_string(&buf, len));
                continue;
            }
            let retry_err = unsafe { GetLastError() };
            return Err(format!("FindNextFileNameW retry failed with Windows error {retry_err}"));
        }
        if err == ERROR_HANDLE_EOF {
            break;
        }
        return Err(format!("FindNextFileNameW failed with Windows error {err}"));
    }

    Ok(names)
}

fn wide_slice_to_string(buf: &[u16], reported_len: u32) -> String {
    let limit = (reported_len as usize).min(buf.len());
    let slice = &buf[..limit];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    std::ffi::OsString::from_wide(&slice[..end]).to_string_lossy().into_owned()
}

fn to_extended_wide(path: &Path) -> Vec<u16> {
    let raw = path.as_os_str();
    let text = raw.to_string_lossy();
    if text.starts_with(r"\\?\") {
        raw.encode_wide().chain(std::iter::once(0)).collect()
    } else if text.len() >= 3 && text.as_bytes()[1] == b':' && text.as_bytes()[2] == b'\\' {
        let mut out: Vec<u16> = r"\\?\".encode_utf16().collect();
        out.extend(raw.encode_wide());
        out.push(0);
        out
    } else {
        raw.encode_wide().chain(std::iter::once(0)).collect()
    }
}

fn volume_mount_point_for_path(path: &Path) -> std::result::Result<String, String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut out = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated UTF-16; `out` has capacity `out.len()`.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), out.as_mut_ptr(), out.len() as u32) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(format!("GetVolumePathNameW failed with Windows error {code}"));
    }
    let end = out.iter().position(|&c| c == 0).unwrap_or(out.len());
    Ok(std::ffi::OsString::from_wide(&out[..end]).to_string_lossy().into_owned())
}

fn volume_guid_for_mount_point(mount: &str) -> std::result::Result<String, String> {
    let mut ensured = mount.to_owned();
    if !ensured.ends_with('\\') {
        ensured.push('\\');
    }
    let wide: Vec<u16> = ensured.encode_utf16().chain(std::iter::once(0)).collect();
    let mut out = vec![0u16; 128];
    // SAFETY: `wide` is NUL-terminated UTF-16; `out` has capacity `out.len()`.
    let ok = unsafe { GetVolumeNameForVolumeMountPointW(wide.as_ptr(), out.as_mut_ptr(), out.len() as u32) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(format!("GetVolumeNameForVolumeMountPointW failed with Windows error {code}"));
    }
    let end = out.iter().position(|&c| c == 0).unwrap_or(out.len());
    Ok(std::ffi::OsString::from_wide(&out[..end]).to_string_lossy().into_owned())
}

fn volume_guid_for_path(path: &Path) -> std::result::Result<String, String> {
    let mount = volume_mount_point_for_path(path)?;
    volume_guid_for_mount_point(&mount)
}

fn volume_scope_for_path(path: &Path) -> std::result::Result<VolumeScope, String> {
    let norm = normalize_plain_path(path)?;
    let mount = volume_mount_point_for_path(Path::new(&norm))?;
    let mount_clean = mount.strip_prefix(r"\\?\").unwrap_or(&mount).replace('/', "\\");
    let volume_guid = volume_guid_for_mount_point(&mount_clean)?;

    let mount_trimmed = mount_clean.trim_end_matches('\\');
    let norm_trimmed = norm.trim_end_matches('\\');
    let rel = if norm_trimmed.eq_ignore_ascii_case(mount_trimmed) {
        String::new()
    } else if norm_trimmed.len() > mount_trimmed.len()
        && norm_trimmed[..mount_trimmed.len()].eq_ignore_ascii_case(mount_trimmed)
        && norm_trimmed.as_bytes()[mount_trimmed.len()] == b'\\'
    {
        norm_trimmed[mount_trimmed.len()..].to_owned()
    } else {
        return Err(format!("Path '{norm}' does not start with volume mount point '{mount_clean}'"));
    };

    Ok(VolumeScope { volume_guid, rel_lower: normalize_volume_relative(&rel) })
}

fn normalize_volume_relative(raw: &str) -> String {
    let replaced = raw.replace('/', "\\");
    let trimmed = replaced.trim_end_matches('\\');
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('\\') { trimmed.to_ascii_lowercase() } else { format!("\\{}", trimmed.to_ascii_lowercase()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_hardlinks_in_project_and_extra_writable_are_allowed() {
        let root = tempfile::tempdir().unwrap();
        let proj = root.path().join("proj");
        let extra = root.path().join("extra");
        let target = proj.join("target").join("debug").join("deps");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&extra).unwrap();

        let f1 = target.join("crate.rmeta");
        fs::write(&f1, b"hello").unwrap();
        let f2 = target.join("crate_link.rmeta");
        fs::hard_link(&f1, &f2).unwrap();

        // Cross-root internal hard link between project and extra writable folder must also pass.
        let f3 = extra.join("shared.bin");
        fs::hard_link(&f1, &f3).unwrap();

        let res = check_writable_roots(&proj, &[extra], &[], &[]);
        match res {
            HardLinkCheck::Clean { files_checked, multi_link_files } => {
                assert_eq!(files_checked, 3);
                assert_eq!(multi_link_files, 3);
            }
            HardLinkCheck::Unavailable { reason, .. } => panic!("expected clean, got: {reason}"),
        }
    }

    #[test]
    fn hardlink_outside_writable_roots_is_refused_with_example_file_and_reason() {
        let root = tempfile::tempdir().unwrap();
        let proj = root.path().join("proj");
        let outside = root.path().join("outside");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let outside_file = outside.join("secret.txt");
        fs::write(&outside_file, b"outside").unwrap();
        let inside_link = proj.join("linked_out.txt");
        fs::hard_link(&outside_file, &inside_link).unwrap();

        match check_writable_roots(&proj, &[], &[], &[]) {
            HardLinkCheck::Unavailable { example_file, reason } => {
                let example = example_file.expect("example file must be named");
                assert!(
                    example.to_string_lossy().to_ascii_lowercase().contains("linked_out.txt"),
                    "example was: {}",
                    example.display()
                );
                assert!(reason.contains("linked_out.txt"), "reason must name example file: {reason}");
                assert!(reason.contains("hard link outside the writable folders"), "reason: {reason}");
            }
            HardLinkCheck::Clean { .. } => panic!("external hard link MUST be refused"),
        }
    }

    #[test]
    fn hardlink_in_extra_writable_to_outside_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let proj = root.path().join("proj");
        let extra = root.path().join("extra");
        let outside = root.path().join("outside");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&extra).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let outside_file = outside.join("out.txt");
        fs::write(&outside_file, b"outside").unwrap();
        let extra_link = extra.join("sneaky.txt");
        fs::hard_link(&outside_file, &extra_link).unwrap();

        match check_writable_roots(&proj, &[extra], &[], &[]) {
            HardLinkCheck::Unavailable { example_file, reason } => {
                let example = example_file.expect("example file must be named");
                assert!(example.to_string_lossy().to_ascii_lowercase().contains("sneaky.txt"));
                assert!(reason.contains("sneaky.txt"));
                assert!(reason.contains("hard link outside"));
            }
            HardLinkCheck::Clean { .. } => panic!("extra writable external hard link MUST be refused"),
        }
    }

    #[test]
    fn hardlink_to_protected_git_file_inside_project_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let proj = root.path().join("proj");
        let git_dir = proj.join(".git");
        fs::create_dir_all(&git_dir).unwrap();

        let git_cfg = git_dir.join("config");
        fs::write(&git_cfg, b"[core]\n").unwrap();
        let alias = proj.join("not_git.txt");
        fs::hard_link(&git_cfg, &alias).unwrap();

        let git_norm = normalize_plain_path(&fs::canonicalize(&git_dir).unwrap()).unwrap();
        match check_writable_roots(&proj, &[], &[git_norm], &[]) {
            HardLinkCheck::Unavailable { example_file, reason } => {
                let example = example_file.expect("example file must be named");
                assert!(example.to_string_lossy().to_ascii_lowercase().contains("not_git.txt"));
                assert!(reason.contains("protected or private path"), "reason: {reason}");
            }
            HardLinkCheck::Clean { .. } => panic!("hard link to protected .git file MUST be refused"),
        }
    }

    #[test]
    fn incomplete_scan_exceeding_bounds_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        let proj = root.path().join("proj");
        fs::create_dir_all(&proj).unwrap();
        for i in 0..10 {
            fs::write(proj.join(format!("f{i}.txt")), b"x").unwrap();
        }
        let bounds = ScanBounds { max_depth: 16, max_entries: 5 };
        match check_writable_roots_with_bounds(&proj, &[], &[], &[], bounds) {
            HardLinkCheck::Unavailable { reason, .. } => {
                assert!(reason.contains("scan limit"), "reason: {reason}");
            }
            HardLinkCheck::Clean { .. } => panic!("incomplete scan MUST fail closed"),
        }
    }

    /// Verifies live hard-link scanning on this repository itself (no false positives on a real
    /// Rust workspace) and on a multi-link `target`-style tree.
    #[test]
    fn real_repo_and_cargo_style_links_pass_cleanly() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
        let t0 = Instant::now();
        let repo_res = check_writable_roots(repo_root, &[], &[], &[]);
        let repo_dt = t0.elapsed();
        assert!(
            matches!(repo_res, HardLinkCheck::Clean { files_checked, .. } if files_checked > 100),
            "real repo scan must pass cleanly: {repo_res:?} ({:.3}s)",
            repo_dt.as_secs_f64()
        );
    }

    /// Measures real-world hard-link scan speed on this repository + a real Cargo target +
    /// synthetic `node_modules` tree (20,000 files, 2,000 multi-link files; B8 benchmark).
    #[test]
    #[ignore = "filesystem benchmark creating 20,000 temporary files"]
    fn benchmark_hardlink_scan_real_project_and_target_and_node_modules() {
        // 1. Real worktree scan
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
        let t0 = Instant::now();
        let repo_res = check_writable_roots(repo_root, &[], &[], &[]);
        let repo_dt = t0.elapsed();
        eprintln!("[B8 BENCH] repo ({}): {:?} in {:.3}s", repo_root.display(), repo_res, repo_dt.as_secs_f64());

        // 2. Real Cargo build target if present on this host (read-only metadata inspection)
        let cargo_target = Path::new(r"D:\cargo-build\05");
        if cargo_target.is_dir() {
            let t1 = Instant::now();
            let cargo_res = check_writable_roots(cargo_target, &[], &[], &[]);
            let cargo_dt = t1.elapsed();
            eprintln!(
                "[B8 BENCH] cargo_target ({}): {:?} in {:.3}s",
                cargo_target.display(),
                cargo_res,
                cargo_dt.as_secs_f64()
            );
        }

        // 3. Synthetic project with nested `node_modules` + Cargo-style `target` hard links (20,000 files)
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("app");
        let nm = proj.join("node_modules");
        let target = proj.join("target").join("debug").join("deps");
        fs::create_dir_all(&target).unwrap();
        for pkg in 0..200 {
            let pkg_dir = nm.join(format!("pkg-{pkg:03}")).join("dist");
            fs::create_dir_all(&pkg_dir).unwrap();
            for f in 0..90 {
                fs::write(pkg_dir.join(format!("m{f:02}.js")), b"export const x = 1;\n").unwrap();
            }
        }
        // 1,000 Cargo-style internal hard-linked pairs (2,000 files)
        for i in 0..1000 {
            let a = target.join(format!("dep_{i:04}.rmeta"));
            let b = target.join(format!("dep_{i:04}_alias.rmeta"));
            fs::write(&a, b"rmeta").unwrap();
            fs::hard_link(&a, &b).unwrap();
        }
        let t2 = Instant::now();
        let syn_res = check_writable_roots(&proj, &[], &[], &[]);
        let syn_dt = t2.elapsed();
        eprintln!("[B8 BENCH] synthetic 20k (node_modules+target): {:?} in {:.3}s", syn_res, syn_dt.as_secs_f64());
        assert!(matches!(syn_res, HardLinkCheck::Clean { files_checked: 20_000, multi_link_files: 2_000 }));
    }
}
