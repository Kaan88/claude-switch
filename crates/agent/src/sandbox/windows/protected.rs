//! Project files and folders kept read-only inside Windows ProcessContainer
//! because programs outside the sandbox (Git, Cargo, VS Code, Claude Switch,
//! Codex, OpenCode, direnv) execute or load hooks/tasks from them.
//!
//! Protected-metadata carve-outs (`.git`, `.codex`, `.agents`, and linked
//! worktree `gitdir:`/`commondir` resolution) are adapted from OpenAI Codex,
//! `codex-rs/mxc-sandbox` (Apache-2.0), extended for Switch and IDE/build
//! auto-run configurations and nested repositories.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use super::private::{normalize_plain_path, path_contains};

/// File and directory names kept read-only at the project root and in nested
/// repositories/packages.
pub(crate) const PROTECTED_NAMES: &[&str] = &[
    // Codex read-only carve-outs (Apache-2.0)
    ".git",
    ".codex",
    ".agents",
    // Agent / MCP configurations
    ".claude",
    ".mcp.json",
    ".opencode",
    "opencode.json",
    "opencode.jsonc",
    // IDE, build tool and hook auto-run configurations
    ".vscode",
    ".idea",
    ".cargo",
    ".husky",
    ".githooks",
    ".envrc",
];

const MAX_WALK_DEPTH: usize = 32;
const MAX_WALK_ENTRIES: usize = 50_000;
const MAX_NESTED_PATHS: usize = 512;
const MAX_GIT_POINTER_BYTES: u64 = 4096;
const CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_CACHE_ENTRIES: usize = 32;

/// Outcome of scanning a project tree for protected metadata files and folders.
/// An incomplete scan must never be treated as full protection: auto mode must
/// ask the user instead of running automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProtectedCollection {
    Complete(Vec<String>),
    Incomplete(String),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WalkBounds {
    pub max_depth: usize,
    pub max_entries: usize,
    pub max_nested_paths: usize,
}

impl Default for WalkBounds {
    fn default() -> Self {
        Self { max_depth: MAX_WALK_DEPTH, max_entries: MAX_WALK_ENTRIES, max_nested_paths: MAX_NESTED_PATHS }
    }
}

type StampList = Vec<(PathBuf, Option<SystemTime>)>;

struct CachedScan {
    paths: Vec<String>,
    stamps: StampList,
    collected_at: Instant,
}

static PROTECTED_CACHE: Mutex<Option<HashMap<PathBuf, CachedScan>>> = Mutex::new(None);
#[cfg(test)]
static CACHE_HITS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(super) fn cache_stats() -> (u64, u64) {
    (CACHE_HITS.load(Ordering::Relaxed), CACHE_MISSES.load(Ordering::Relaxed))
}

#[cfg(test)]
pub(super) fn clear_cache() {
    if let Ok(mut guard) = PROTECTED_CACHE.lock() {
        *guard = None;
    }
}

/// True when `path` cannot be used as the writable project root because it is inside or
/// named after a protected project metadata folder.
///
/// Exact Switch worktree rule (F13): `<repo>\.claude\worktrees\<name>` (and non-protected
/// subdirectories below it) is allowed as a writable project root so only that worktree
/// folder gets `readwrite_paths`, while the rest of `<repo>\.claude`, the main checkout,
/// sibling worktrees, and the real `.git` folder all remain outside `readwrite_paths`
/// (read-only). Nested `.claude`, `.claude` itself, `.claude\worktrees` itself, and any
/// protected subfolder inside the worktree remain refused.
pub(super) fn is_protected_path(path: &Path) -> bool {
    let normals: Vec<&OsStr> = path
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
        if is_protected_name(part) {
            if !used_worktree_rule
                && i >= 1
                && part.eq_ignore_ascii_case(".claude")
                && normals.get(i + 1).is_some_and(|next| next.eq_ignore_ascii_case("worktrees"))
                && normals.get(i + 2).is_some_and(|name| is_valid_worktree_name(name))
            {
                used_worktree_rule = true;
                i += 3;
                continue;
            }
            return true;
        }
        i += 1;
    }
    false
}

fn is_valid_worktree_name(name: &OsStr) -> bool {
    let Some(text) = name.to_str() else { return false };
    !text.is_empty() && !text.starts_with('.') && !text.contains("..") && !is_protected_name(name)
}

pub(crate) fn is_protected_name(name: &OsStr) -> bool {
    PROTECTED_NAMES.iter().any(|entry| name.eq_ignore_ascii_case(entry))
}

