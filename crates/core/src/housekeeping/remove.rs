//! What Housekeeping moves to the Recycle Bin once the user chose and confirmed it: cargo build
//! folders and checked Git worktrees on Windows, empty former worktrees and old handover notes.
//!
//! A list is old the moment it is drawn, so [`remove`] trusts nothing of it but the path: whether
//! the thing is still what it was, whether anything works in it and whether something in it was
//! put there by hand is looked up again right before the move. What cannot be told keeps it.

use std::io::{self, BufRead as _, Read as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{Busy, Marker, Places, check_path, former_contents, git, holds_home, is_target, key, listed_worktrees};
use super::{canonical, outputs, own_marker, shown_path, within};
use crate::delete::{Bin, Held};
use crate::marks::Marks;
use crate::{Config, Roots};

mod contents;
mod registration;

/// One thing a row stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Removal {
    Build(PathBuf),
    Worktree {
        repo: PathBuf,
        path: PathBuf,
        identity: String,
        registration: String,
        /// What the folder equals, and the branch that holds that commit (`origin/main`).
        branch: String,
        commit: String,
        merged_into: String,
        ignored: Vec<PathBuf>,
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
            Self::Worktree { path, .. } | Self::Build(path) | Self::Former { path, .. } | Self::Note(path) => path,
        }
    }
}

/// A build folder something changed in this recently may be about to be used again.
const REST: Duration = Duration::from_secs(24 * 60 * 60);

pub(super) const ONLY_ON_WINDOWS: &str = "Switch removes build folders only on Windows for now.";

/// Adds to `places` every session that is open anywhere, and the folder it works in: Claude Code's
/// running sessions, native sessions of other windows, and headless agents. An error when one of
/// them cannot be told.
pub fn add_in_use(roots: &Roots, config: &Config, places: &mut Places) -> Result<(), String> {
    let (running, complete) = crate::running::scan_checked(roots, config);
    if !complete {
        return Err("Switch could not tell which sessions run.".into());
    }
    let marks = Marks::load_for_inventory(roots).map_err(|e| format!("marks.json could not be read ({e})."))?;
    for session in running {
        if !session.cwd.is_absolute() {
            return Err("A session runs, and its record does not say in which folder.".into());
        }
        places.active.extend(marks.handover_from(&session.session_id).map(str::to_ascii_lowercase));
        places.active.insert(session.session_id.to_ascii_lowercase());
        places.busy.push(session.cwd);
    }
    add_open_native(roots, &marks, places)?;
    add_headless(places)
}

/// The transcripts in `folder` whose writer lock is held: only the lock tells that a native
/// session is open. A lock that cannot be tried is an error, not a free one.
fn held_transcripts(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let unread = |e: io::Error| format!("Switch could not tell which native sessions are open ({e}).");
    let files = match std::fs::read_dir(folder) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unread(e)),
    };
    let mut held = Vec::new();
    for file in files {
        let lock = file.map_err(unread)?.path();
        let transcript = lock.with_extension("jsonl");
        if lock.extension().is_some_and(|e| e == "lock")
            && crate::native_lock::lock_state(&transcript).map_err(unread)?.is_some()
        {
            held.push(transcript);
        }
    }
    Ok(held)
}

/// The native sessions that are open in any window. One whose folder nothing tells (a chat without
/// a message yet) is an error, unless `places` already names it.
fn add_open_native(roots: &Roots, marks: &Marks, places: &mut Places) -> Result<(), String> {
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
        for transcript in held_transcripts(&folder.path())? {
            let Some(id) = transcript.file_stem().and_then(|name| name.to_str()) else { continue };
            let recorded = std::fs::File::open(&transcript)
                .ok()
                .and_then(|file| crate::native_history::read(file, || false).ok())
                .and_then(|history| history.cwd);
            let works_in: Vec<PathBuf> =
                marks.folder(id).map(PathBuf::from).into_iter().chain(recorded).filter(|f| f.is_absolute()).collect();
            let id_key = id.to_ascii_lowercase();
            if works_in.is_empty() && !places.active.contains(&id_key) {
                return Err("A native session is open elsewhere, and Switch could not tell its folder.".into());
            }
            places.busy.extend(works_in);
            places.active.extend(marks.handover_from(id).map(str::to_ascii_lowercase));
            places.active.insert(id_key);
        }
    }
    Ok(())
}

