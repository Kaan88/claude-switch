//! Project files and folders kept read-only inside Windows ProcessContainer
//! because programs outside the sandbox (Git, Cargo, VS Code, Claude Switch,
//! Codex, OpenCode, direnv) execute or load hooks/tasks from them.
//!
//! Protected-metadata carve-outs (`.git`, `.codex`, `.agents`, and linked
//! worktree `gitdir:`/`commondir` resolution) are adapted from OpenAI Codex,
//! `codex-rs/mxc-sandbox` (Apache-2.0), extended for Switch and IDE/build
//! auto-run configurations and nested repositories.

use std::collections::HashSet;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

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

const SKIP_WALK_DIRS: &[&str] =
    &["target", "node_modules", ".venv", "venv", "__pycache__", "dist", "build", "out", ".next"];

const MAX_WALK_DEPTH: usize = 8;
const MAX_WALK_ENTRIES: usize = 20_000;
const MAX_NESTED_PATHS: usize = 256;
const MAX_GIT_POINTER_BYTES: u64 = 4096;

/// True when `path` itself is inside or named after any protected project config/VCS entry.
pub(super) fn is_protected_path(path: &Path) -> bool {
    path.components().any(|part| is_protected_name(part.as_os_str()))
}

pub(crate) fn is_protected_name(name: &std::ffi::OsStr) -> bool {
    PROTECTED_NAMES.iter().any(|entry| name.eq_ignore_ascii_case(entry))
}

/// Collects all read-only paths under `cwd` (always including top-level
/// `PROTECTED_NAMES` even before they exist, plus any nested protected files,
/// nested `.git` directories/files, and any resolved worktree `gitdir`/`commondir`
/// that lies inside `cwd`).
pub(super) fn collect_protected_paths(cwd: &Path) -> Vec<String> {
    let Ok(cwd_norm) = normalize_plain_path(cwd) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |path: &Path| {
        if let Ok(norm) = normalize_plain_path(path) {
            let key = norm.to_ascii_lowercase();
            if seen.insert(key) {
                out.push(norm);
            }
        }
    };

    // Always protect top-level entries even if absent, so a sandboxed command cannot create them.
    for name in PROTECTED_NAMES {
        let entry = cwd.join(name);
        push(&entry);
        if name.eq_ignore_ascii_case(".git") {
            protect_git_targets(&entry, &cwd_norm, &mut push);
        }
    }

    // Walk nested subdirectories to find nested repos, worktrees and tool configs.
    let mut visited = 0usize;
    let mut nested_added = 0usize;
    walk_nested(cwd, &cwd_norm, 0, &mut visited, &mut nested_added, &mut push);
    out
}

fn walk_nested(
    dir: &Path,
    cwd_norm: &str,
    depth: usize,
    visited: &mut usize,
    nested_added: &mut usize,
    push: &mut impl FnMut(&Path),
) {
    if depth >= MAX_WALK_DEPTH || *visited >= MAX_WALK_ENTRIES || *nested_added >= MAX_NESTED_PATHS {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *visited >= MAX_WALK_ENTRIES || *nested_added >= MAX_NESTED_PATHS {
            break;
        }
        *visited += 1;
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let path = entry.path();
        if is_protected_name(&name) {
            if depth > 0 {
                push(&path);
                *nested_added += 1;
                if name.eq_ignore_ascii_case(".git") {
                    protect_git_targets(&path, cwd_norm, push);
                }
            }
            // Do not descend into a directory already marked read-only as a whole.
            continue;
        }
        if kind.is_dir() && !SKIP_WALK_DIRS.iter().any(|skip| name.eq_ignore_ascii_case(skip)) {
            walk_nested(&path, cwd_norm, depth + 1, visited, nested_added, push);
        }
    }
}

/// Resolves a `.git` pointer file (`gitdir: <path>`) and its `commondir` (if any).
/// Targets outside `cwd` are already read-only under the drive-root grant; targets
/// that resolve inside `cwd` are explicitly added to `readonly_paths`.
fn protect_git_targets(git_entry: &Path, cwd_norm: &str, push: &mut impl FnMut(&Path)) {
    for target in resolve_git_pointer_targets(git_entry) {
        if let Ok(norm) = normalize_plain_path(&target)
            && path_contains(cwd_norm, &norm)
        {
            push(Path::new(&norm));
        }
    }
}

/// Parses a worktree or submodule `.git` file and returns the resolved `gitdir`
/// and optional `commondir` directories. Returns empty if `git_entry` is a directory
/// or not a valid `gitdir:` pointer file.
pub(super) fn resolve_git_pointer_targets(git_entry: &Path) -> Vec<PathBuf> {
    let Ok(meta) = fs::symlink_metadata(git_entry) else {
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