/// Collects protected read-only paths under `cwd` using a directory-mtime validated cache
/// so large repositories stay fast across approval checks and launch-time rechecks.
pub(crate) fn collect_protected_paths_cached(cwd: &Path) -> ProtectedCollection {
    let Ok(canon) = fs::canonicalize(cwd) else {
        return ProtectedCollection::Incomplete("Cannot resolve the project folder.".into());
    };
    {
        let guard = PROTECTED_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = guard.as_ref()
            && let Some(cached) = map.get(&canon)
            && cached.collected_at.elapsed() < CACHE_TTL
            && stamps_unchanged(&cached.stamps)
        {
            #[cfg(test)]
            CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            return ProtectedCollection::Complete(cached.paths.clone());
        }
    }
    #[cfg(test)]
    CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    match collect_with_bounds(&canon, WalkBounds::default()) {
        Ok((paths, stamps)) => {
            let mut guard = PROTECTED_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let map = guard.get_or_insert_with(HashMap::new);
            if map.len() >= MAX_CACHE_ENTRIES && !map.contains_key(&canon) {
                map.clear();
            }
            map.insert(canon, CachedScan { paths: paths.clone(), stamps, collected_at: Instant::now() });
            ProtectedCollection::Complete(paths)
        }
        Err(reason) => {
            let mut guard = PROTECTED_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(map) = guard.as_mut() {
                map.remove(&canon);
            }
            ProtectedCollection::Incomplete(reason)
        }
    }
}

/// Uncached collection with explicit bounds (used by tests to verify incomplete-scan handling).
#[cfg(test)]
pub(super) fn collect_protected_paths_with_bounds(cwd: &Path, bounds: WalkBounds) -> ProtectedCollection {
    let Ok(canon) = fs::canonicalize(cwd) else {
        return ProtectedCollection::Incomplete("Cannot resolve the project folder.".into());
    };
    match collect_with_bounds(&canon, bounds) {
        Ok((paths, _)) => ProtectedCollection::Complete(paths),
        Err(reason) => ProtectedCollection::Incomplete(reason),
    }
}

fn stamps_unchanged(stamps: &[(PathBuf, Option<SystemTime>)]) -> bool {
    stamps.iter().all(|(path, expected)| fs::symlink_metadata(path).ok().map(|m| m.modified().ok()) == Some(*expected))
}

fn collect_with_bounds(cwd: &Path, bounds: WalkBounds) -> std::result::Result<(Vec<String>, StampList), String> {
    let cwd_norm = normalize_plain_path(cwd)?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut stamps = Vec::new();
    let mut push = |path: &Path| -> std::result::Result<(), String> {
        let norm = normalize_plain_path(path)?;
        let key = norm.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(norm);
        }
        Ok(())
    };

    // Always protect top-level entries even if absent, so a sandboxed command cannot create them.
    for name in PROTECTED_NAMES {
        let entry = cwd.join(name);
        push(&entry)?;
        if name.eq_ignore_ascii_case(".git") {
            protect_git_targets(&entry, &cwd_norm, &mut stamps, &mut push)?;
        }
    }
    for path in git_places(cwd) {
        push(&path)?;
    }
    for file in ["config", "index"] {
        let path = cwd.join(".git").join(file);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            stamps.push((path, meta.modified().ok()));
        }
    }

    let mut count = WalkCount::default();
    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(cwd.to_path_buf());
    walk_nested(cwd, &cwd_norm, 0, bounds, false, &mut count, &mut visited_dirs, &mut stamps, &mut push)?;
    Ok((out, stamps))
}

/// The hooks folder, included config files and submodules of the repository at `root` that are
/// inside `root`, there or not. For one whose folder is missing too, the topmost missing folder.
fn git_places(root: &Path) -> Vec<PathBuf> {
    let root = crate::path_policy::strip_verbatim(root.to_path_buf());
    let places = crate::sandbox::git::places(&root);
    let all = places.git.into_iter().chain(places.hooks).chain(places.config);
    all.filter(|p| *p != root && crate::path_policy::path_contains(&root, p))
        .map(|path| {
            let missing = path.ancestors().take_while(|p| fs::symlink_metadata(p).is_err()).last();
            missing.map_or_else(|| path.clone(), Path::to_path_buf)
        })
        .collect()
}

#[derive(Default)]
struct WalkCount {
    project: usize,
    protected: usize,
    nested: usize,
}

