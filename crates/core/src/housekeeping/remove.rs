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
use crate::marks::Marks;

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

/// Adds the native sessions that are open anywhere: another window or the headless program has no
/// running-session record, only the writer lock beside the transcript. An open one whose folder
/// nothing tells (a chat without a message yet) is an error, unless `in_use` already names it.
pub fn add_open_native(roots: &Roots, marks: &Marks, in_use: &mut InUse) -> Result<(), String> {
    let unread = |e: io::Error| format!("The native sessions could not be read ({e}).");
    let folders = match std::fs::read_dir(roots.config_file().with_file_name("native")) {
        Ok(folders) => folders,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(unread(e)),
    };
    for folder in folders {
        let folder = folder.map_err(unread)?;
        if !folder.file_type().map_err(unread)?.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(folder.path()).map_err(unread)? {
            let lock = file.map_err(unread)?.path();
            let Some(id) = lock.file_stem().and_then(|name| name.to_str()) else { continue };
            let transcript = lock.with_extension("jsonl");
            if lock.extension().is_none_or(|e| e != "lock") || crate::native_lock::lock_owner(&transcript).is_none() {
                continue;
            }
            let recorded = std::fs::File::open(&transcript)
                .ok()
                .and_then(|file| crate::native_history::read(file, || false).ok())
                .and_then(|history| history.cwd);
            let works_in: Vec<PathBuf> = marks
                .folder(id)
                .map(PathBuf::from)
                .into_iter()
                .chain(recorded)
                .filter(|folder| !folder.as_os_str().is_empty())
                .collect();
            let id_key = id.to_ascii_lowercase();
            if works_in.is_empty() && !in_use.sessions.contains(&id_key) {
                return Err("A native session is open elsewhere, and Switch could not tell its folder.".into());
            }
            in_use.folders.extend(works_in);
            in_use.sessions.extend(marks.handover_from(id).map(str::to_ascii_lowercase));
            in_use.sessions.insert(id_key);
        }
    }
    Ok(())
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
    // `deps` alone does not tell: other tools name folders so too.
    let profile = |dir: &Path| [".fingerprint", ".cargo-lock"].iter().any(|part| dir.join(part).exists());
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
            untracked(path)?;
            stands_alone(path, false)?;
            recycle_folder(path, bin, || Ok(()))
        }
        Removal::Worktree { repo, path } => {
            folder(path, in_use)?;
            worktree_is_spare(repo, path, &busy)?;
            stands_alone(path, true)?;
            // Reading a large worktree takes a while, in which a file may have been written.
            recycle_folder(path, bin, || nothing_uncommitted(path))
        }
        Removal::Former { repo, path } => {
            folder(path, in_use)?;
            let listed = listed_worktrees(repo).map_err(|e| format!("Git could not list the worktrees ({e})."))?;
            if !matches!(own_marker(path), Some(Marker::Loose { main: Some(main), .. }) if key(&main) == key(repo))
                || listed.iter().any(|l| key(&l.path) == key(path))
            {
                return Err("It is a worktree again.".into());
            }
            former_contents(path).map_err(|e| format!("It {e}."))?;
            if busy.holds(path) {
                return Err("A session or tab works in it.".into());
            }
            recycle_folder(path, bin, || former_contents(path).map_err(|e| format!("It {e}.")))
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

/// Git tracks nothing in `path`, or there is no repository.
fn untracked(path: &Path) -> Result<(), String> {
    match git(path, &["ls-files", "-z", "--", "."]) {
        Ok(files) if files.is_empty() => Ok(()),
        Ok(_) => Err("Git tracks files in it.".into()),
        Err(e) if e.to_string().contains("not a git repository") => Ok(()),
        Err(e) => Err(format!("Git could not check it ({e}).")),
    }
}

/// Whether the link at `own` leads out of `root`, all three canonical. A drive mounted in a folder is
/// a link too, but it resolves to its own path.
pub(super) fn leads_out(root: &Path, own: &Path, to: &Path) -> bool {
    to == own || !to.starts_with(root)
}

/// The first place at or below `root` where Linux has something mounted, bind mounts included
/// (`/proc/self/mountinfo`: the fifth field, with spaces and the like as `\040`).
#[cfg(any(target_os = "linux", test))]
pub(super) fn mount_in(mountinfo: &str, root: &Path) -> Option<PathBuf> {
    let points = mountinfo.lines().filter_map(|line| line.split(' ').nth(4));
    let plain = |point: &str| {
        [("\\040", " "), ("\\011", "\t"), ("\\012", "\n"), ("\\134", "\\")]
            .iter()
            .fold(point.to_owned(), |text, (code, is)| text.replace(code, is))
    };
    points.map(|point| PathBuf::from(plain(point))).find(|point| point.starts_with(root))
}

#[cfg(unix)]
fn device(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::dev(meta)
}

/// Nothing in `root` leads or belongs somewhere else: no link goes out of it, nothing is mounted in
/// it and, with `checkouts`, no other checkout or repository lies in it. Git says nothing of a worktree or repository in an ignored folder,
/// and that one may hold work of its own.
fn stands_alone(root: &Path, checkouts: bool) -> Result<(), String> {
    let unread = |e: io::Error| format!("It could not be read whole ({e}).");
    let shown = |path: &Path| path.strip_prefix(root).unwrap_or(path).display().to_string();
    let real = std::fs::canonicalize(root).map_err(unread)?;
    let mounted =
        |path: &Path| format!("Another drive or folder is mounted in it, at \u{201c}{}\u{201d}.", shown(path));
    #[cfg(target_os = "linux")]
    if let Some(at) = std::fs::read_to_string("/proc/self/mountinfo").ok().and_then(|text| mount_in(&text, &real)) {
        return Err(mounted(&root.join(at.strip_prefix(&real).unwrap_or(&at))));
    }
    #[cfg(unix)]
    let drive = device(&std::fs::symlink_metadata(root).map_err(unread)?);
    let mut folders = vec![(root.to_owned(), checkouts)];
    while let Some((folder, checkouts)) = folders.pop() {
        for entry in std::fs::read_dir(&folder).map_err(unread)? {
            let path = entry.map_err(unread)?.path();
            let meta = std::fs::symlink_metadata(&path).map_err(unread)?;
            #[cfg(unix)]
            if device(&meta) != drive {
                return Err(mounted(&path));
            }
            let named = |name: &str| path.file_name().is_some_and(|own| own == name);
            // A repository without a checkout has these three in the folder itself.
            let bare = || named("HEAD") && folder.join("objects").is_dir() && folder.join("refs").is_dir();
            if checkouts && folder != root && (named(".git") || bare()) {
                return Err(format!("It holds another Git checkout, \u{201c}{}\u{201d}.", shown(&folder)));
            }
            // Not every reparse point: a folder kept in a cloud drive is one, and has to be read.
            if meta.file_type().is_symlink() {
                let own = real.join(path.strip_prefix(root).unwrap_or(&path));
                match std::fs::canonicalize(&path) {
                    Ok(to) if !leads_out(&real, &own, &to) => {}
                    Ok(to) if to == own => return Err(mounted(&path)),
                    Ok(_) => return Err(format!("\u{201c}{}\u{201d} in it is a link to another place.", shown(&path))),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(unread(e)),
                }
            } else if meta.is_dir() {
                // The tests of a project make repositories in its build folder.
                let output = checkouts
                    && path.file_name().is_some_and(|name| name == "target")
                    && is_target(&path)
                    && matches!(foreign_entry(&path), Ok(None));
                folders.push((path, checkouts && !output));
            }
        }
    }
    Ok(())
}

/// Everything the worktree holds is somewhere else too: its commits are in the main branch and on
/// a remote, and no file is changed or new.
fn worktree_is_spare(repo: &Path, path: &Path, busy: &Busy) -> Result<(), String> {
    let git_said = |e: io::Error| format!("Git could not check it ({e}).");
    let mut listed = listed_worktrees(repo).map_err(git_said)?.into_iter();
    let base = listed.next().and_then(|main| main.branch);
    let own = listed.find(|l| key(&l.path) == key(path)).ok_or("Git no longer lists it as a worktree.")?;
    let head = own.head.clone();
    super::report::worktree_removal(&super::read_worktree(repo, base, own, busy))?;
    // The list knows the place, not what is there now: another repository may have taken it, or
    // without its `.git` file Git would answer for the repository around it.
    let here = git(path, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir", "HEAD"])
        .map_err(git_said)?;
    let common = git(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).map_err(git_said)?;
    let same = |a: &str, b: &Path| key(Path::new(a)) == key(b);
    match here.lines().collect::<Vec<_>>().as_slice() {
        [top, of, at] if same(top, path) && same(of, Path::new(common.trim_end())) && *at == head => {}
        _ => return Err("Something else is in its place now.".into()),
    }
    // A stopped rebase leaves the tree clean, with the branch and what `--autostash` took in here.
    let own = git(path, &["rev-parse", "--path-format=absolute", "--git-dir"]).map_err(git_said)?;
    let own = Path::new(own.trim_end());
    let under_way =
        ["rebase-merge", "rebase-apply", "sequencer", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG"];
    if under_way.iter().any(|name| std::fs::symlink_metadata(own.join(name)).is_ok()) {
        return Err("A rebase, merge, cherry-pick, revert or bisect in it is not finished.".into());
    }
    // `git status` says nothing of files it was told not to look at.
    let flagged = git(path, &["ls-files", "-v", "-z"]).map_err(git_said)?;
    let unseen = flagged.split('\0').filter_map(|line| line.split_once(' ')).find(|(tag, file)| {
        (*tag == "S" || tag.starts_with(|c: char| c.is_ascii_lowercase()))
            && std::fs::symlink_metadata(path.join(file)).is_ok()
    });
    if let Some((_, file)) = unseen {
        return Err(format!("Git was told not to look at changes in \u{201c}{file}\u{201d}."));
    }
    nothing_uncommitted(path)
}

fn nothing_uncommitted(path: &Path) -> Result<(), String> {
    let status = git(path, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--ignore-submodules=none"])
        .map_err(|e| format!("Git could not check it ({e})."))?;
    match status.split('\0').filter(|line| !line.is_empty()).count() {
        0 => Ok(()),
        1 => Err("It has 1 changed or new file that is not committed.".into()),
        n => Err(format!("It has {n} changed or new files that are not committed.")),
    }
}

/// Moves the folder, after `last` looked once more at what may have changed during the checks.
fn recycle_folder(path: &Path, bin: &dyn Bin, last: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    bin.check(&[path]).map_err(|e| format!("The Recycle Bin cannot take it: {e}."))?;
    #[cfg(windows)]
    not_open(path)?;
    last()?;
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
