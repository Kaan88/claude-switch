//! Private user locations denied to Windows ProcessContainer workloads via
//! `FilesystemPolicy.denied_paths`.
//!
//! Resolves real Windows Known Folders (even when environment variables are
//! modified or folders are redirected), environment variables, custom tool
//! overrides, and junction/symlink targets. Refuses any project folder that
//! overlaps or contains a private location rather than weakening a deny rule.

use std::collections::HashSet;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use windows_sys::Win32::Foundation::{ERROR_DIRECTORY, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_RoamingAppData, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use super::{Result, drive_root, unicode};

/// Resolved user-profile and custom credential roots used to build `denied_paths`.
#[derive(Debug, Clone, Default)]
pub(super) struct KnownRoots {
    pub homes: Vec<PathBuf>,
    pub roaming_appdata: Vec<PathBuf>,
    pub local_appdata: Vec<PathBuf>,
    pub xdg_config: Vec<PathBuf>,
    pub xdg_data: Vec<PathBuf>,
    pub xdg_state: Vec<PathBuf>,
    pub custom: Vec<PathBuf>,
}

/// Custom single-path environment variables that point to private credential/config locations.
const CUSTOM_SINGLE_VARS: &[&str] = &[
    "GNUPGHOME",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "AZURE_CONFIG_DIR",
    "DOCKER_CONFIG",
    "GH_CONFIG_DIR",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_DIR",
    "CLAUDE_SWITCH_CONFIG_DIR",
    "CLAUDE_SWITCH_DATA_DIR",
];

/// Relative paths under each home directory (`USERPROFILE`, `HOME`, `FOLDERID_Profile`).
const HOME_PRIVATE: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".git-credentials",
    ".netrc",
    "_netrc",
    r".config\gh",
    r".config\git\credentials",
    ".claude",
    ".claude.json",
    ".claude-accounts",
    ".codex",
    r".config\opencode",
    r".local\share\opencode",
    r".local\state\opencode",
];

/// Relative paths under Roaming AppData (`APPDATA`, `FOLDERID_RoamingAppData`).
const ROAMING_PRIVATE: &[&str] = &[
    "claude-switch",
    "Claude",
    "gnupg",
    "GitHub CLI",
    "opencode",
    r"Mozilla\Firefox",
    r"Microsoft\Credentials",
    r"Microsoft\Vault",
    r"Microsoft\Protect",
    r"Microsoft\Crypto",
    r"Microsoft\SystemCertificates",
];

/// Relative paths under Local AppData (`LOCALAPPDATA`, `FOLDERID_LocalAppData`).
const LOCAL_PRIVATE: &[&str] = &[
    "claude-switch",
    "claude-switch-output",
    "opencode",
    r"Google\Chrome\User Data",
    r"Google\Chrome Beta\User Data",
    r"Google\Chrome SxS\User Data",
    r"Microsoft\Edge\User Data",
    r"Microsoft\Edge Beta\User Data",
    r"Microsoft\Edge Dev\User Data",
    r"Microsoft\Edge SxS\User Data",
    r"Mozilla\Firefox",
    r"BraveSoftware\Brave-Browser\User Data",
    r"BraveSoftware\Brave-Browser-Beta\User Data",
    r"BraveSoftware\Brave-Browser-Nightly\User Data",
    r"Microsoft\Credentials",
    r"Microsoft\Vault",
    r"Microsoft\Protect",
];

const XDG_CONFIG_PRIVATE: &[&str] = &["gh", r"git\credentials", "opencode", "claude-switch"];
const XDG_DATA_PRIVATE: &[&str] = &["opencode", "claude-switch"];
const XDG_STATE_PRIVATE: &[&str] = &["opencode"];

impl KnownRoots {
    /// Gathers mandatory real Windows Known Folders plus environment-configured, custom, and
    /// Switch output-storage locations. Fails closed if any mandatory folder cannot be resolved
    /// or if an explicitly set custom credential path is invalid.
    pub(super) fn discover(env: &[(String, String)]) -> Result<Self> {
        let mut roots = Self::from_env_entries(env)?;
        for (guid, name, slot) in [
            (&FOLDERID_Profile, "user profile", &mut roots.homes),
            (&FOLDERID_RoamingAppData, "Roaming AppData", &mut roots.roaming_appdata),
            (&FOLDERID_LocalAppData, "Local AppData", &mut roots.local_appdata),
        ] {
            let path = known_folder(guid)
                .ok_or_else(|| format!("Cannot resolve mandatory Windows {name} folder to protect private data."))?;
            push_unique(slot, path);
        }
        for output_root in crate::tools::capture::privacy_roots() {
            push_unique(&mut roots.custom, output_root);
        }
        roots.require_mandatory_categories()?;
        Ok(roots)
    }

