//! Shared path policy for private places, protected files, `.env` files, and path resolution.
//!
//! Kept free of OS sandbox code so the shell rules, native file tools, and sandbox policies
//! can all share one source of truth.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use crate::command_safety::Shell;

/// Protected project files and folders that should always ask before being written or redirected
/// into, because programs outside the agent execute or load hooks/tasks/configs from them.
pub const PROTECTED_NAMES: &[&str] = &[
    ".git",
    ".codex",
    ".agents",
    ".claude",
    ".mcp.json",
    ".opencode",
    "opencode.json",
    "opencode.jsonc",
    ".vscode",
    ".idea",
    ".cargo",
    ".husky",
    ".githooks",
    ".envrc",
];

const MAX_SYMLINK_HOPS: usize = 8;
const MAX_GIT_POINTER_BYTES: u64 = 4096;

/// Environment view used for path expansion and private-root discovery.
/// Defaults to the current process environment; tests can supply an isolated map.
#[derive(Debug, Clone, Default)]
pub struct EnvView {
    overrides: Option<HashMap<String, String>>,
}

impl EnvView {
    pub fn process() -> Self {
        Self { overrides: None }
    }

    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut map = HashMap::new();
        for (k, v) in pairs {
            map.insert(k.to_owned(), v.to_owned());
        }
        Self { overrides: Some(map) }
    }

    pub fn is_isolated(&self) -> bool {
        self.overrides.is_some()
    }

    pub fn get(&self, key: &str) -> Option<String> {
        if let Some(map) = &self.overrides {
            if let Some(v) = map.get(key) {
                return Some(v.clone());
            }
            return map.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.clone());
        }
        if let Ok(v) = std::env::var(key) {
            return Some(v);
        }
        if cfg!(windows) {
            for (k, v) in std::env::vars() {
                if k.eq_ignore_ascii_case(key) {
                    return Some(v);
                }
            }
        }
        None
    }

    fn homes(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for key in ["USERPROFILE", "HOME"] {
            if let Some(v) = self.get(key)
                && !v.trim().is_empty()
            {
                push_unique_path(&mut out, PathBuf::from(v));
            }
        }
        out
    }

    fn primary_home(&self) -> Option<PathBuf> {
        self.homes().into_iter().next()
    }
}

/// A private location with its resolved path and short display label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateRoot {
    pub path: PathBuf,
    pub label: &'static str,
}

/// Collects the default private locations known in round 1:
/// - `~/.ssh`, `~/.aws`, `~/.gnupg` (and custom `GNUPGHOME`, `AWS_SHARED_CREDENTIALS_FILE`, `AWS_CONFIG_FILE`)
/// - Browser profiles (Chrome, Edge, Brave, Chromium, Firefox across Windows/Linux/macOS)
/// - Any extra private folders passed in (such as Switch's settings folder).
pub fn private_roots(extra_private: &[PathBuf], env: &EnvView) -> Vec<PrivateRoot> {
    let mut out = Vec::new();
    let mut add = |p: PathBuf, label: &'static str| {
        let norm = normalize_lexical(&p);
        let resolved = resolve_path(Path::new(""), &p);
        push_private(&mut out, norm, label);
        push_private(&mut out, resolved, label);
    };

    for p in extra_private {
        if !p.as_os_str().is_empty() {
            add(p.clone(), "Claude Switch settings");
        }
    }

    for home in env.homes() {
        add(home.join(".ssh"), "~/.ssh");
        add(home.join(".aws"), "~/.aws");
        add(home.join(".gnupg"), "~/.gnupg");

        // Linux browser profiles
        for rel in [
            ".config/google-chrome",
            ".config/google-chrome-beta",
            ".config/google-chrome-unstable",
            ".config/chromium",
            ".config/microsoft-edge",
            ".config/BraveSoftware/Brave-Browser",
            ".mozilla/firefox",
        ] {
            add(home.join(rel), "browser profile");
        }

        // macOS browser profiles
        for rel in [
            "Library/Application Support/Google/Chrome",
            "Library/Application Support/Microsoft Edge",
            "Library/Application Support/BraveSoftware/Brave-Browser",
            "Library/Application Support/Firefox",
        ] {
            add(home.join(rel), "browser profile");
        }
    }

    // Windows Roaming AppData
    let mut roaming = Vec::new();
    if let Some(v) = env.get("APPDATA").filter(|s| !s.trim().is_empty()) {
        push_unique_path(&mut roaming, PathBuf::from(v));
    } else if cfg!(windows) {
        for home in env.homes() {
            push_unique_path(&mut roaming, home.join("AppData").join("Roaming"));
        }
    }
    for dir in roaming {
        add(dir.join("gnupg"), "~/.gnupg");
        add(dir.join("Mozilla").join("Firefox"), "browser profile");
    }

    // Windows Local AppData
    let mut local = Vec::new();
    if let Some(v) = env.get("LOCALAPPDATA").filter(|s| !s.trim().is_empty()) {
        push_unique_path(&mut local, PathBuf::from(v));
    } else if cfg!(windows) {
        for home in env.homes() {
            push_unique_path(&mut local, home.join("AppData").join("Local"));
        }
    }
    for dir in local {
        for rel in [
            "Google/Chrome/User Data",
            "Google/Chrome Beta/User Data",
            "Google/Chrome SxS/User Data",
            "Microsoft/Edge/User Data",
            "Microsoft/Edge Beta/User Data",
            "Microsoft/Edge Dev/User Data",
            "Microsoft/Edge SxS/User Data",
            "BraveSoftware/Brave-Browser/User Data",
            "BraveSoftware/Brave-Browser-Beta/User Data",
            "BraveSoftware/Brave-Browser-Nightly/User Data",
            "Mozilla/Firefox",
        ] {
            add(dir.join(rel), "browser profile");
        }
    }

    // XDG config browser profiles
    if let Some(xdg) = env.get("XDG_CONFIG_HOME").filter(|s| !s.trim().is_empty()) {
        let dir = PathBuf::from(xdg);
        for rel in [
            "google-chrome",
            "google-chrome-beta",
            "google-chrome-unstable",
            "chromium",
            "microsoft-edge",
            "BraveSoftware/Brave-Browser",
        ] {
            add(dir.join(rel), "browser profile");
        }
    }

    // Custom single-path credential overrides
    for (var, label) in
        [("GNUPGHOME", "~/.gnupg"), ("AWS_SHARED_CREDENTIALS_FILE", "~/.aws"), ("AWS_CONFIG_FILE", "~/.aws")]
    {
        if let Some(val) = env.get(var).filter(|s| !s.trim().is_empty()) {
            add(PathBuf::from(val), label);
        }
    }

    out
}

