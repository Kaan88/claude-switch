//! What Housekeeping moves to the Recycle Bin once the user chose and confirmed it.
//!
//! A list is old the moment it is drawn, so [`remove`] trusts nothing of it but the path: whether
//! the thing is still what it was, whether anything works in it and whether something in it exists
//! nowhere else is looked up again right before the move. Nothing is ever deleted for good.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use super::{Busy, Marker, check_path, former_contents, git, holds_home, is_target, key, listed_worktrees, own_marker};
use crate::Roots;
use crate::delete::Bin;

/// One thing a row stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Removal {
    Build(PathBuf),
    Worktree {
        repo: PathBuf,
        path: PathBuf,
    },
    /// A folder with nothing but the `.git` file of a worktree Git no longer knows.
    Former {
        repo: PathBuf,
        path: PathBuf,
    },
    Note(PathBuf),
}

impl Removal {
    pub fn path(&self) -> &Path {
        match self {
            Self::Build(path) | Self::Worktree { path, .. } | Self::Former { path, .. } | Self::Note(path) => path,
        }
    }
}

/// What is in use at the moment of the move.
#[derive(Clone, Debug, Default)]
pub struct InUse {
    /// The folders running sessions and open tabs work in.
    pub folders: Vec<PathBuf>,
    /// The sessions (lower case) that run or are open, and those they were handed over from.
    pub sessions: HashSet<String>,
    pub home: Option<PathBuf>,
}

/// A session may be building in the project a build folder belongs to.
pub(super) fn build_in_use(busy: &Busy, build: &Path) -> bool {
    let own = build.file_name().is_some_and(|name| name == "target");
    busy.holds(build) || own && build.parent().is_some_and(|project| busy.holds(project))
}

/// The first entry of a build folder that cargo does not make, which someone may have put there.
pub(super) fn foreign_entry(build: &Path) -> io::Result<Option<String>> {
    const FILES: [&str; 5] = [
        "CACHEDIR.TAG",
        ".rustc_info.json",
        ".rustdoc_fingerprint.json",
        ".cargo-lock",
        ".future-incompat-report.json",
    ];
    const FOLDERS: [&str; 7] = ["debug", "release", "doc", "tmp", "package", "nextest", "criterion"];
    let profile = |dir: &Path| [".fingerprint", "deps", ".cargo-lock"].iter().any(|part| dir.join(part).exists());
    for entry in std::fs::read_dir(build)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let ours = if entry.file_type()?.is_dir() {
            FOLDERS.contains(&name.as_str())
                || profile(&path)
                // `<target triple>/<profile>`
                || std::fs::read_dir(&path)?.flatten().any(|inner| profile(&inner.path()))
        } else {
            FILES.contains(&name.as_str())
        };
        if !ours {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Moves `item` to the Recycle Bin, or says in one sentence why it stays.
pub fn remove(item: &Removal, roots: &Roots, in_use: &InUse, bin: &dyn Bin) -> Result<(), String> {
    let busy = Busy::new(&in_use.folders);
    match item {
        Removal::Note(path) => {
            crate::compact::recycle_note(roots, path, &|id| in_use.sessions.contains(&id.to_ascii_lowercase()), bin)
        }
        Removal::Build(path) => {
            folder(path, in_use)?;
            if !is_target(path) {
                return Err("It is no longer a cargo build folder.".into());
            }
            if build_in_use(&busy, path) {
                return Err("A session or tab works in its project.".into());
            }
            if let Some(name) = foreign_entry(path).map_err(|e| format!("It could not be read ({e})."))? {
                return Err(format!("It holds \u{201c}{name}\u{201d}, which cargo did not make."));
            }
            if tracked(path) {
                return Err("Git tracks files in it.".into());
            }
            recycle_folder(path, bin)
        }
        Removal::Worktree { repo, path } => {
            folder(path, in_use)?;
            worktree_is_spare(repo, path, &busy)?;
            recycle_folder(path, bin)
        }
        Removal::Former { repo, path } => {
            folder(path, in_use)?;
            let listed = listed_worktrees(repo).map_err(|e| format!("Git could not list the worktrees ({e})."))?;
            if !matches!(own_marker(path), Some(Marker::Loose { .. }))
                || listed.iter().any(|l| key(&l.path) == key(path))
            {
                return Err("It is a worktree again.".into());
            }
            former_contents(path).map_err(|e| format!("It {e}."))?;
            if busy.holds(path) {
                return Err("A session or tab works in it.".into());
            }
            recycle_folder(path, bin)
        }
    }
}

fn folder(path: &Path, in_use: &InUse) -> Result<(), String> {
    check_path(path).map_err(|e| format!("It could not be checked ({e})."))?;
    if !path.is_dir() || holds_home(path, in_use.home.as_deref()) {
        return Err("It is not a folder that may be removed.".into());
    }
    Ok(())
}

/// Whether Git tracks anything in `path`; no repository there tracks nothing.
fn tracked(path: &Path) -> bool {
    match git(path, &["ls-files", "-z", "--", "."]) {
        Ok(files) => !files.is_empty(),
        Err(e) => !e.to_string().contains("not a git repository"),
    }
}

/// Everything the worktree holds is somewhere else too: its commits are in the main branch and on
/// a remote, and no file is changed or new.
fn worktree_is_spare(repo: &Path, path: &Path, busy: &Busy) -> Result<(), String> {
    let git_said = |e: io::Error| format!("Git could not check it ({e}).");
    let mut listed = listed_worktrees(repo).map_err(git_said)?.into_iter();
    let base = listed.next().and_then(|main| main.branch);
    let own = listed.find(|l| key(&l.path) == key(path)).ok_or("Git no longer lists it as a worktree.")?;
    let now = super::read_worktree(repo, base, own, busy);
    if let Err(why) = super::report::worktree_removal(&now) {
        return Err(why);
    }
    let status = git(path, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--ignore-submodules=none"])
        .map_err(git_said)?;
    match status.split('\0').filter(|line| !line.is_empty()).count() {
        0 => Ok(()),
        1 => Err("It has 1 changed or new file that is not committed.".into()),
        n => Err(format!("It has {n} changed or new files that are not committed.")),
    }
}

fn recycle_folder(path: &Path, bin: &dyn Bin) -> Result<(), String> {
    bin.check(&[path]).map_err(|e| format!("The Recycle Bin cannot take it: {e}."))?;
    #[cfg(windows)]
    not_open(path)?;
    bin.recycle(path).map_err(|e| format!("It could not be moved to the Recycle Bin ({e})."))?;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err("Part of it is still there. Look at the folder and the Recycle Bin.".into()),
    }
}

/// Windows renames no folder in which a program has a file open or works, so a rename there and
/// back tells whether one does (a build, a terminal, an agent Switch did not start).
#[cfg(windows)]
fn not_open(path: &Path) -> Result<(), String> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".switch-check-{}", std::process::id()));
    let aside = path.with_file_name(name);
    if std::fs::symlink_metadata(&aside).is_ok() {
        return Err(format!("{} is in the way.", aside.display()));
    }
    std::fs::rename(path, &aside).map_err(|_| "A program has it, or a file in it, open.".to_owned())?;
    for wait in [0, 50, 200, 1000] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        if std::fs::rename(&aside, path).is_ok() {
            return Ok(());
        }
    }
    Err(format!("It could not be given its name back. It is now at {}.", aside.display()))
}