/// The headless agents that run. Each holds a lock in the headless program's own folder: beside
/// its transcript, or with `--session-dir` beside a note of its own ([`crate::native_lock::ELSEWHERE`]).
/// The first line says where it works.
fn add_headless(places: &mut Places) -> Result<(), String> {
    let Some(base) = &places.headless else { return Ok(()) };
    let mut folders = Vec::new();
    for part in [crate::native_lock::SESSIONS, crate::native_lock::ELSEWHERE] {
        for transcript in held_transcripts(&base.join(part))? {
            let mut line = String::new();
            let folder = std::fs::File::open(&transcript)
                .and_then(|file| io::BufReader::new(file.take(64 * 1024)).read_line(&mut line))
                .ok()
                .and_then(|_| serde_json::from_str::<serde_json::Value>(&line).ok())
                .and_then(|start| start["cwd"].as_str().map(PathBuf::from))
                .filter(|folder| folder.is_absolute());
            folders.push(folder.ok_or("A headless agent runs, and Switch could not tell its folder.")?);
        }
    }
    places.busy.extend(folders);
    Ok(())
}

/// Where the projects that something works in right now may build to; `None` when one of them
/// cannot be told.
pub(super) fn outputs_in_use(places: &Places) -> Option<Vec<PathBuf>> {
    let mut all = Vec::new();
    for folder in &places.busy {
        all.extend(outputs(folder, places).ok()??);
    }
    Some(all)
}

/// Why a build folder may be needed by something that works right now; `None` when nothing does.
fn build_in_use(places: &Places, outputs: Option<&[PathBuf]>, build: &Path) -> Option<&'static str> {
    let busy = Busy::new(&places.busy);
    let project =
        build.parent().filter(|at| build.file_name().is_some_and(|n| n == "target") || at.join("Cargo.toml").is_file());
    if busy.holds(build) || project.is_some_and(|project| busy.holds(project)) {
        return Some("A session or tab works in its project.");
    }
    let Some(outputs) = outputs else {
        return Some("Switch could not tell where a project in use builds to.");
    };
    let meet = |output: &PathBuf| within(build, output) || within(output, build);
    outputs.iter().any(meet).then_some("A session or tab works in a project that may build into it.")
}

/// The first entry of a build folder that cargo does not make, which someone may have put there.
fn foreign_entry(build: &Path) -> io::Result<Option<String>> {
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

/// Whether the last change is long enough ago. A time in the future, or none, is not.
fn rested(newest: Option<SystemTime>) -> bool {
    newest.and_then(|at| at.elapsed().ok()).is_some_and(|age| age >= REST)
}

/// Whether a file's date lies ahead by more than a clock may be off.
fn in_future(at: SystemTime) -> bool {
    at.duration_since(SystemTime::now()).is_ok_and(|ahead| ahead > Duration::from_secs(60))
}

/// A name found in a folder, in quotes and as this system writes it.
fn quoted(name: &Path) -> String {
    match name.to_str().filter(|text| contents::readable(text)) {
        Some("") => "the folder itself".into(),
        Some(_) => format!("\u{201c}{}\u{201d}", shown_path(name)),
        None => "a name that cannot be shown safely".into(),
    }
}

/// Moves `item` to the Recycle Bin, or says in one sentence why it stays. `in_use` tells what is
/// in use at the moment it is called; it is asked again after the long checks. Once `cancelled`
/// says so, nothing moves any more.
pub fn remove(
    item: &Removal,
    roots: &Roots,
    in_use: &dyn Fn() -> Result<Places, String>,
    bin: &dyn Bin,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let go_on = || check_cancelled(cancelled);
    match item {
        Removal::Worktree { repo, path, identity, registration, .. } => {
            if !cfg!(windows) {
                return Err("Switch moves Git worktrees only on Windows.".into());
            }
            let held = folder(path)?;
            if held.identity() != *identity {
                return Err("The worktree folder changed.".into());
            }
            let verify = || {
                go_on()?;
                let before = contents::inventory(path, cancelled)?;
                if &preview_checked(repo, path, &in_use()?, cancelled)? != item {
                    return Err("The worktree changed since the scan.".into());
                }
                let latest = registration::inspect(
                    repo,
                    path,
                    || {
                        contents::unchanged(path, &before, cancelled).map_err(registration::reason)?;
                        let current = in_use().map_err(registration::reason)?;
                        idle(repo, path, &current, cancelled).map_err(registration::reason)
                    },
                    cancelled,
                )
                .map_err(registration::said)?;
                if &latest.key != registration {
                    return Err("The Git registration changed.".into());
                }
                go_on()
            };
            verify()?;
            recycle(&held, bin, verify)
        }
        Removal::Note(path) => crate::compact::recycle_note(roots, path, &|| Ok(in_use()?.active), &go_on, bin),
        Removal::Build(_) if !cfg!(windows) => Err(ONLY_ON_WINDOWS.to_owned()),
        Removal::Build(path) => remove_build(path, in_use, bin, cancelled),
        Removal::Former { repo, path } => {
            let held = folder(path)?;
            let may_go = || former_may_go(repo, &held.path, &in_use()?);
            may_go()?;
            recycle(&held, bin, || may_go().and_then(|()| go_on()))
        }
    }
}

fn idle(repo: &Path, path: &Path, places: &Places, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    if places.home.is_none() || holds_home(path, places.home.as_deref()) {
        return Err("Switch could not rule out moving the home folder.".into());
    }
    let mut siblings = None;
    for busy in &places.busy {
        check_cancelled(cancelled)?;
        let unknown = "Switch could not locate an open session's working folder.";
        if !busy.is_absolute() {
            return Err(unknown.into());
        }
        // A stale tab outside the selected checkout does not use a real folder.
        // Missing descendants of the selected checkout still protect it.
        if within(busy, path) {
            return Err("A session or tab works in the selected worktree.".into());
        }
        match std::fs::symlink_metadata(busy) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(unknown.into()),
            Ok(_) => {}
        }
        let folder = canonical(busy).filter(|p| p.is_dir()).ok_or(unknown)?;
        if within(&folder, path) {
            return Err("A session or tab works in the selected worktree.".into());
        }
        if !within(&folder, repo) {
            continue;
        }
        // A linked checkout often lives inside the main checkout. Only Git's
        // registered roots can establish that a tab belongs to a sibling.
        if siblings.is_none() {
            let listed = super::listed_worktrees_checked(repo, cancelled)
                .map_err(|_| "Git could not identify the other worktrees.")?;
            siblings = Some(listed);
        }
        let mut other = false;
        for tree in siblings.iter().flatten().skip(1) {
            check_cancelled(cancelled)?;
            if !tree.prunable
                && folder.starts_with(&tree.path)
                && !within(&tree.path, path)
                && !within(path, &tree.path)
                && canonical(&tree.path).as_ref() == Some(&tree.path)
            {
                registration::linked(repo, &tree.path, cancelled)
                    .map_err(|_| "Git could not confirm the open session's worktree.")?;
                other = true;
                break;
            }
        }
        if !other {
            return Err(format!(
                "A session or tab is open in the main checkout, at {}. That blocks all worktrees of this repository.",
                shown_path(busy)
            ));
        }
    }
    Ok(())
}