fn push_private(out: &mut Vec<PrivateRoot>, path: PathBuf, label: &'static str) {
    if !out.iter().any(|existing| paths_equal(&existing.path, &path)) {
        out.push(PrivateRoot { path, label });
    }
}

fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.iter().any(|existing| paths_equal(existing, &path)) {
        out.push(path);
    }
}

/// Precomputed private-location matcher so `private_roots` is resolved once per analysis
/// rather than once per argument token.
#[derive(Debug, Clone)]
pub struct PrivateMatcher {
    roots: Vec<PrivateRoot>,
    readable: Vec<PathBuf>,
}

impl PrivateMatcher {
    pub fn new(extra_private: &[PathBuf], readable: &[PathBuf], env: &EnvView) -> Self {
        Self { roots: private_roots(extra_private, env), readable: readable.to_vec() }
    }

    pub fn match_path(&self, cwd: &Path, path: &Path) -> Option<&'static str> {
        let joined = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
        let lexical = normalize_lexical(&joined);
        let resolved = resolve_path(cwd, path);

        let has_parent_dir = path.components().any(|c| c == Component::ParentDir);
        if !has_parent_dir && is_under_any(&resolved, &self.readable) && is_under_any(&lexical, &self.readable) {
            return None;
        }

        for candidate in [&resolved, &lexical] {
            for root in &self.roots {
                if path_contains(&root.path, candidate) {
                    return Some(root.label);
                }
            }
        }
        None
    }

    pub fn match_str(&self, cwd: &Path, raw: &str, env: &EnvView) -> Option<&'static str> {
        let tool_path = resolve_tool_path(cwd, raw, env);
        if let Some(label) = self.match_path(cwd, &tool_path) {
            return Some(label);
        }
        if tool_path != Path::new(raw) {
            return self.match_path(cwd, Path::new(raw));
        }
        None
    }
}

/// Checks if `path` (raw or resolved through symlinks and `..`) falls inside any private root,
/// skipping Switch's explicitly `readable` paths (such as `own/AGENTS.md` and `own/skills`) when
/// the resolved path stays inside `readable`.
pub fn match_private(
    cwd: &Path,
    path: &Path,
    extra_private: &[PathBuf],
    readable: &[PathBuf],
    env: &EnvView,
) -> Option<&'static str> {
    PrivateMatcher::new(extra_private, readable, env).match_path(cwd, path)
}

/// Like [`match_private`], for a raw path string that may begin with `~` (e.g. from Read/Grep/Glob/Write/Edit).
pub fn match_private_str(
    cwd: &Path,
    raw: &str,
    extra_private: &[PathBuf],
    readable: &[PathBuf],
    env: &EnvView,
) -> Option<&'static str> {
    PrivateMatcher::new(extra_private, readable, env).match_str(cwd, raw, env)
}

/// Resolves a native tool path (`Read`, `Grep`, `Glob`, `Write`, `Edit`) uniformly for both
/// permission checks and tool execution: expands leading `~` against `env`, otherwise joins
/// relative paths onto `cwd`.
pub fn resolve_tool_path(cwd: &Path, raw: &str, env: &EnvView) -> PathBuf {
    if let Some(expanded) = expand_tilde_str(raw, env) {
        return expanded;
    }
    let p = Path::new(raw);
    if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) }
}

/// System temporary directories (`GetTempPath` / `std::env::temp_dir`, `$TMPDIR`, `$TEMP`,
/// `$TMP`, and `/tmp`, `/var/tmp` on Unix), canonicalized and deduplicated.
pub fn temp_roots(env: &EnvView) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_dir = |p: PathBuf| {
        if p.as_os_str().is_empty() {
            return;
        }
        if let Some(canon) = canonical_dir(&p) {
            push_unique_path(&mut out, canon);
        } else {
            push_unique_path(&mut out, normalize_lexical(&p));
        }
    };
    if !env.is_isolated() {
        push_dir(std::env::temp_dir());
    }
    for var in ["TMPDIR", "TEMP", "TMP"] {
        if let Some(v) = env.get(var)
            && !v.trim().is_empty()
        {
            push_dir(PathBuf::from(v));
        }
    }
    #[cfg(unix)]
    if !env.is_isolated() {
        push_dir(PathBuf::from("/tmp"));
        push_dir(PathBuf::from("/var/tmp"));
    }
    out
}

/// Whether `path` (or its resolved target) is a `.env` file, excluding `.example`, `.sample`,
/// and `.template` variants.
pub fn is_dotenv_path(cwd: &Path, path: &Path) -> bool {
    let joined = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
    let resolved = resolve_path(cwd, path);
    is_dotenv_name(path) || is_dotenv_name(&joined) || is_dotenv_name(&resolved)
}

/// Recognizes only `.env`, `.env.<name>`, and `<name>.env` filenames, excluding `.example`,
/// `.sample`, and `.template` variants and code identifiers like `process.env.NODE_ENV`.
pub fn is_dotenv_name(path: &Path) -> bool {
    is_dotenv_name_on(cfg!(windows), path)
}

fn is_dotenv_name_on(windows: bool, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let name = if windows { windows_name(name) } else { name };
    let lower = name.to_ascii_lowercase();
    if lower.contains(' ') {
        return false;
    }
    if lower == ".env" {
        return true;
    }
    if let Some(suffix) = lower.strip_prefix(".env.") {
        return !suffix.is_empty()
            && !matches!(suffix, "example" | "sample" | "template")
            && !suffix.ends_with(".example")
            && !suffix.ends_with(".sample")
            && !suffix.ends_with(".template");
    }
    if let Some(prefix) = lower.strip_suffix(".env") {
        return !prefix.is_empty()
            && !matches!(prefix, "example" | "sample" | "template")
            && !prefix.ends_with(".example")
            && !prefix.ends_with(".sample")
            && !prefix.ends_with(".template")
            && !prefix.contains('.');
    }
    false
}