#[allow(clippy::too_many_arguments)]
fn walk_nested(
    dir: &Path,
    cwd_norm: &str,
    depth: usize,
    bounds: WalkBounds,
    inside_protected: bool,
    count: &mut WalkCount,
    visited_dirs: &mut HashSet<PathBuf>,
    stamps: &mut Vec<(PathBuf, Option<SystemTime>)>,
    push: &mut impl FnMut(&Path) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    let dir_meta =
        fs::symlink_metadata(dir).map_err(|_| format!("Cannot inspect project directory '{}'.", dir.display()))?;
    stamps.push((dir.to_path_buf(), dir_meta.modified().ok()));
    let entries = fs::read_dir(dir).map_err(|_| format!("Cannot read project directory '{}'.", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|_| format!("Cannot list entries in '{}'.", dir.display()))?;
        // A large .claude or .git tree is already read-only. Its contents have a
        // separate bound so finding pointers there cannot exhaust the project budget.
        let (visited, limit) = if inside_protected {
            (&mut count.protected, crate::sandbox::scan::MAX_ENTRIES)
        } else {
            (&mut count.project, bounds.max_entries)
        };
        if *visited >= limit {
            return Err(format!(
                "Project folder exceeds the scan limit ({limit} entries); cannot confirm all protected files."
            ));
        }
        *visited += 1;
        let kind =
            entry.file_type().map_err(|_| format!("Cannot determine file type for '{}'.", entry.path().display()))?;
        let name = entry.file_name();
        if inside_protected && kind.is_file() && !name.eq_ignore_ascii_case(".git") {
            continue;
        }
        let path = entry.path();
        let protected = is_protected_name(&name);
        // A worktree under a protected directory can point to metadata elsewhere in the
        // project. Only its pointer needs extra protection inside a read-only directory.
        if protected && depth > 0 && (!inside_protected || name.eq_ignore_ascii_case(".git")) {
            if count.nested >= bounds.max_nested_paths {
                return Err(format!(
                    "Project folder exceeds the protected-path limit ({} nested entries).",
                    bounds.max_nested_paths
                ));
            }
            push(&path)?;
            count.nested += 1;
            if name.eq_ignore_ascii_case(".git") {
                protect_git_targets(&path, cwd_norm, stamps, push)?;
            }
        }
        if kind.is_symlink() {
            // A symlink/junction directory pointing outside cwd is already read-only under the
            // drive-root grant; one pointing inside cwd must be scanned if reachable.
            if let Ok(target) = fs::canonicalize(&path)
                && target.is_dir()
                && let Ok(target_norm) = normalize_plain_path(&target)
                && path_contains(cwd_norm, &target_norm)
                && visited_dirs.insert(target.clone())
            {
                if depth + 1 >= bounds.max_depth {
                    return Err(format!(
                        "Project folder exceeds maximum scan depth ({}); cannot confirm all protected files.",
                        bounds.max_depth
                    ));
                }
                walk_nested(&target, cwd_norm, depth + 1, bounds, false, count, visited_dirs, stamps, push)?;
            }
            continue;
        }
        if kind.is_dir() {
            if depth + 1 >= bounds.max_depth {
                return Err(format!(
                    "Project folder exceeds maximum scan depth ({}); cannot confirm all protected files.",
                    bounds.max_depth
                ));
            }
            if let Ok(canon) = fs::canonicalize(&path) {
                visited_dirs.insert(canon);
            }
            walk_nested(
                &path,
                cwd_norm,
                depth + 1,
                bounds,
                inside_protected || protected,
                count,
                visited_dirs,
                stamps,
                push,
            )?;
        }
    }
    Ok(())
}

/// Resolves a `.git` pointer file (`gitdir: <path>`) and its `commondir` (if any).
/// Targets outside `cwd` are already read-only under the drive-root grant; targets
/// that resolve inside `cwd` are explicitly added to `readonly_paths`.
fn protect_git_targets(
    git_entry: &Path,
    cwd_norm: &str,
    stamps: &mut Vec<(PathBuf, Option<SystemTime>)>,
    push: &mut impl FnMut(&Path) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(git_entry) else {
        return Ok(());
    };
    if !meta.is_file() {
        return Ok(());
    }
    stamps.push((git_entry.to_path_buf(), meta.modified().ok()));
    let text = read_bounded_text(git_entry)
        .ok_or_else(|| format!("Cannot read .git pointer file '{}'.", git_entry.display()))?;
    for target in parse_git_pointer_targets(git_entry, &text) {
        let norm = normalize_plain_path(&target)?;
        if path_contains(cwd_norm, &norm) {
            push(Path::new(&norm))?;
        }
    }
    Ok(())
}

/// Parses a worktree or submodule `.git` file and returns the resolved `gitdir`
/// and optional `commondir` directories. Returns empty if `git_entry` is a directory
/// or not a valid `gitdir:` pointer file.
pub(crate) fn resolve_git_pointer_targets(git_entry: &Path) -> Vec<PathBuf> {
    let Ok(meta) = fs::symlink_metadata(git_entry) else {
        return Vec::new();
    };
    if !meta.is_file() {
        return Vec::new();
    }
    let Some(text) = read_bounded_text(git_entry) else {
        return Vec::new();
    };
    parse_git_pointer_targets(git_entry, &text)
}

fn parse_git_pointer_targets(git_entry: &Path, text: &str) -> Vec<PathBuf> {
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
    let gitdir = resolve_relative(base, raw_gitdir);
    let mut out = vec![gitdir.clone()];
    let commondir_file = gitdir.join("commondir");
    if let Some(common_text) = read_bounded_text(&commondir_file)
        && let Some(raw_common) = common_text.lines().next().map(str::trim).filter(|s| !s.is_empty())
    {
        let common = resolve_relative(&gitdir, raw_common);
        if !out.iter().any(|existing| existing == &common) {
            out.push(common);
        }
    }
    out
}

fn resolve_relative(base: &Path, raw: &str) -> PathBuf {
    let candidate = Path::new(raw);
    let joined = if candidate.is_absolute() { candidate.to_path_buf() } else { base.join(candidate) };
    fs::canonicalize(&joined).unwrap_or(joined)
}

fn read_bounded_text(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(MAX_GIT_POINTER_BYTES).read_to_string(&mut buf).ok()?;
    Some(buf)
}