pub(super) fn preview(repo: &Path, path: &Path, places: &Places) -> Result<Removal, String> {
    preview_checked(repo, path, places, &|| false)
}

fn preview_checked(repo: &Path, path: &Path, places: &Places, cancelled: &dyn Fn() -> bool) -> Result<Removal, String> {
    check_cancelled(cancelled)?;
    if !path.to_str().is_some_and(contents::readable) || !repo.to_str().is_some_and(contents::readable) {
        return Err("The folder name cannot be shown safely.".into());
    }
    idle(repo, path, places, cancelled)?;
    let held = folder(path)?;
    let identity = held.identity();
    let checked = registration::verify(repo, path, cancelled)?;
    let ignored = contents::inspect(path, cancelled)?;
    if folder(path)?.identity() != identity || registration::verify(repo, path, cancelled)? != checked {
        return Err(contents::CHANGED.into());
    }
    let registration::Checked { key: registration, branch, commit, merged_into } = checked;
    let (repo, path) = (repo.to_owned(), path.to_owned());
    Ok(Removal::Worktree { repo, path, identity, registration, branch, commit, merged_into, ignored })
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    if cancelled() { Err("It was stopped before it moved.".to_owned()) } else { Ok(()) }
}

pub(super) fn remove_build(
    path: &Path,
    in_use: &dyn Fn() -> Result<Places, String>,
    bin: &dyn Bin,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let held = folder(path)?;
    let may_go = || {
        let places = in_use()?;
        build_may_go(&held.path, &places, outputs_in_use(&places).as_deref())
    };
    may_go()?;
    untracked(&held.path)?;
    stands_alone(&held.path, cancelled)?;
    recycle(&held, bin, || {
        stands_alone(&held.path, cancelled)?;
        untracked(&held.path)?;
        may_go()?;
        check_cancelled(cancelled)
    })
}

/// The folder at `path`, held so that nothing else can pass for it, under the system's own
/// spelling: the shell takes no path as Git prints it.
fn folder(path: &Path) -> Result<Held, String> {
    let unread = |e: io::Error| format!("It could not be checked ({e}).");
    check_path(path).map_err(unread)?;
    let own = canonical(path).ok_or("It could not be checked.")?;
    if !own.is_dir() {
        return Err("It is not a folder.".into());
    }
    Held::open(&own).map_err(unread)
}