/// Checks whether writing to `path` touches a protected project file/folder (e.g. `.git`,
/// `.mcp.json`, `.claude`, `.agents`, `.vscode`, `.cargo`, etc.), returning the protected name.
///
/// `.claude/worktrees/<name>/...` is treated as an ordinary project directory, while nested
/// protected files inside that worktree remain protected.
pub fn match_protected_relative(rel: &Path) -> Option<&'static str> {
    let normals: Vec<&OsStr> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s),
            _ => None,
        })
        .collect();
    let mut i = 0usize;
    let mut used_worktree_rule = false;
    while i < normals.len() {
        let part = normals[i];
        if let Some(matched) = protected_name(part) {
            // Exact worktree rule: `<repo>/.claude/worktrees/<name>/<inside>` stays an ordinary
            // project; `.claude/worktrees` itself, `.claude/worktrees/<file>`, and nested
            // `.claude` inside the worktree remain protected.
            if !used_worktree_rule
                && part.eq_ignore_ascii_case(".claude")
                && normals.get(i + 1).is_some_and(|next| next.eq_ignore_ascii_case("worktrees"))
                && normals.get(i + 2).is_some_and(|name| is_valid_worktree_name(name))
                && i + 3 < normals.len()
            {
                used_worktree_rule = true;
                i += 3;
                continue;
            }
            return Some(matched);
        }
        i += 1;
    }
    None
}

/// [`match_protected_relative`] for `path` as it is spelled, with no link followed, inside one of
/// `roots`: what a link named `.mcp.json` leads to is what the project's settings say.
pub fn match_protected_spelling(roots: &[&Path], path: &Path) -> Option<&'static str> {
    let path = normalize_lexical(path);
    roots.iter().find_map(|root| match_protected_relative(&strip_prefix_platform(&path, &normalize_lexical(root))?))
}

/// The file a symbolic link leads to in the end, or would if it were there. `None`: `path` is none.
pub fn link_target(path: &Path) -> Option<PathBuf> {
    let link = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink());
    link.then(|| resolve_path(Path::new(""), path))
}

/// [`link_target`], when a file made there is one the link then leads to: a `..` behind a folder that is
/// not there leads nowhere, nor does a target that Windows cannot follow. Windows drops such a `..` before
/// it looks, so there the caller has to see whether the link does lead to the file it made.
pub fn link_target_for_write(path: &Path) -> Option<PathBuf> {
    link_target(path)?;
    resolve_with_hops(path, 0, true)
}

/// Checks if `resolved` falls inside any `.git` pointer target (`gitdir` or `commondir`) of `cwd`.
pub fn matches_git_pointer_target(cwd: &Path, resolved: &Path) -> bool {
    let git_entry = cwd.join(".git");
    for target in resolve_git_pointer_targets(&git_entry) {
        let norm_target = resolve_path(cwd, &target);
        if path_contains(&norm_target, resolved) {
            return true;
        }
    }
    false
}

/// Checks whether `path` is inside `cwd` or any of `allowed_folders` (or `temp_dirs` when
/// provided), returning `(root, rel_path)` when inside. Links (including dangling links) and
/// `..` are resolved before comparing.
pub fn inside_allowed(cwd: &Path, allowed_folders: &[PathBuf], path: &str) -> Option<(PathBuf, PathBuf)> {
    inside_allowed_with_temps(cwd, allowed_folders, &[], path)
}

/// Like [`inside_allowed`], also permitting resolved destinations inside `temp_dirs`.
/// When `allow_dir_itself` is true (for checking a visible directory prefix such as `../reports`
/// from `../reports/$name.log`), matching a root directory itself (`rel` empty) also counts as
/// inside that root.
pub fn inside_allowed_with_temps(
    cwd: &Path,
    allowed_folders: &[PathBuf],
    temp_dirs: &[PathBuf],
    path: &str,
) -> Option<(PathBuf, PathBuf)> {
    inside_roots(cwd, allowed_folders, temp_dirs, path, false)
}

/// Like [`inside_allowed_with_temps`], permitting a directory prefix that equals a root itself.
pub fn prefix_inside_allowed_with_temps(
    cwd: &Path,
    allowed_folders: &[PathBuf],
    temp_dirs: &[PathBuf],
    path: &str,
) -> Option<(PathBuf, PathBuf)> {
    inside_roots(cwd, allowed_folders, temp_dirs, path, true)
}

fn inside_roots(
    cwd: &Path,
    allowed_folders: &[PathBuf],
    temp_dirs: &[PathBuf],
    path: &str,
    allow_root_itself: bool,
) -> Option<(PathBuf, PathBuf)> {
    let cwd_real = canonical_dir(cwd)?;
    let full = if Path::new(path).is_absolute() { PathBuf::from(path) } else { cwd_real.join(path) };
    let resolved = resolve_strict_for_write(&full)?;

    if let Some(rel) = strip_prefix_platform(&resolved, &cwd_real)
        && (allow_root_itself || !rel.as_os_str().is_empty())
    {
        return Some((cwd_real, rel));
    }

    for folder in allowed_folders.iter().chain(temp_dirs.iter()) {
        let root_real = canonical_dir(folder).unwrap_or_else(|| normalize_lexical(folder));
        if let Some(rel) = strip_prefix_platform(&resolved, &root_real)
            && (allow_root_itself || !rel.as_os_str().is_empty())
        {
            return Some((root_real, rel));
        }
    }
    None
}

/// Checks whether `path` is strictly inside one of `allowed_folders` (not `cwd` and not temps),
/// returning `(root, rel_path)` when inside. Links and `..` are resolved canonically first.
pub fn inside_only_folders(cwd: &Path, allowed_folders: &[PathBuf], path: &str) -> Option<(PathBuf, PathBuf)> {
    let cwd_real = canonical_dir(cwd)?;
    let full = if Path::new(path).is_absolute() { PathBuf::from(path) } else { cwd_real.join(path) };
    let resolved = resolve_strict_for_write(&full)?;
    for folder in allowed_folders {
        let root_real = canonical_dir(folder).unwrap_or_else(|| normalize_lexical(folder));
        if let Some(rel) = strip_prefix_platform(&resolved, &root_real)
            && !rel.as_os_str().is_empty()
        {
            return Some((root_real, rel));
        }
    }
    None
}

const SANDBOX_HOME_PRIVATE: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".git-credentials",
    ".netrc",
    "_netrc",
    ".config/gh",
    ".config/git/credentials",
    ".config/claude-switch",
    ".claude",
    ".claude.json",
    ".claude-accounts",
    ".codex",
    ".config/opencode",
    ".local/share/opencode",
    ".local/state/opencode",
];