    /// Builds roots strictly from `env` (used by unit tests without touching the host profile).
    /// Still requires all three mandatory profile categories and rejects malformed custom paths.
    #[cfg(test)]
    pub(super) fn from_env_only(env: &[(String, String)]) -> Result<Self> {
        let roots = Self::from_env_entries(env)?;
        roots.require_mandatory_categories()?;
        Ok(roots)
    }

    fn from_env_entries(env: &[(String, String)]) -> Result<Self> {
        let mut roots = Self::default();
        let get = |name: &str| {
            env.iter().rev().find(|(k, v)| k.eq_ignore_ascii_case(name) && !v.trim().is_empty()).map(|(_, v)| v.trim())
        };
        for key in ["USERPROFILE", "HOME"] {
            if let Some(val) = get(key) {
                push_abs_strict(&mut roots.homes, key, val)?;
            }
        }
        if let Some(val) = get("APPDATA") {
            push_abs_strict(&mut roots.roaming_appdata, "APPDATA", val)?;
        }
        if let Some(val) = get("LOCALAPPDATA") {
            push_abs_strict(&mut roots.local_appdata, "LOCALAPPDATA", val)?;
        }
        if let Some(val) = get("XDG_CONFIG_HOME") {
            push_abs_strict(&mut roots.xdg_config, "XDG_CONFIG_HOME", val)?;
        }
        if let Some(val) = get("XDG_DATA_HOME") {
            push_abs_strict(&mut roots.xdg_data, "XDG_DATA_HOME", val)?;
        }
        if let Some(val) = get("XDG_STATE_HOME") {
            push_abs_strict(&mut roots.xdg_state, "XDG_STATE_HOME", val)?;
        }
        for key in CUSTOM_SINGLE_VARS {
            if let Some(val) = get(key) {
                push_abs_strict(&mut roots.custom, key, val)?;
            }
        }
        if let Some(val) = get("KUBECONFIG") {
            for entry in val.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                push_abs_strict(&mut roots.custom, "KUBECONFIG", entry)?;
            }
        }
        Ok(roots)
    }

    fn require_mandatory_categories(&self) -> Result<()> {
        if self.homes.is_empty() {
            return Err("Cannot determine user profile folder to protect private data.".into());
        }
        if self.roaming_appdata.is_empty() {
            return Err("Cannot determine Roaming AppData folder to protect private data.".into());
        }
        if self.local_appdata.is_empty() {
            return Err("Cannot determine Local AppData folder to protect private data.".into());
        }
        Ok(())
    }
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut ptr = std::ptr::null_mut();
    // SAFETY: `id` points to a valid Known Folder GUID and `ptr` receives a CoTaskMem-allocated
    // NUL-terminated UTF-16 string on success, freed with `CoTaskMemFree` below.
    let hr = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut ptr) };
    if hr != 0 || ptr.is_null() {
        return None;
    }
    let path = unsafe {
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        CoTaskMemFree(ptr.cast());
        PathBuf::from(text)
    };
    path.is_absolute().then_some(path)
}

fn push_abs_strict(list: &mut Vec<PathBuf>, var_name: &str, raw: &str) -> Result<()> {
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(format!("Cannot protect {var_name}: expected an absolute Windows path."));
    }
    push_unique(list, path);
    Ok(())
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    let key = path.to_string_lossy().to_ascii_lowercase();
    if !list.iter().any(|existing| existing.to_string_lossy().to_ascii_lowercase() == key) {
        list.push(path);
    }
}