/// The checks of a build folder that are quick, and repeated right before the move.
pub(super) fn build_may_go(path: &Path, places: &Places, outputs: Option<&[PathBuf]>) -> Result<(), String> {
    if holds_home(path, places.home.as_deref()) {
        return Err("It is not a folder that may be removed.".into());
    }
    if !is_target(path) {
        return Err("It is no longer a cargo build folder.".into());
    }
    if let Some(why) = build_in_use(places, outputs, path) {
        return Err(why.to_owned());
    }
    match foreign_entry(path) {
        Ok(None) => Ok(()),
        Ok(Some(name)) => Err(format!("It holds \u{201c}{name}\u{201d}, which cargo did not make.")),
        Err(e) => Err(format!("It could not be read ({e}).")),
    }
}

fn former_may_go(repo: &Path, path: &Path, places: &Places) -> Result<(), String> {
    if holds_home(path, places.home.as_deref()) {
        return Err("It is not a folder that may be removed.".into());
    }
    let listed = listed_worktrees(repo).map_err(|e| format!("Git could not list the worktrees ({e})."))?;
    if !matches!(own_marker(path), Some(Marker::Loose { main: Some(main), .. }) if key(&main) == key(repo))
        || listed.iter().any(|l| key(&l.path) == key(path))
    {
        return Err("It is a worktree again.".into());
    }
    if Busy::new(&places.busy).holds(path) {
        return Err("A session or tab works in it.".into());
    }
    former_contents(path).map_err(|e| format!("It {e}."))
}

/// Git tracks nothing in `path`, or no folder around it is a repository.
fn untracked(path: &Path) -> Result<(), String> {
    let mut repository = false;
    for around in path.ancestors() {
        match std::fs::symlink_metadata(around.join(".git")) {
            Ok(_) => repository = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("It could not be checked ({e}).")),
        }
    }
    if !repository {
        return Ok(());
    }
    match git(path, &["ls-files", "-z", "--", "."]) {
        Ok(files) if files.is_empty() => Ok(()),
        Ok(_) => Err("Git tracks files in it.".into()),
        Err(e) => Err(format!("Git could not check it ({e}).")),
    }
}

/// Whether the link at `own` leads out of `root`, all three canonical. A drive mounted in a folder is
/// a link too, but it resolves to its own path.
fn leads_out(root: &Path, own: &Path, to: &Path) -> bool {
    to == own || !to.starts_with(root)
}

/// Nothing in `root` leads or belongs somewhere else, and nothing in it changed lately: no link
/// goes out of it, no drive is mounted in it, and no repository lies in it, with a checkout or
/// without. Git says nothing of a repository in an ignored folder, and its work may be nowhere else.
pub(super) fn stands_alone(root: &Path, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    let unread = |e: io::Error| format!("It could not be read whole ({e}).");
    let shown = |path: &Path| path.strip_prefix(root).unwrap_or(path).display().to_string();
    let real = std::fs::canonicalize(root).map_err(unread)?;
    let mut newest = std::fs::symlink_metadata(root).and_then(|meta| meta.modified()).map_err(unread)?;
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        check_cancelled(cancelled)?;
        for entry in std::fs::read_dir(&folder).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            let path = entry.path();
            let meta = entry.metadata().map_err(unread)?;
            newest = newest.max(meta.modified().map_err(unread)?);
            let named = |name: &str| path.file_name().is_some_and(|own| own.eq_ignore_ascii_case(name));
            // A repository without a checkout has these three in the folder itself.
            let bare = || named("HEAD") && folder.join("objects").is_dir() && folder.join("refs").is_dir();
            if named(".git") || bare() {
                return Err(format!("It holds a Git repository, \u{201c}{}\u{201d}.", shown(&folder)));
            }
            // Not every reparse point: a folder kept in a cloud drive is one, and has to be read.
            if meta.file_type().is_symlink() {
                let own = real.join(path.strip_prefix(root).unwrap_or(&path));
                match std::fs::canonicalize(&path) {
                    Ok(to) if !leads_out(&real, &own, &to) => {}
                    Ok(to) if to == own => {
                        return Err(format!("Another drive is mounted in it, at \u{201c}{}\u{201d}.", shown(&path)));
                    }
                    Ok(_) => return Err(format!("\u{201c}{}\u{201d} in it is a link to another place.", shown(&path))),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(unread(e)),
                }
            } else if meta.is_dir() {
                folders.push(path);
            }
        }
    }
    if in_future(newest) {
        return Err("Something in it has a date in the future, so Switch cannot tell when it changed.".into());
    }
    if rested(Some(newest)) { Ok(()) } else { Err("Something in it changed in the last 24 hours.".into()) }
}

/// Moves the folder after `last` looked once more at what may have changed during the checks. The
/// shell moves a folder whole or not at all: it refuses one in which a program works or has a file
/// open.
fn recycle(held: &Held, bin: &dyn Bin, last: impl Fn() -> Result<(), String>) -> Result<(), String> {
    held.recycle(bin, || {
        last()?;
        check_path(&held.path).map_err(|e| format!("It could not be checked ({e})."))
    })
}