const SANDBOX_ROAMING_PRIVATE: &[&str] = &[
    "claude-switch",
    "Claude",
    "gnupg",
    "GitHub CLI",
    "opencode",
    "Mozilla/Firefox",
    "Microsoft/Credentials",
    "Microsoft/Vault",
    "Microsoft/Protect",
    "Microsoft/Crypto",
    "Microsoft/SystemCertificates",
];

const SANDBOX_LOCAL_PRIVATE: &[&str] = &[
    "claude-switch",
    "claude-switch-output",
    "opencode",
    "Google/Chrome/User Data",
    "Google/Chrome Beta/User Data",
    "Google/Chrome SxS/User Data",
    "Microsoft/Edge/User Data",
    "Microsoft/Edge Beta/User Data",
    "Microsoft/Edge Dev/User Data",
    "Microsoft/Edge SxS/User Data",
    "Mozilla/Firefox",
    "BraveSoftware/Brave-Browser/User Data",
    "BraveSoftware/Brave-Browser-Beta/User Data",
    "BraveSoftware/Brave-Browser-Nightly/User Data",
    "Microsoft/Credentials",
    "Microsoft/Vault",
    "Microsoft/Protect",
];

const SANDBOX_XDG_CONFIG_PRIVATE: &[&str] = &["gh", "git/credentials", "opencode", "claude-switch"];
const SANDBOX_XDG_DATA_PRIVATE: &[&str] = &["opencode", "claude-switch"];
const SANDBOX_XDG_STATE_PRIVATE: &[&str] = &["opencode"];

const SANDBOX_CUSTOM_PRIVATE_VARS: &[&str] = &[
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

#[cfg(windows)]
fn windows_known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
    let mut ptr = std::ptr::null_mut();
    // SAFETY: `id` is a valid Known Folder GUID; on success `ptr` is freed via `CoTaskMemFree`.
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

fn all_home_roots(env: &EnvView) -> Vec<PathBuf> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut out = env.homes();
    #[cfg(windows)]
    if !env.is_isolated()
        && let Some(profile) = windows_known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Profile)
    {
        push_unique_path(&mut out, profile);
    }
    out
}

/// Every credential, browser, SSH, and Switch folder blocked by the sandbox lists (plus any
/// extra private folders), used to refuse offering or honoring outside-folder write grants.
pub fn blocked_write_folder_roots(extra_private: &[PathBuf], env: &EnvView) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = private_roots(extra_private, env).into_iter().map(|r| r.path).collect();
    let mut add = |p: PathBuf| {
        if p.as_os_str().is_empty() {
            return;
        }
        let norm = normalize_lexical(&p);
        let resolved = resolve_path(Path::new(""), &p);
        push_unique_path(&mut out, norm);
        push_unique_path(&mut out, resolved);
    };

    let homes = all_home_roots(env);
    for home in &homes {
        for rel in SANDBOX_HOME_PRIVATE {
            add(home.join(rel));
        }
    }

    let mut roaming = Vec::new();
    if let Some(v) = env.get("APPDATA").filter(|s| !s.trim().is_empty()) {
        push_unique_path(&mut roaming, PathBuf::from(v));
    } else if cfg!(windows) {
        for home in &homes {
            push_unique_path(&mut roaming, home.join("AppData").join("Roaming"));
        }
    }
    #[cfg(windows)]
    if !env.is_isolated()
        && let Some(dir) = windows_known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData)
    {
        push_unique_path(&mut roaming, dir);
    }
    for dir in roaming {
        for rel in SANDBOX_ROAMING_PRIVATE {
            add(dir.join(rel));
        }
    }

    let mut local = Vec::new();
    if let Some(v) = env.get("LOCALAPPDATA").filter(|s| !s.trim().is_empty()) {
        push_unique_path(&mut local, PathBuf::from(v));
    } else if cfg!(windows) {
        for home in &homes {
            push_unique_path(&mut local, home.join("AppData").join("Local"));
        }
    }
    #[cfg(windows)]
    if !env.is_isolated()
        && let Some(dir) = windows_known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData)
    {
        push_unique_path(&mut local, dir);
    }
    for dir in local {
        for rel in SANDBOX_LOCAL_PRIVATE {
            add(dir.join(rel));
        }
    }

    if let Some(v) = env.get("XDG_CONFIG_HOME").filter(|s| !s.trim().is_empty()) {
        let dir = PathBuf::from(v);
        for rel in SANDBOX_XDG_CONFIG_PRIVATE {
            add(dir.join(rel));
        }
    }
    if let Some(v) = env.get("XDG_DATA_HOME").filter(|s| !s.trim().is_empty()) {
        let dir = PathBuf::from(v);
        for rel in SANDBOX_XDG_DATA_PRIVATE {
            add(dir.join(rel));
        }
    }
    if let Some(v) = env.get("XDG_STATE_HOME").filter(|s| !s.trim().is_empty()) {
        let dir = PathBuf::from(v);
        for rel in SANDBOX_XDG_STATE_PRIVATE {
            add(dir.join(rel));
        }
    }
    for var in SANDBOX_CUSTOM_PRIVATE_VARS {
        if let Some(val) = env.get(var).filter(|s| !s.trim().is_empty()) {
            add(PathBuf::from(val));
        }
    }
    if let Some(val) = env.get("KUBECONFIG").filter(|s| !s.trim().is_empty()) {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for entry in val.split(sep).map(str::trim).filter(|s| !s.is_empty()) {
            add(PathBuf::from(entry));
        }
    }
    if !env.is_isolated() {
        for root in crate::tools::capture::privacy_roots() {
            add(root);
        }
    }
    out
}

fn is_drive_or_fs_root(path: &Path) -> bool {
    !path.components().any(|c| matches!(c, Component::Normal(_))) || path.parent().is_none()
}

/// Whether `path`, inside `root`, is a `.env` file in one of the user's approved folders, which are
/// not the chat's own: it asks each time.
pub fn is_dotenv_in_approved(cwd: &Path, approved: &[PathBuf], root: &Path, path: &Path) -> bool {
    canonical_dir(cwd).is_none_or(|own| !paths_equal(&own, root))
        && approved.iter().any(|folder| paths_equal(folder, root))
        && is_dotenv_path(cwd, path)
}