/// Resolves all private paths that must be placed in `FilesystemPolicy.denied_paths`,
/// checks for conflicts with `cwd`, and returns the deduplicated, pruned deny list.
pub(super) fn denied_paths_for(cwd: &Path, roots: &KnownRoots, extra_denied: &[PathBuf]) -> Result<Vec<String>> {
    roots.require_mandatory_categories()?;
    let cwd_norm = normalize_plain_path(cwd)?;
    let mut candidates = Vec::new();
    for home in &roots.homes {
        for rel in HOME_PRIVATE {
            candidates.push(home.join(rel));
        }
    }
    for roaming in &roots.roaming_appdata {
        for rel in ROAMING_PRIVATE {
            candidates.push(roaming.join(rel));
        }
    }
    for local in &roots.local_appdata {
        for rel in LOCAL_PRIVATE {
            candidates.push(local.join(rel));
        }
    }
    for dir in &roots.xdg_config {
        for rel in XDG_CONFIG_PRIVATE {
            candidates.push(dir.join(rel));
        }
    }
    for dir in &roots.xdg_data {
        for rel in XDG_DATA_PRIVATE {
            candidates.push(dir.join(rel));
        }
    }
    for dir in &roots.xdg_state {
        for rel in XDG_STATE_PRIVATE {
            candidates.push(dir.join(rel));
        }
    }
    candidates.extend(roots.custom.iter().cloned());
    candidates.extend(extra_denied.iter().cloned());

    let mut expanded = Vec::new();
    for candidate in candidates {
        let variants = resolve_with_real_target_strict(&candidate)?;
        for variant in variants {
            if !is_valid_deny_target(&variant) {
                return Err("Cannot protect a private path that is not below a local fixed Windows drive.".into());
            }
            expanded.push(variant);
        }
    }
    let denied = deduplicate_and_prune(expanded);
    if denied.is_empty() {
        return Err("Cannot build the Windows private-folder deny list.".into());
    }
    check_project_conflicts(&cwd_norm, roots, &denied)?;
    Ok(denied)
}

/// Combines the parent's pre-filter denied-path snapshot with the launcher's own resolved
/// denied paths. Every parent entry must be valid and preserved (or tightened by an ancestor);
/// the launcher may never weaken the parent snapshot.
pub(super) fn merge_tightened_denied(
    cwd: &Path,
    roots: &KnownRoots,
    parent_denied: &[String],
    launcher_denied: &[String],
) -> Result<Vec<String>> {
    if parent_denied.is_empty() {
        return Err("Missing parent private-folder policy snapshot.".into());
    }
    let cwd_norm = normalize_plain_path(cwd)?;
    let mut combined = Vec::with_capacity(parent_denied.len() + launcher_denied.len());
    for entry in parent_denied {
        let norm = normalize_plain_path(Path::new(entry))?;
        if !is_valid_deny_target(&norm) {
            return Err("Invalid private-folder policy snapshot from parent.".into());
        }
        combined.push(norm);
    }
    for entry in launcher_denied {
        let norm = normalize_plain_path(Path::new(entry))?;
        if !is_valid_deny_target(&norm) {
            return Err("Invalid private-folder entry in launcher policy.".into());
        }
        combined.push(norm);
    }
    let merged = deduplicate_and_prune(combined);
    // Verify every parent entry is still covered (either equal or contained by a broader ancestor).
    for required in parent_denied {
        let req_norm = normalize_plain_path(Path::new(required))?;
        if !merged.iter().any(|m| path_contains(m, &req_norm)) {
            return Err("Launcher policy failed to preserve parent private-folder protections.".into());
        }
    }
    check_project_conflicts(&cwd_norm, roots, &merged)?;
    Ok(merged)
}

/// Refuses any project folder that is inside a private folder, contains a private folder,
/// or equals/contains a user profile or AppData root.
pub(super) fn check_project_conflicts(cwd: &str, roots: &KnownRoots, denied: &[String]) -> Result<()> {
    for root in roots.homes.iter().chain(&roots.roaming_appdata).chain(&roots.local_appdata) {
        for variant in resolve_with_real_target_strict(root)? {
            if path_contains(cwd, &variant) {
                return Err(
                    "Auto mode cannot run in your user profile or AppData folder because it contains private data."
                        .into(),
                );
            }
        }
    }
    for private in denied {
        if path_contains(private, cwd) {
            return Err("Auto mode cannot run inside a private folder.".into());
        }
        if path_contains(cwd, private) {
            return Err("Auto mode cannot run in a folder that contains a private credential or settings path.".into());
        }
    }
    Ok(())
}