/// Validates a folder for an outside-folder Write/Edit grant (both when offering and when
/// honoring a saved or session grant). Returns the canonical resolved folder path when safe, or
/// `None` if the folder is relative, unresolvable/dangling, a file, a drive/filesystem root, the
/// user's home folder (or an ancestor of it), inside or an ancestor of any sandbox-blocked
/// private/credential/browser/SSH/Switch folder, or touches any protected project directory name
/// (`.git`, `.claude`, `.mcp.json`, `.vscode`, `.cargo`, etc.).
pub fn validate_write_folder(folder: &Path, extra_private: &[PathBuf], env: &EnvView) -> Option<PathBuf> {
    if !folder.is_absolute() {
        return None;
    }
    let lexical = normalize_lexical(folder);
    let resolved = resolve_strict_for_write(folder)?;
    if let Ok(meta) = std::fs::metadata(&resolved)
        && !meta.is_dir()
    {
        return None;
    }
    let candidates = [&resolved, &lexical];
    for candidate in candidates {
        // Named as a file in it, so that the root of `.claude/worktrees/<name>` is an ordinary folder.
        if is_drive_or_fs_root(candidate) || match_protected_relative(&candidate.join("file")).is_some() {
            return None;
        }
    }
    for home in all_home_roots(env) {
        let home_lex = normalize_lexical(&home);
        let home_real = resolve_path(Path::new(""), &home);
        for candidate in candidates {
            if path_contains(candidate, &home_lex) || path_contains(candidate, &home_real) {
                return None;
            }
        }
    }
    let blocked = blocked_write_folder_roots(extra_private, env);
    for priv_root in &blocked {
        for candidate in candidates {
            if path_contains(priv_root, candidate) || path_contains(candidate, priv_root) {
                return None;
            }
        }
    }
    Some(resolved)
}

/// [`validate_write_folder`] for a folder the user approved, kept as it was resolved then: one that
/// leads elsewhere now, through a link put in its place, is not the folder the card named.
pub fn validate_saved_folder(folder: &Path, extra_private: &[PathBuf], env: &EnvView) -> Option<PathBuf> {
    validate_write_folder(folder, extra_private, env).filter(|valid| paths_equal(valid, &normalize_lexical(folder)))
}

/// Filters `allowed_folders` through [`validate_saved_folder`] so protected or private locations
/// are never honored even if present in config or mutated directly.
pub fn filter_valid_allowed_folders(
    allowed_folders: &[PathBuf],
    extra_private: &[PathBuf],
    env: &EnvView,
) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(allowed_folders.len());
    for folder in allowed_folders {
        if let Some(valid) = validate_saved_folder(folder, extra_private, env) {
            push_unique_path(&mut out, valid);
        }
    }
    out
}

/// What an outside-folder Write/Edit prompt may offer to grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteFolder {
    pub path: PathBuf,
    pub kind: WriteFolderKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteFolderKind {
    /// The file's own folder.
    Folder,
    /// A linked git worktree, whole.
    Worktree,
    /// A repository's main folder, whole.
    Repository,
}

/// The nearest git worktree or repository around `file` that may be granted whole.
fn enclosing_repository(file: &Path, extra_private: &[PathBuf], env: &EnvView) -> Option<WriteFolder> {
    // The nearest one or none: one further out is another project.
    let root = file.ancestors().skip(1).find(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok())?;
    let git = root.join(".git");
    // A linked worktree's folder in `.git` names the common one beside its own; a submodule's does not.
    let (gitdir, kind) = match resolve_git_pointer_targets(&git).as_slice() {
        [] => (git, WriteFolderKind::Repository),
        [own] => (own.clone(), WriteFolderKind::Repository),
        [own, ..] => (own.clone(), WriteFolderKind::Worktree),
    };
    if !gitdir.join("HEAD").is_file() {
        return None;
    }
    Some(WriteFolder { path: validate_write_folder(root, extra_private, env)?, kind })
}

/// The folder that an outside-folder Write/Edit prompt may offer to grant: the git worktree or
/// repository around the file, else its parent folder. `None` if the target file or that folder is
/// protected, private, inside `cwd`, a home folder, a drive root, or unresolvable, and for a `.env`
/// file, which asks each time.
pub fn outside_write_folder_for_file(
    cwd: &Path,
    raw_path: &str,
    extra_private: &[PathBuf],
    env: &EnvView,
) -> Option<WriteFolder> {
    let tool_path = resolve_tool_path(cwd, raw_path, env);
    let lexical = normalize_lexical(&tool_path);
    let resolved_file = resolve_strict_for_write(&tool_path)?;
    if match_protected_relative(&lexical).is_some() || match_protected_relative(&resolved_file).is_some() {
        return None;
    }
    let blocked = blocked_write_folder_roots(extra_private, env);
    for priv_root in &blocked {
        if path_contains(priv_root, &resolved_file) || path_contains(priv_root, &lexical) {
            return None;
        }
    }
    if let Some(cwd_real) = canonical_dir(cwd)
        && strip_prefix_platform(&resolved_file, &cwd_real).is_some()
    {
        return None;
    }
    if is_dotenv_path(cwd, &tool_path) {
        return None;
    }
    let parent = resolved_file.parent()?;
    if matches_git_pointer_target(parent, &resolved_file) {
        return None;
    }
    enclosing_repository(&resolved_file, extra_private, env).or_else(|| {
        let path = validate_write_folder(parent, extra_private, env)?;
        Some(WriteFolder { path, kind: WriteFolderKind::Folder })
    })
}

/// Resolves a path strictly for write checks (same semantics as `rules::inside`: a dangling
/// symlink or `..` inside a non-existent suffix fails closed and returns `None`).
fn resolve_strict_for_write(full: &Path) -> Option<PathBuf> {
    let parts: Vec<Component> = full.components().collect();
    let mut split = parts.len();
    let mut resolved = loop {
        if split == 0 {
            return None;
        }
        let prefix: PathBuf = parts[..split].iter().collect();
        match prefix.canonicalize() {
            Ok(real) => break strip_verbatim(real),
            Err(_) if std::fs::symlink_metadata(&prefix).is_ok() => return None,
            Err(_) => split -= 1,
        }
    };
    for part in &parts[split..] {
        match part {
            Component::Normal(name) => resolved.push(name),
            _ => return None,
        }
    }
    Some(resolved)
}

fn canonical_dir(dir: &Path) -> Option<PathBuf> {
    dir.canonicalize().ok().map(strip_verbatim)
}

fn is_valid_worktree_name(name: &OsStr) -> bool {
    let Some(text) = name.to_str() else { return false };
    !text.is_empty() && !text.starts_with('.') && !text.contains("..") && protected_name(name).is_none()
}

pub fn protected_name(name: &OsStr) -> Option<&'static str> {
    protected_name_on(cfg!(windows), name)
}

/// The file that Windows opens for `name`: it drops dots and spaces at the end, and what follows a
/// colon names a stream of the file.
fn windows_name(name: &str) -> &str {
    name.split(':').next().unwrap_or(name).trim_end_matches(['.', ' '])
}

fn protected_name_on(windows: bool, name: &OsStr) -> Option<&'static str> {
    let name = name.to_str().filter(|_| windows).map_or(name, |name| OsStr::new(windows_name(name)));
    PROTECTED_NAMES.iter().copied().find(|entry| name.eq_ignore_ascii_case(entry))
}

/// Resolves `path` relative to `cwd`, following symlinks (including dangling links up to a hop
/// limit) and collapsing `..` and `.`, stripping Windows `\\?\` verbatim prefixes.
pub fn resolve_path(cwd: &Path, path: &Path) -> PathBuf {
    let full = if path.is_absolute() || cwd.as_os_str().is_empty() { path.to_path_buf() } else { cwd.join(path) };
    resolve_with_hops(&full, 0, false).unwrap_or_else(|| normalize_lexical(&full))
}

/// `None`, only when `strict`: too many links, or a `..` behind something that is not there.
fn resolve_with_hops(full: &Path, hops: usize, strict: bool) -> Option<PathBuf> {
    if hops >= MAX_SYMLINK_HOPS {
        return (!strict).then(|| normalize_lexical(full));
    }
    let parts: Vec<Component> = full.components().collect();
    let mut split = parts.len();
    let mut resolved = loop {
        if split == 0 {
            return Some(normalize_lexical(full));
        }
        let prefix: PathBuf = parts[..split].iter().collect();
        match std::fs::canonicalize(&prefix) {
            Ok(real) => break strip_verbatim(real),
            Err(_) => {
                if let Ok(meta) = std::fs::symlink_metadata(&prefix)
                    && meta.file_type().is_symlink()
                    && let Ok(target) = std::fs::read_link(&prefix)
                {
                    if strict && !can_follow_on(cfg!(windows), &target) {
                        return None;
                    }
                    let base = prefix.parent().unwrap_or_else(|| Path::new(""));
                    let mut next = if target.is_absolute() { target } else { base.join(target) };
                    for part in &parts[split..] {
                        next.push(part.as_os_str());
                    }
                    return resolve_with_hops(&next, hops + 1, strict);
                }
                split -= 1;
            }
        }
    };
    for part in &parts[split..] {
        match part {
            Component::CurDir => {}
            Component::ParentDir if strict => return None,
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => resolved.push(name),
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    Some(resolved)
}

/// Whether the system follows a link with this `target`. Windows takes no `/` in one: it keeps the target
/// as the program that made the link wrote it, and then finds nothing, also where the file is there.
fn can_follow_on(windows: bool, target: &Path) -> bool {
    !(windows && target.to_string_lossy().contains('/'))
}

/// Lexically normalizes `.` and `..` without touching the filesystem, and strips Windows `\\?\`.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let clean = strip_verbatim(path.to_path_buf());
    let mut out = PathBuf::new();
    let mut normal_depth = 0usize;
    let mut has_root = false;
    for comp in clean.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => {
                has_root = true;
                out.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else if !has_root {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(name) => {
                out.push(name);
                normal_depth += 1;
            }
        }
    }
    out
}

/// Strips Windows `\\?\` and `\\?\UNC\` extended-length prefixes so canonicalized and plain paths
/// compare uniformly.
pub fn strip_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{unc}"));
            }
            if let Some(plain) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(plain);
            }
        }
    }
    path
}

fn is_under_any(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|r| {
        let norm_r = strip_verbatim(r.clone());
        path_contains(&norm_r, path)
    })
}

/// True when `parent` equals `child` or is a directory ancestor of `child`.
/// Case-insensitive on Windows, exact on Unix.
pub fn path_contains(parent: &Path, child: &Path) -> bool {
    strip_prefix_platform(child, parent).is_some()
}

pub fn paths_equal(a: &Path, b: &Path) -> bool {
    strip_prefix_platform(a, b).is_some_and(|rel| rel.as_os_str().is_empty())
}

pub fn strip_prefix_platform(path: &Path, base: &Path) -> Option<PathBuf> {
    let p_comps: Vec<Component> = path.components().collect();
    let b_comps: Vec<Component> = base.components().collect();
    if b_comps.is_empty() || b_comps.len() > p_comps.len() {
        return None;
    }
    for (pc, bc) in p_comps.iter().zip(b_comps.iter()) {
        if !component_eq(*pc, *bc) {
            return None;
        }
    }
    let mut rel = PathBuf::new();
    for c in &p_comps[b_comps.len()..] {
        rel.push(c.as_os_str());
    }
    Some(rel)
}

fn component_eq(a: Component<'_>, b: Component<'_>) -> bool {
    match (a, b) {
        (Component::Normal(a), Component::Normal(b)) => name_eq_on(cfg!(windows), a, b),
        _ if cfg!(windows) => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
        _ => a == b,
    }
}

/// Whether two names are one file's in the same folder. On Windows without regard to case, as its file
/// systems compare it: letter by letter, and with none of its own for `ı`, whose capital is an ASCII `I`.
fn name_eq_on(windows: bool, a: &OsStr, b: &OsStr) -> bool {
    // The same letters: nearly every call, and a script may make many thousands.
    if a == b || !windows {
        return a == b;
    }
    let (Some(a), Some(b)) = (a.to_str(), b.to_str()) else { return a.eq_ignore_ascii_case(b) };
    let capital = |c: char| {
        let mut upper = c.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(upper), None) if upper.is_ascii() == c.is_ascii() => upper,
            _ => c,
        }
    };
    // A name of dots and spaces alone stays as it is.
    let named = |name| Some(windows_name(name)).filter(|name| !name.is_empty()).unwrap_or(name);
    let (a, b) = (named(a), named(b));
    a.chars().map(capital).eq(b.chars().map(capital))
}