/// Validates a user-chosen extra writable folder (C1): must be below a fixed local drive root,
/// never a drive root, never a user profile or AppData root or parent of one, and never a
/// private folder or parent of one.
pub(super) fn validate_extra_writable_path(extra: &Path, roots: &KnownRoots, denied: &[String]) -> Result<String> {
    let norm = normalize_plain_path(extra)?;
    if !is_valid_deny_target(&norm) {
        return Err(format!(
            "\"{}\" cannot be added: choose a folder below a local fixed drive, never a drive root.",
            extra.display()
        ));
    }
    for root in roots.homes.iter().chain(&roots.roaming_appdata).chain(&roots.local_appdata) {
        for variant in resolve_with_real_target_strict(root)? {
            if path_contains(&norm, &variant) {
                return Err(format!(
                    "\"{}\" cannot be added because it is or contains your user profile or AppData folder.",
                    extra.display()
                ));
            }
        }
    }
    for private in denied {
        if path_contains(private, &norm) {
            return Err(format!("\"{}\" cannot be added because it is inside a private folder.", extra.display()));
        }
        if path_contains(&norm, private) {
            return Err(format!("\"{}\" cannot be added because it is a parent of a private folder.", extra.display()));
        }
    }
    Ok(norm)
}

/// Returns the lexical normalized path plus, when an existing target or ancestor resolves
/// through a symlink or junction to a different location, that resolved path as well.
fn resolve_with_real_target_strict(path: &Path) -> Result<Vec<String>> {
    let logical = normalize_plain_path(path)?;
    let mut out = vec![logical];
    if let Some(real) = canonicalize_existing_or_ancestor(path) {
        let resolved = normalize_plain_path(&real)?;
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&resolved)) {
            out.push(resolved);
        }
    }
    Ok(out)
}

fn canonicalize_existing_or_ancestor(path: &Path) -> Option<PathBuf> {
    if let Ok(real) = std::fs::canonicalize(path) {
        return Some(real);
    }
    let mut suffix = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else { break };
        if let Ok(mut real) = std::fs::canonicalize(parent) {
            for part in suffix.into_iter().rev() {
                real.push(part);
            }
            return Some(real);
        }
        cur = parent;
    }
    None
}

/// Lexically normalizes an absolute Windows path to plain `X:\...` form without `\\?\` or trailing `\`.
pub(super) fn normalize_plain_path(path: &Path) -> Result<String> {
    let raw = unicode(path.as_os_str())?;
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let mut out = PathBuf::new();
    let mut components = Path::new(stripped).components().peekable();
    if let Some(c @ Component::Prefix(..)) = components.peek().copied() {
        components.next();
        out.push(c.as_os_str());
    }
    for component in components {
        match component {
            Component::Prefix(..) => {}
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(..)) => {}
                _ => out.push(component.as_os_str()),
            },
            Component::Normal(part) => out.push(part),
        }
    }
    let text = unicode(out.as_os_str())?;
    let trimmed = if text.len() > 3 { text.trim_end_matches('\\') } else { text };
    Ok(trimmed.to_owned())
}

fn is_valid_deny_target(path: &str) -> bool {
    let bytes = path.as_bytes();
    // Must be below a local fixed drive root (`X:\something`), never a drive root or UNC/relative path.
    bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":\\" && drive_root(bytes[0]).is_some()
}

fn deduplicate_and_prune(mut paths: Vec<String>) -> Vec<String> {
    paths.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())));
    let mut seen = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for path in paths {
        let key = path.to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        if out.iter().any(|ancestor| path_contains(ancestor, &path)) {
            continue;
        }
        out.push(path);
    }
    out
}

/// Result of probing a candidate private path right before PSEC launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathExistence {
    /// Existing regular file or directory.
    Exists,
    /// Existing symlink, junction, or other reparse point; target must also be checked.
    ReparsePoint,
    /// Confirmed absent (`ERROR_FILE_NOT_FOUND`, `ERROR_PATH_NOT_FOUND`, or `ERROR_DIRECTORY`).
    Missing,
    /// Access denied or unknown error: NOT "missing", must fail closed.
    Unexaminable,
}

/// Filesystem probe abstraction for testing existence filtering and fail-closed errors.
pub(super) trait PathProbe {
    fn entry_state(&self, path: &Path) -> PathExistence;
    fn target_state(&self, path: &Path) -> PathExistence;
    fn is_examinable_parent(&self, path: &Path) -> bool;
}

struct SystemPathProbe;

fn classify_missing_or_unexaminable(err: &std::io::Error) -> PathExistence {
    match err.raw_os_error().map(|c| c as u32) {
        Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DIRECTORY) => PathExistence::Missing,
        _ => PathExistence::Unexaminable,
    }
}

impl PathProbe for SystemPathProbe {
    fn entry_state(&self, path: &Path) -> PathExistence {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                    PathExistence::ReparsePoint
                } else {
                    PathExistence::Exists
                }
            }
            Err(err) => classify_missing_or_unexaminable(&err),
        }
    }

    fn target_state(&self, path: &Path) -> PathExistence {
        match std::fs::metadata(path) {
            Ok(_) => PathExistence::Exists,
            Err(err) => classify_missing_or_unexaminable(&err),
        }
    }

    fn is_examinable_parent(&self, path: &Path) -> bool {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_dir() => std::fs::read_dir(path).is_ok(),
            // A regular file cannot contain children, so any path beneath it genuinely does not exist.
            Ok(meta) => meta.is_file(),
            Err(_) => false,
        }
    }
}

/// Filters candidate `denied_paths` to only those that exist right before launch, because
/// Windows `CreateProcessSecurityEnvironment` rejects non-existent `denied_paths` entries
/// with `0x80070003` (`ERROR_PATH_NOT_FOUND`).
///
/// A missing path is omitted ONLY when its nearest existing ancestor is confirmed readable
/// and examinable. Any access-denied, unreadable, broken-reparse-point, or unknown probe
/// fails closed and refuses launch.
pub(super) fn filter_existing_denied_paths(candidates: &[String]) -> Result<Vec<String>> {
    filter_existing_denied_paths_with(candidates, &SystemPathProbe)
}

pub(super) fn filter_existing_denied_paths_with(candidates: &[String], probe: &dyn PathProbe) -> Result<Vec<String>> {
    let mut existing = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let path = Path::new(candidate);
        match probe.entry_state(path) {
            PathExistence::Exists => existing.push(candidate.clone()),
            PathExistence::ReparsePoint => match probe.target_state(path) {
                PathExistence::Exists => existing.push(candidate.clone()),
                PathExistence::Missing | PathExistence::ReparsePoint | PathExistence::Unexaminable => {
                    return Err(format!(
                        "Cannot verify private path reparse target before launch ({candidate}); refusing to run."
                    ));
                }
            },
            PathExistence::Missing => {
                if !nearest_existing_ancestor_is_readable(path, probe) {
                    return Err(format!(
                        "Cannot examine parent folder of private path ({candidate}); refusing to run."
                    ));
                }
            }
            PathExistence::Unexaminable => {
                return Err(format!("Cannot inspect private path before launch ({candidate}); refusing to run."));
            }
        }
    }
    Ok(deduplicate_and_prune(existing))
}

fn nearest_existing_ancestor_is_readable(path: &Path, probe: &dyn PathProbe) -> bool {
    let mut cur = path.parent();
    while let Some(ancestor) = cur {
        match probe.entry_state(ancestor) {
            PathExistence::Missing => {
                cur = ancestor.parent();
            }
            PathExistence::Exists => return probe.is_examinable_parent(ancestor),
            PathExistence::ReparsePoint => {
                return probe.target_state(ancestor) == PathExistence::Exists && probe.is_examinable_parent(ancestor);
            }
            PathExistence::Unexaminable => return false,
        }
    }
    false
}

/// Case-insensitive Windows path-prefix containment (`parent` equals `child` or is an ancestor).
pub(super) fn path_contains(parent: &str, child: &str) -> bool {
    let parent = parent.trim_end_matches('\\');
    let child = child.trim_end_matches('\\');
    if parent.is_empty() || child.is_empty() {
        return false;
    }
    child.eq_ignore_ascii_case(parent)
        || (child.len() > parent.len()
            && child.get(..parent.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(parent))
            && child.as_bytes().get(parent.len()) == Some(&b'\\'))
}