/// Result of expanding a shell path token with known home and environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpandedPath {
    /// Every variable in the path resolved cleanly.
    Exact(PathBuf),
    /// An unknown variable appeared partway through, leaving a visible directory prefix before it
    /// (e.g. `../reports/$name.log` -> `../reports`, `$HOME/.ssh/$key` -> `<home>/.ssh`).
    Prefix(PathBuf),
    /// No visible path prefix precedes the unknown variable (e.g. `$out` or `$name.log`).
    Unknown,
}

/// Expands `~`, `$VAR`, `${VAR}`, `$env:VAR`, `${env:VAR}`, and `%VAR%` inside a shell path token.
/// Returns `None` if an unknown variable expansion remains in the path.
pub fn expand_shell_path(raw: &str, shell: Shell, cwd: &Path, env: &EnvView) -> Option<PathBuf> {
    match expand_shell_path_partial(raw, shell, cwd, env) {
        ExpandedPath::Exact(p) => Some(p),
        ExpandedPath::Prefix(_) | ExpandedPath::Unknown => None,
    }
}

/// Like [`expand_shell_path`], preserving the visible directory prefix before the first
/// unresolved variable (e.g. `../reports/$name.log` -> `Prefix("../reports")`).
pub fn expand_shell_path_partial(raw: &str, shell: Shell, cwd: &Path, env: &EnvView) -> ExpandedPath {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ExpandedPath::Unknown;
    }
    let (mut expanded, partial) = expand_env_vars_partial(trimmed, shell, cwd, env);
    if shell == Shell::PowerShell {
        // PowerShell allows quotes around individual path segments (e.g. `...\Chrome\"User Data"`)
        // and uses `\` as a path separator even when analyzed on Unix.
        if expanded.contains('"') {
            expanded = expanded.replace('"', "");
        }
        if !cfg!(windows) && expanded.contains('\\') {
            expanded = expanded.replace('\\', "/");
        }
    }
    // An isolated test off Windows maps only a `/tmp` the script itself spells: a value like
    // `$HOME` may already name a real folder under `/tmp`, and remapping it would hide it.
    let spells_tmp = trimmed == "/tmp" || trimmed.starts_with("/tmp/");
    if (cfg!(windows) || (env.is_isolated() && spells_tmp)) && shell == Shell::Bash {
        // Git Bash / MSYS2 (and isolated tests) map `/tmp` to the configured temporary directory.
        let rest = if expanded == "/tmp" { Some("") } else { expanded.strip_prefix("/tmp/") };
        if let Some(rest) = rest {
            let base = env
                .get("TMPDIR")
                .or_else(|| env.get("TEMP"))
                .or_else(|| env.get("TMP"))
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .or_else(|| (!env.is_isolated()).then(std::env::temp_dir));
            if let Some(base) = base {
                expanded = if rest.is_empty() && expanded.ends_with('/') {
                    format!("{}/", base.to_string_lossy())
                } else if rest.is_empty() {
                    base.to_string_lossy().into_owned()
                } else {
                    base.join(rest).to_string_lossy().into_owned()
                };
            }
        }
    }
    if partial {
        // Keep only complete directory components before the unknown expansion.
        let Some(last_sep) = expanded.rfind(['/', '\\']) else {
            return ExpandedPath::Unknown;
        };
        let dir_part = if last_sep == 0 { &expanded[..1] } else { &expanded[..last_sep] };
        if dir_part.is_empty() {
            return ExpandedPath::Unknown;
        }
        if let Some(tilde) = expand_tilde_str(dir_part, env) {
            return ExpandedPath::Prefix(tilde);
        }
        if dir_part.starts_with('~')
            && (dir_part.len() == 1 || dir_part.starts_with("~/") || dir_part.starts_with("~\\"))
        {
            return ExpandedPath::Unknown;
        }
        return ExpandedPath::Prefix(PathBuf::from(dir_part));
    }
    if let Some(tilde) = expand_tilde_str(&expanded, env) {
        return ExpandedPath::Exact(tilde);
    }
    if expanded.starts_with('~') && (expanded.len() == 1 || expanded.starts_with("~/") || expanded.starts_with("~\\")) {
        return ExpandedPath::Unknown;
    }
    ExpandedPath::Exact(PathBuf::from(expanded))
}

/// Expands leading `~`, `~/...`, or `~\...` against `env`'s home directory.
pub fn expand_tilde_str(raw: &str, env: &EnvView) -> Option<PathBuf> {
    if raw == "~" {
        return env.primary_home();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return env.primary_home().map(|h| h.join(rest));
    }
    None
}

fn expand_env_vars_partial(input: &str, shell: Shell, cwd: &Path, env: &EnvView) -> (String, bool) {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    let lookup = |name: &str| -> Option<String> {
        if name.eq_ignore_ascii_case("PWD") {
            return Some(cwd.to_string_lossy().into_owned());
        }
        if name.eq_ignore_ascii_case("HOME") {
            return env.get("HOME").or_else(|| env.get("USERPROFILE"));
        }
        env.get(name)
    };

    while i < bytes.len() {
        if shell == Shell::Bash
            && (bytes[i] == b'`' || (matches!(bytes[i], b'<' | b'>') && bytes.get(i + 1) == Some(&b'(')))
        {
            return (out, true);
        }
        if shell == Shell::PowerShell && bytes[i] == b'@' && bytes.get(i + 1) == Some(&b'(') {
            return (out, true);
        }
        if bytes[i] == b'$' {
            if i + 1 >= bytes.len() {
                out.push('$');
                i += 1;
                continue;
            }
            if bytes[i + 1] == b'{' {
                let Some(close) = input[i + 2..].find('}') else {
                    return (out, true);
                };
                let inner = &input[i + 2..i + 2 + close];
                let var = inner
                    .strip_prefix("env:")
                    .or_else(|| inner.strip_prefix("ENV:"))
                    .or_else(|| inner.strip_prefix("Env:"))
                    .unwrap_or(inner);
                if !is_simple_var_name(var) {
                    return (out, true);
                }
                let Some(val) = lookup(var) else {
                    return (out, true);
                };
                out.push_str(&val);
                i = i + 2 + close + 1;
                continue;
            }
            if bytes[i + 1] == b'(' {
                return (out, true);
            }
            // PowerShell `$env:NAME`
            if shell == Shell::PowerShell && input[i + 1..].get(..4).is_some_and(|p| p.eq_ignore_ascii_case("env:")) {
                let start = i + 5;
                let mut end = start;
                while end < bytes.len() && is_var_char(bytes[end]) {
                    end += 1;
                }
                if end == start {
                    return (out, true);
                }
                let Some(val) = lookup(&input[start..end]) else {
                    return (out, true);
                };
                out.push_str(&val);
                i = end;
                continue;
            }
            if is_var_start(bytes[i + 1]) {
                let start = i + 1;
                let mut end = start + 1;
                while end < bytes.len() && is_var_char(bytes[end]) {
                    end += 1;
                }
                let Some(val) = lookup(&input[start..end]) else {
                    return (out, true);
                };
                out.push_str(&val);
                i = end;
                continue;
            }
            out.push('$');
            i += 1;
            continue;
        }
        // Windows `%VAR%` syntax
        if bytes[i] == b'%'
            && let Some(rel_end) = input[i + 1..].find('%')
            && rel_end > 0
        {
            let name = &input[i + 1..i + 1 + rel_end];
            if is_simple_var_name(name)
                && let Some(val) = lookup(name)
            {
                out.push_str(&val);
                i = i + 1 + rel_end + 1;
                continue;
            }
        }
        let Some(ch) = input[i..].chars().next() else {
            return (out, true);
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, false)
}

fn is_var_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_var_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_simple_var_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && is_var_start(b[0]) && b[1..].iter().copied().all(is_var_char)
}

fn resolve_git_pointer_targets(git_entry: &Path) -> Vec<PathBuf> {
    let Ok(meta) = std::fs::symlink_metadata(git_entry) else {
        return Vec::new();
    };
    if !meta.is_file() {
        return Vec::new();
    }
    let Some(text) = read_bounded_text(git_entry) else {
        return Vec::new();
    };
    let Some(first_line) = text.lines().next().map(str::trim) else {
        return Vec::new();
    };
    let Some(raw_gitdir) = first_line.strip_prefix("gitdir:").map(str::trim) else {
        return Vec::new();
    };
    if raw_gitdir.is_empty() {
        return Vec::new();
    }
    let base = git_entry.parent().unwrap_or_else(|| Path::new("."));
    let gitdir = resolve_path(base, Path::new(raw_gitdir));
    let mut out = vec![gitdir.clone()];
    let commondir_file = gitdir.join("commondir");
    if let Some(common_text) = read_bounded_text(&commondir_file)
        && let Some(raw_common) = common_text.lines().next().map(str::trim).filter(|s| !s.is_empty())
    {
        let common = resolve_path(&gitdir, Path::new(raw_common));
        if !out.iter().any(|existing| paths_equal(existing, &common)) {
            out.push(common);
        }
    }
    out
}

fn read_bounded_text(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(MAX_GIT_POINTER_BYTES).read_to_string(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows opens `.git` for `.git.`, `.git ` and `.git::$INDEX_ALLOCATION`. Before there is such a
    /// file the system does not say so, and the name alone has to do.
    #[test]
    fn windows_follows_no_link_whose_target_has_a_slash() {
        for (target, windows) in [("src/a.txt", false), ("/src", false), (r"src\a.txt", true), ("a.txt", true)] {
            assert_eq!(can_follow_on(true, Path::new(target)), windows, "{target}");
            assert!(can_follow_on(false, Path::new(target)), "{target}");
        }
    }

    #[test]
    fn names_that_windows_reads_as_one_are_one() {
        let eq = |windows, a: &str, b: &str| name_eq_on(windows, OsStr::new(a), OsStr::new(b));
        for (a, b) in [
            ("proj.", "proj"),
            (".ssh. .", ".SSH"),
            (".ssh::$INDEX_ALLOCATION", ".ssh"),
            ("ÇİĞ", "çİğ"),
            ("...", "..."),
        ] {
            assert!(eq(true, a, b) && eq(true, b, a), "{a:?} {b:?}");
        }
        for (a, b) in
            [("proj", "proj2"), (" proj", "proj"), ("...", "."), ("ı", "i"), ("ı", "I"), ("İ", "i"), ("ß", "ss")]
        {
            assert!(!eq(true, a, b) && !eq(true, b, a), "{a:?} {b:?}");
        }
        // Elsewhere each is a name of its own.
        for (a, b) in [("proj.", "proj"), ("Proj", "proj"), ("ç", "Ç")] {
            assert!(!eq(false, a, b), "{a:?} {b:?}");
        }
    }

    #[test]
    fn a_name_that_windows_reads_as_a_protected_one_is_protected() {
        for (name, protected) in [
            (".git.", ".git"),
            (".git ", ".git"),
            (".GIT. .", ".git"),
            (".git::$INDEX_ALLOCATION", ".git"),
            (".mcp.json.", ".mcp.json"),
            (".mcp.json::$DATA", ".mcp.json"),
            (".mcp.json:other", ".mcp.json"),
            (".envrc ", ".envrc"),
            (".vscode", ".vscode"),
        ] {
            assert_eq!(protected_name_on(true, OsStr::new(name)), Some(protected), "{name:?}");
        }
        for name in [".gitignore", ".git.x", " .git", "git.", "x:.git", ".", "..", " "] {
            assert_eq!(protected_name_on(true, OsStr::new(name)), None, "{name:?}");
        }
        // Elsewhere these are names of their own.
        for name in [".git.", ".git ", ".git:x"] {
            assert_eq!(protected_name_on(false, OsStr::new(name)), None, "{name:?}");
        }
        for name in [".env.", ".env ", ".env::$DATA", ".env.local.", "prod.env ", ".env:x"] {
            assert!(is_dotenv_name_on(true, Path::new(name)), "{name:?}");
        }
        for name in [".env.example.", ".env.example::$DATA", "a b.env", "env."] {
            assert!(!is_dotenv_name_on(true, Path::new(name)), "{name:?}");
        }
        assert!(!is_dotenv_name_on(false, Path::new(".env ")));
    }

    #[cfg(windows)]
    #[test]
    fn a_protected_name_that_is_not_there_yet_is_seen_on_windows() {
        for name in [".git./config", ".vscode /tasks.json", ".mcp.json::$DATA", "sub/.claude./settings.json"] {
            assert!(match_protected_relative(Path::new(name)).is_some(), "{name}");
        }
        assert_eq!(match_protected_relative(Path::new(".claude/worktrees/a/src.rs")), None);
    }
}
