//! Housekeeping: what is left behind, with sizes, and its removal (DESIGN.md "Housekeeping").
//!
//! [`scan`] only reads: the git worktrees of the session folders' repositories, folders that once
//! were worktrees and are no longer registered, cargo build output (in the folders the owner named,
//! the session folders' `target` folders and the `target-dir` cargo is told to use) with the free
//! space of each drive, and the kept handover notes whose sessions are gone. Nothing is removed
//! here except by the `remove_*` functions, each of which checks its item again first. The window
//! shows the list before anything is removed; a worktree with work in it is only listed.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::delete::{Bin, is_link, size_of};
use crate::{Config, Roots};

mod disk;
pub use disk::{Drive, drive_of, space};

/// Where to look.
#[derive(Clone, Debug, Default)]
pub struct Places {
    /// The session folders (each session's `cwd`), repeats allowed.
    pub folders: Vec<PathBuf>,
    /// Folders a running session or an open tab works in: nothing that holds one is removed.
    pub busy: Vec<PathBuf>,
    /// The folders the owner named for build output (Settings › Sessions): each one, and each
    /// folder directly in it, that holds cargo's output.
    pub build_roots: Vec<PathBuf>,
    /// `CARGO_TARGET_DIR` as this process sees it.
    pub cargo_target_dir: Option<PathBuf>,
    /// The home folder, for `~/.cargo/config.toml`; never itself listed.
    pub home: Option<PathBuf>,
}

impl Places {
    /// The folders this process would look in, from its environment, besides the given ones.
    pub fn with_environment(mut self, home: &Path) -> Self {
        self.cargo_target_dir = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).filter(|p| p.is_absolute());
        self.home = Some(home.to_owned());
        self
    }
}

/// A linked worktree of a repository (never the main one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    /// The repository's main worktree, where git is asked.
    pub repo: PathBuf,
    pub path: PathBuf,
    /// The branch it has checked out; `None` when detached.
    pub branch: Option<String>,
    /// The object Git listed for this checkout.
    pub head: String,
    /// The branch of the main worktree, which "merged" is measured against.
    pub base: Option<String>,
    /// Its commit is in `base`.
    pub merged: bool,
    /// Uncommitted changes and untracked files (ignored files aside).
    pub changes: usize,
    /// Ignored files other than cargo's own `target/`.
    pub ignored: usize,
    /// Commits of its own that no remote branch has.
    pub unpushed: usize,
    pub locked: bool,
    /// The folder is gone; git still lists it.
    pub gone: bool,
    pub size: u64,
    /// A running session or an open tab works in it.
    pub busy: bool,
    /// Its state could not be read (git's words).
    pub error: Option<String>,
}

impl Worktree {
    /// Why it is only listed, never removed: work in it, a lock, or it is in use. `None` when
    /// `git worktree remove` may take it.
    pub fn kept(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(format!("Its state could not be read: {e}"));
        }
        if self.busy {
            return Some("A running session or an open tab works in it".into());
        }
        if self.locked {
            return Some("Locked in git".into());
        }
        let mut work = Vec::new();
        if self.changes > 0 {
            work.push(plural(self.changes, "uncommitted change"));
        }
        if self.ignored > 0 {
            work.push(plural(self.ignored, "ignored file"));
        }
        if !self.merged && self.unpushed > 0 {
            work.push(format!("{} not pushed or merged", plural(self.unpushed, "commit")));
        }
        (!work.is_empty()).then(|| work.join(", "))
    }
}

/// A folder that once was a worktree: its `.git` file names a worktree record git no longer has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loose {
    pub path: PathBuf,
    /// The repository it belonged to, when that is still there.
    pub repo: Option<PathBuf>,
    pub size: u64,
    pub busy: bool,
    pub error: Option<String>,
}

/// A folder of cargo's build output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    pub path: PathBuf,
    /// Projects whose output can be written here.
    pub projects: Vec<PathBuf>,
    pub size: u64,
    /// The drive it is on ([`drive_of`]).
    pub drive: PathBuf,
    /// A running session or an open tab works in it or in its project.
    pub busy: bool,
    pub error: Option<String>,
}

/// What [`scan`] found.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub worktrees: Vec<Worktree>,
    pub loose: Vec<Loose>,
    pub builds: Vec<Build>,
    /// The drives of the build output and of the named build folders, with their free space.
    pub drives: Vec<Drive>,
    pub notes: Vec<crate::compact::LeftNote>,
    /// The session ids with a transcript (lower case): the ones the window knows and the ones on disk.
    pub present: HashSet<String>,
    /// True when every account's `projects` folder was read without error.
    pub transcripts_complete: bool,
    /// What could not be looked at, in words.
    pub problems: Vec<String>,
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

/// Looks. `known` are the session ids the window lists (any case). Never fails: what could not
/// be read is said in [`Found::problems`].
pub fn scan(places: &Places, roots: &Roots, config: &Config, known: &HashSet<String>) -> Found {
    let mut found = Found { present: known.iter().map(|id| id.to_ascii_lowercase()).collect(), ..Found::default() };
    match transcript_ids(config) {
        Ok(ids) => {
            found.present.extend(ids);
            found.transcripts_complete = true;
        }
        Err(e) => found.problems.push(format!("Could not read all accounts' transcripts: {e}")),
    }
    let busy = Busy::new(&places.busy);
    let home = places.home.as_deref();

    // Each session folder's repository (reusing `grouping::project`), and folders that are no longer worktrees.
    let mut repos: BTreeSet<PathBuf> = BTreeSet::new();
    let mut loose: BTreeMap<PathBuf, Option<PathBuf>> = BTreeMap::new();
    let mut seen = HashSet::new();
    let folders: Vec<&PathBuf> = places.folders.iter().filter(|f| seen.insert(key(f))).collect();
    for folder in &folders {
        if let Some(Marker::Loose { tree, main }) = loose_marker(folder) {
            if !holds_home(&tree, home) {
                if let Some(main) = &main {
                    repos.insert(main.clone());
                }
                loose.insert(tree, main);
            }
            continue;
        }
        let proj = crate::grouping::project(folder);
        if std::fs::symlink_metadata(proj.root.join(".git")).is_ok() {
            repos.insert(canonical(&proj.root).unwrap_or(proj.root));
        }
    }
    let mut git_missing = false;
    let mut trees: Vec<PathBuf> = Vec::new();
    let mut confirmed_repos: HashSet<String> = HashSet::new();
    let mut registered_trees: HashSet<String> = HashSet::new();
    for main in &repos {
        match worktrees(main, &busy) {
            Ok(list) => {
                confirmed_repos.insert(key(main));
                registered_trees.insert(key(main));
                for w in &list {
                    registered_trees.insert(key(&w.path));
                }
                trees.extend(list.iter().filter(|w| !w.gone).map(|w| w.path.clone()));
                // Where worktrees are kept: beside the linked ones, and Claude Code's own folder.
                let mut parents: Vec<PathBuf> =
                    list.iter().filter_map(|w| w.path.parent().map(Path::to_owned)).collect();
                parents.push(main.join(".claude").join("worktrees"));
                parents.sort();
                parents.dedup();
                for parent in parents {
                    for child in std::fs::read_dir(&parent).into_iter().flatten().flatten() {
                        let tree = child.path();
                        if let Some(Marker::Loose { tree, main: Some(of) }) = own_marker(&tree)
                            && key(&of) == key(main)
                            && !holds_home(&tree, home)
                        {
                            loose.insert(tree, Some(of));
                        }
                    }
                }
                found.worktrees.extend(list);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => git_missing = true,
            Err(e) => found.problems.push(format!("{}: {e}", main.display())),
        }
    }
    if git_missing {
        found.problems.push("Git was not found, so worktrees are not listed.".into());
    }
    found.loose = loose
        .into_iter()
        .filter(|(path, repo)| {
            repo.as_deref().is_some_and(|r| confirmed_repos.contains(&key(r))) && !registered_trees.contains(&key(path))
        })
        .map(|(path, repo)| Loose {
            busy: busy.holds(&path),
            size: size_of(&path),
            error: check_loose_contents(&path).err().map(|e| e.to_string()),
            repo,
            path,
        })
        .collect();

    // Build output: the named folders, the projects' own `target`, and the `target-dir` cargo is told.
    let mut builds: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for root in &places.build_roots {
        if std::fs::symlink_metadata(root).is_ok_and(|m| is_link(&m)) {
            continue;
        }
        if is_target(root) {
            builds.push((normalize_lexical(root), None));
            continue;
        }
        for child in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let path = child.path();
            if is_target(&path) {
                builds.push((normalize_lexical(&path), None));
            } else if !std::fs::symlink_metadata(&path).is_ok_and(|m| is_link(&m)) && is_target(&path.join("target")) {
                builds.push((normalize_lexical(&path.join("target")), Some(path)));
            }
        }
    }
    let projects: Vec<PathBuf> =
        repos.iter().cloned().chain(trees).chain(folders.iter().map(|f| (*f).clone())).collect();
    for project in &projects {
        let target = project.join("target");
        if is_target(&target) {
            builds.push((normalize_lexical(&target), Some(project.clone())));
        }
        if let Some(dir) = configured_target(project).filter(|d| is_target(d)) {
            builds.push((normalize_lexical(&dir), Some(project.clone())));
        }
    }
    if let Some(home) = home
        && let Some(dir) = configured_target(home).filter(|d| is_target(d))
    {
        builds.extend(projects.iter().cloned().map(|p| (normalize_lexical(&dir), Some(p))));
        builds.push((normalize_lexical(&dir), None));
    }
    if let Some(dir) = places.cargo_target_dir.as_ref().filter(|d| is_target(d)) {
        builds.extend(projects.iter().cloned().map(|p| (normalize_lexical(dir), Some(p))));
        builds.push((normalize_lexical(dir), None));
    }
    let mut seen = BTreeMap::new();
    for (path, project) in builds {
        if holds_home(&path, home) {
            continue;
        }
        let id = key(&path);
        if let Some(&index) = seen.get(&id) {
            let build: &mut Build = &mut found.builds[index];
            if let Some(project) = project.filter(|p| !build.projects.contains(p)) {
                build.busy |= busy.holds(&project);
                build.projects.push(project);
            }
            continue;
        }
        seen.insert(id, found.builds.len());
        let busy = busy.holds(&path) || project.as_deref().is_some_and(|p| busy.holds(p));
        let drive = drive_of(&path);
        let (size, error) = match build_size(&path) {
            Ok(size) => (size, None),
            Err(e) => (0, Some(e.to_string())),
        };
        found.builds.push(Build { size, drive, busy, projects: project.into_iter().collect(), path, error });
    }
    let mut drives: Vec<PathBuf> =
        found.builds.iter().map(|b| b.drive.clone()).chain(places.build_roots.iter().map(|r| drive_of(r))).collect();
    drives.sort();
    drives.dedup();
    found.drives = drives.into_iter().filter_map(|root| space(&root)).collect();

    if found.transcripts_complete {
        let present = found.present.clone();
        match crate::compact::left_notes(roots, &|id| present.contains(id)) {
            Ok(notes) => found.notes = notes,
            Err(e) => found.problems.push(format!("Handover notes: {e}")),
        }
    }
    found
}

/// The ids of every transcript in every account's `projects` folder, in lower case.
/// Returns an error if any account's `projects` folder (or a project subfolder) exists but cannot be read.
pub fn transcript_ids(config: &Config) -> io::Result<HashSet<String>> {
    let mut ids = HashSet::new();
    let mut seen = HashSet::new();
    for account in &config.accounts {
        let projects = account.cli_dir.join("projects");
        match std::fs::canonicalize(&projects) {
            Ok(path) => {
                if !seen.insert(path) {
                    continue;
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(&projects).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
        let entries = match std::fs::read_dir(&projects) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for folder in entries {
            let folder = folder?;
            if !folder.file_type()?.is_dir() {
                continue;
            }
            let files = std::fs::read_dir(folder.path())?;
            for file in files {
                let file = file?;
                let name = file.file_name();
                if let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) {
                    ids.insert(id.to_ascii_lowercase());
                }
            }
        }
    }
    Ok(ids)
}

/// Folders compared as the same folder: canonical where possible, in any case on Windows.
fn key(path: &Path) -> String {
    let path = canonical_as_far_as_it_goes(path);
    let text = path.to_string_lossy().into_owned();
    if cfg!(windows) { text.replace('/', "\\").to_lowercase() } else { text }
}

/// `path` canonical: a folder that is not there yet keeps its own name under its nearest
/// canonical parent, so it compares with the same folder written through a link (macOS's `/var`
/// is `/private/var`).
fn canonical_as_far_as_it_goes(path: &Path) -> PathBuf {
    for parent in path.ancestors() {
        if let Some(canonical) = canonical(parent) {
            return match path.strip_prefix(parent) {
                Ok(rest) if !rest.as_os_str().is_empty() => canonical.join(rest),
                _ => canonical,
            };
        }
    }
    path.to_owned()
}

/// `path` canonical, without the verbatim prefix Windows gives a drive path (`\\?\C:\...`): git
/// cannot take that form as a path, and it does not compare with the paths git prints.
fn canonical(path: &Path) -> Option<PathBuf> {
    let path = std::fs::canonicalize(path).ok()?;
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => Some(PathBuf::from(rest)),
        _ => Some(path),
    }
}

/// Whether `outer` is `inner` or holds it.
fn within(inner: &Path, outer: &Path) -> bool {
    let (inner, outer) = (key(inner), key(outer));
    let sep = std::path::MAIN_SEPARATOR;
    inner == outer || inner.starts_with(&format!("{}{sep}", outer.trim_end_matches(sep)))
}

/// Never list the home folder or a folder that holds it.
fn holds_home(path: &Path, home: Option<&Path>) -> bool {
    home.is_some_and(|home| within(home, path)) || path.parent().is_none()
}

struct Busy(Vec<PathBuf>);

impl Busy {
    fn new(folders: &[PathBuf]) -> Self {
        Self(folders.to_vec())
    }

    /// A busy folder is `path` or inside it.
    fn holds(&self, path: &Path) -> bool {
        self.0.iter().any(|b| within(b, path))
    }
}

/// What a folder's `.git` says when it is a left-over worktree folder.
#[derive(Debug, PartialEq, Eq)]
enum Marker {
    /// `tree` was a worktree; `main` is its repository's main worktree when that is still there.
    Loose { tree: PathBuf, main: Option<PathBuf> },
}

/// The loose-worktree marker of the nearest folder at or above `folder` that has a `.git`.
fn loose_marker(folder: &Path) -> Option<Marker> {
    if !folder.is_dir() {
        return None;
    }
    folder.ancestors().find(|tree| std::fs::symlink_metadata(tree.join(".git")).is_ok()).and_then(own_marker)
}

/// `Some(Marker::Loose { .. })` when `tree`'s own `.git` is a file pointing to a
/// `<main>/.git/worktrees/<name>` record that is confirmed missing (`NotFound`).
/// Any other error reading `gitdir` (e.g. transiently unreadable) returns `None`.
fn own_marker(tree: &Path) -> Option<Marker> {
    let dot = tree.join(".git");
    let meta = std::fs::symlink_metadata(&dot).ok()?;
    if !meta.is_file() || is_link(&meta) {
        return None;
    }
    let text = String::from_utf8(crate::read_bounded(&dot, 4096).ok()?).ok()?;
    let gitdir = tree.join(text.trim().strip_prefix("gitdir:")?.trim());
    match std::fs::symlink_metadata(&gitdir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return None,
    }
    // `<main>/.git/worktrees/<name>`, confirmed missing.
    let canonical = |p: &Path| canonical(p).unwrap_or_else(|| p.to_owned());
    let common = gitdir.parent().filter(|p| p.file_name().is_some_and(|n| n == "worktrees")).and_then(Path::parent)?;
    let main = common
        .parent()
        .filter(|_| common.file_name().is_some_and(|n| n == ".git") && check_path(common).is_ok() && common.is_dir())
        .map(canonical);
    Some(Marker::Loose { tree: tree.to_owned(), main })
}

/// Git in `dir`, never asking anything and taking no optional locks. Its output, or its error
/// message; `NotFound` when there is no git.
fn git(dir: &Path, args: &[&str]) -> io::Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    command.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0").stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = command.output()?;
    if out.status.success() && out.stderr.is_empty() {
        String::from_utf8(out.stdout).map_err(io::Error::other)
    } else {
        let said = String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("").to_owned();
        Err(io::Error::other(if said.is_empty() { format!("git ended with {}", out.status) } else { said }))
    }
}

/// One block of `git worktree list --porcelain -z`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Listed {
    path: PathBuf,
    head: String,
    branch: Option<String>,
    locked: bool,
    prunable: bool,
}

fn parse_list(text: &str) -> io::Result<Vec<Listed>> {
    let text = text.strip_suffix("\0\0").ok_or_else(|| io::Error::other("invalid git worktree list"))?;
    let mut out = Vec::new();
    for block in text.split("\0\0") {
        let mut l = Listed::default();
        for line in block.split('\0') {
            let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
            match word {
                "worktree" => l.path = PathBuf::from(rest),
                "HEAD" => l.head = rest.to_owned(),
                "branch" => l.branch = Some(rest.strip_prefix("refs/heads/").unwrap_or(rest).to_owned()),
                "locked" => l.locked = true,
                "prunable" => l.prunable = true,
                _ => {}
            }
        }
        if !l.path.is_absolute() {
            return Err(io::Error::other("invalid path in git worktree list"));
        }
        out.push(l);
    }
    Ok(out)
}

fn listed_worktrees(repo: &Path) -> io::Result<Vec<Listed>> {
    let listed = parse_list(&git(repo, &["worktree", "list", "--porcelain", "-z"])?)?;
    if listed.first().is_none_or(|main| key(&main.path) != key(repo)) {
        return Err(io::Error::other("git listed a different main worktree"));
    }
    Ok(listed)
}

/// The linked worktrees of the repository whose main worktree is `main`, each read.
fn worktrees(main: &Path, busy: &Busy) -> io::Result<Vec<Worktree>> {
    let mut listed = listed_worktrees(main)?.into_iter();
    let Some(first) = listed.next() else { return Ok(Vec::new()) };
    let base = first.branch.clone();
    Ok(listed
        .map(|l| {
            let mut worktree = read_worktree(&first.path, base.clone(), l, busy);
            if !worktree.gone && check_path(&worktree.path).is_ok() {
                worktree.size = size_of(&worktree.path);
            }
            worktree
        })
        .collect())
}

fn read_worktree(repo: &Path, base: Option<String>, l: Listed, busy: &Busy) -> Worktree {
    let gone = std::fs::symlink_metadata(&l.path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    let mut w = Worktree {
        repo: repo.to_owned(),
        busy: !gone && busy.holds(&l.path),
        path: l.path,
        branch: l.branch,
        head: l.head,
        base,
        merged: false,
        changes: 0,
        ignored: 0,
        unpushed: 0,
        locked: l.locked,
        gone,
        size: 0,
        error: (l.prunable && !gone).then(|| "Git marks this existing folder as prunable".into()),
    };
    if w.error.is_some() {
        return w;
    }
    let state = if gone { read_commit_state(&mut w) } else { read_state(&mut w) };
    if let Err(e) = state {
        w.error = Some(e.to_string());
    }
    w
}

/// Changes, ignored files, merged and unpushed, read again.
fn read_state(w: &mut Worktree) -> io::Result<()> {
    check_path(&w.path.join(".git"))?;
    if key(&crate::grouping::project(&w.path).root) != key(&w.repo) {
        return Err(io::Error::other("the folder no longer belongs to the listed repository"));
    }
    let tracked = git(&w.path, &["ls-files", "-v", "-z"])?;
    if tracked.split_terminator('\0').any(|entry| !entry.starts_with("H ")) {
        return Err(io::Error::other("git is skipping files or has unmerged entries"));
    }
    let status = git(
        &w.path,
        &[
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain",
            "--ignored=matching",
            "--untracked-files=all",
            "--ignore-submodules=none",
            "-z",
        ],
    )?;
    let mut entries = status.split('\0');
    let (mut changes, mut ignored) = (0usize, 0usize);
    while let Some(entry) = entries.next() {
        if entry.is_empty() && entries.clone().next().is_none() {
            break;
        }
        let (code, rel) = entry
            .get(..2)
            .zip(entry.get(3..))
            .filter(|_| entry.as_bytes().get(2) == Some(&b' '))
            .ok_or_else(|| io::Error::other("invalid git status"))?;
        if code == "!!" {
            let trimmed = rel.trim_end_matches('/');
            let target = w.path.join("target");
            let is_own_target = trimmed == "target" && is_target(&target) && build_size(&target).is_ok();
            if !is_own_target {
                ignored += 1;
            }
        } else {
            changes += 1;
            if code.starts_with('R') || code.starts_with('C') || code.ends_with('R') || code.ends_with('C') {
                entries.next().ok_or_else(|| io::Error::other("incomplete git status"))?;
            }
        }
    }
    w.changes = changes;
    w.ignored = ignored;
    let head = git(&w.path, &["rev-parse", "HEAD"])?;
    let head = head.trim();
    if head != w.head {
        return Err(io::Error::other("the checkout changed while Git was reading it"));
    }
    read_commit_state(w)
}

fn read_commit_state(w: &mut Worktree) -> io::Result<()> {
    let head = w.head.as_str();
    if head.is_empty() {
        return Err(io::Error::other("Git did not report the checkout's commit"));
    }
    w.merged = match &w.base {
        Some(base) => is_ancestor(&w.repo, head, base)?,
        None => false,
    };
    let count = git(&w.repo, &["rev-list", "--count", head, "--not", "--remotes"])?;
    w.unpushed = count.trim().parse().map_err(|_| io::Error::other("git gave no count"))?;
    Ok(())
}

fn is_ancestor(repo: &Path, head: &str, base: &str) -> io::Result<bool> {
    let base = format!("refs/heads/{base}");
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(["merge-base", "--is-ancestor", head, &base]);
    command.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0").stdin(std::process::Stdio::null());
    command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match command.status()?.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(io::Error::other(format!("{base} could not be compared"))),
    }
}

/// Normalizes `.` and `..` lexically without following symlinks on disk.
fn normalize_lexical(path: &Path) -> PathBuf {
    // Keep an unsafe or unreadable spelling so it can only be listed.
    if has_link_component(path).unwrap_or(true) {
        return path.to_owned();
    }
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// True when `path` itself or a component traversed to reach it is a symlink or junction.
fn has_link_component(path: &Path) -> io::Result<bool> {
    use std::path::Component;
    if !path.is_absolute() {
        return Err(io::Error::other("the path is not absolute"));
    }
    let mut cur = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => cur.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !cur.pop() {
                    return Err(io::Error::other("the path leaves its root"));
                }
            }
            Component::Normal(part) => {
                cur.push(part);
                let meta = std::fs::symlink_metadata(&cur)?;
                if is_link(&meta) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Check the approved spelling, including components that a later `..` would cancel.
pub fn check_path(path: &Path) -> io::Result<()> {
    if has_link_component(path)? {
        return Err(io::Error::other("the path is or goes through a link"));
    }
    Ok(())
}

fn check_loose_contents(path: &Path) -> io::Result<()> {
    check_path(path)?;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        #[cfg(windows)]
        if entry.path().as_os_str().to_string_lossy().encode_utf16().count() >= crate::delete::TOO_LONG {
            return Err(io::Error::other("a path inside it is too long for the Recycle Bin"));
        }
        if entry.file_name() != ".git" {
            return Err(io::Error::other("the former worktree still has files Git can no longer verify"));
        }
        check_path(&entry.path())?;
    }
    Ok(())
}

/// Reads the whole cache without following links. A cache tag does not authorize removing a
/// repository or arbitrary files alongside Cargo's output.
fn build_size(path: &Path) -> io::Result<u64> {
    check_path(path)?;
    let mut dirs = vec![path.to_owned()];
    let mut size = 0u64;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let child = entry.path();
            let name = entry.file_name();
            let meta = std::fs::symlink_metadata(&child)?;
            if name.eq_ignore_ascii_case(".git") {
                return Err(io::Error::other("the build folder contains a Git repository"));
            }
            if is_link(&meta) {
                size = size.saturating_add(meta.len());
                continue;
            }
            if dir == path {
                let name = name.to_str().ok_or_else(|| io::Error::other("an unreadable name in the build folder"))?;
                let cargo_entry = if meta.is_dir() {
                    matches!(name, "debug" | "release" | "doc" | "tmp")
                        || child.join(".fingerprint").is_dir()
                        || child.join("debug").join(".fingerprint").is_dir()
                        || child.join("release").join(".fingerprint").is_dir()
                } else {
                    meta.is_file()
                        && matches!(
                            name,
                            "CACHEDIR.TAG"
                                | ".rustc_info.json"
                                | ".future-incompat-report.json"
                                | ".rustdoc_fingerprint.json"
                                | ".cargo-lock"
                        )
                };
                if !cargo_entry {
                    return Err(io::Error::other(format!("unrecognized content in the build folder: {name}")));
                }
            }
            if meta.is_dir() {
                dirs.push(child);
            } else if meta.is_file() {
                size = size.saturating_add(meta.len());
            } else {
                return Err(io::Error::other("the build folder contains a special file"));
            }
        }
    }
    Ok(size)
}

/// A folder of cargo's build output: its `CACHEDIR.TAG` says cargo made it (and `dir` itself is
/// not a symlink or junction).
pub fn is_target(dir: &Path) -> bool {
    let tag_path = dir.join("CACHEDIR.TAG");
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && !is_link(&m))
        && std::fs::symlink_metadata(&tag_path).is_ok_and(|m| m.is_file() && !is_link(&m))
        && crate::read_bounded(&tag_path, 4096).is_ok_and(|bytes| {
            let tag = String::from_utf8_lossy(&bytes);
            tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55") && tag.contains("cargo")
        })
}

/// `build.target-dir` from `<folder>/.cargo/config.toml` (or `config`), relative to `folder`.
fn configured_target(folder: &Path) -> Option<PathBuf> {
    ["config.toml", "config"].iter().find_map(|name| {
        let bytes = crate::read_bounded(&folder.join(".cargo").join(name), 256 * 1024).ok()?;
        target_dir_in(&String::from_utf8_lossy(&bytes)).map(|dir| folder.join(dir))
    })
}

/// The `target-dir` of a cargo config's `[build]` table (or a dotted `build.target-dir` key).
fn target_dir_in(text: &str) -> Option<String> {
    let mut table = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[') {
            table = name.trim_end_matches(']').trim().to_owned();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim();
        if (table == "build" && k == "target-dir") || (table.is_empty() && k == "build.target-dir") {
            let v = v.trim();
            let quote = v.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let inner = &v[1..];
            let end = inner.find(quote)?;
            let value = &inner[..end];
            return Some(if quote == '"' { value.replace("\\\\", "\\") } else { value.to_owned() });
        }
    }
    None
}

/// Removes a clean worktree with `git worktree remove` (never forced), after reading it again:
/// work found in it, a lock or a session in it refuse.
pub fn remove_worktree(w: &Worktree, busy: impl FnOnce() -> Result<Vec<PathBuf>, String>) -> Result<(), String> {
    let path = w.path.to_str().ok_or("the worktree path is not UTF-8")?;
    check_path(&w.repo.join(".git")).map_err(|e| e.to_string())?;
    let listed = listed_worktrees(&w.repo).map_err(|e| e.to_string())?;
    let base = listed.first().and_then(|l| l.branch.clone());
    let Some(l) = listed.into_iter().skip(1).find(|l| l.path == w.path) else {
        return Err("git no longer lists it".into());
    };
    if l.branch != w.branch || l.head != w.head {
        return Err("its checkout changed since it was listed".into());
    }
    if w.gone {
        if Busy::new(&busy()?).holds(&w.path) || l.locked {
            return Err("the worktree is busy or locked".into());
        }
        check_path(w.path.parent().ok_or("the path has no parent")?).map_err(|e| e.to_string())?;
        if !l.prunable || !std::fs::symlink_metadata(&w.path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return Err("the worktree is no longer confirmed gone".into());
        }
        let now = read_worktree(&w.repo, base, l, &Busy::new(&[]));
        if let Some(why) = now.kept() {
            return Err(why);
        }
        if !now.gone || !std::fs::symlink_metadata(&w.path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return Err("the worktree folder reappeared".into());
        }
        // Git can forget a missing worktree. The non-forced remove also refuses a dirty one.
        return git(&w.repo, &["worktree", "remove", "--", path]).map(|_| ()).map_err(|e| e.to_string());
    }
    check_path(&w.path.join(".git")).map_err(|e| e.to_string())?;
    let mut now = read_worktree(&w.repo, base, l, &Busy::new(&[]));
    now.busy = Busy::new(&busy()?).holds(&w.path);
    if let Some(why) = now.kept() {
        return Err(why);
    }
    if now.gone {
        return Err("its folder disappeared since it was listed".into());
    }
    check_path(&w.path.join(".git")).map_err(|e| e.to_string())?;
    git(&w.repo, &["worktree", "remove", "--", path]).map(|_| ()).map_err(|e| e.to_string())
}

/// Recycles an empty former worktree after Git confirms it is unregistered.
pub fn remove_loose(
    l: &Loose,
    busy: impl FnOnce() -> Result<Vec<PathBuf>, String>,
    bin: &dyn Bin,
) -> Result<(), String> {
    check_loose_contents(&l.path).map_err(|e| e.to_string())?;
    let Some(Marker::Loose { main: Some(repo), .. }) = own_marker(&l.path) else {
        return Err("it is no longer a left-over worktree folder".into());
    };
    if l.repo.as_ref() != Some(&repo) {
        return Err("its repository changed since it was listed".into());
    }
    bin.check(&[&l.path]).map_err(|e| e.to_string())?;
    check_path(&repo.join(".git")).map_err(|e| e.to_string())?;
    let listed = listed_worktrees(&repo).map_err(|e| format!("git could not confirm it is unregistered: {e}"))?;
    if listed.iter().any(|w| key(&w.path) == key(&l.path)) {
        return Err("git still lists it as a worktree".into());
    }
    if Busy::new(&busy()?).holds(&l.path) {
        return Err("a running session or an open tab works in it".into());
    }
    check_loose_contents(&l.path).map_err(|e| e.to_string())?;
    if !matches!(own_marker(&l.path), Some(Marker::Loose { main: Some(current), .. }) if current == repo) {
        return Err("its worktree marker changed during removal checks".into());
    }
    bin.recycle_only(&l.path).map_err(|e| e.to_string())?;
    match l.path.try_exists() {
        Ok(false) => Ok(()),
        _ => Err("it is still there".into()),
    }
}

/// Deletes cargo's build output for good (cargo builds it again), after checking again that it
/// is cargo's, that no component of its path is a symlink or junction, and that nothing works in
/// it or its project. Deletes with a walker that never follows links.
pub fn remove_build(b: &Build, busy: impl FnOnce() -> Result<Vec<PathBuf>, String>) -> Result<(), String> {
    check_path(&b.path).map_err(|e| e.to_string())?;
    if !is_target(&b.path) {
        return Err("it no longer holds cargo's build output".into());
    }
    build_size(&b.path).map_err(|e| e.to_string())?;
    let busy = Busy::new(&busy()?);
    if busy.holds(&b.path) || b.projects.iter().any(|p| busy.holds(p)) {
        return Err("a running session or an open tab works in its project".into());
    }
    // The standard library walks directories without following links, using handle-relative
    // traversal on Windows and Unix to avoid following a link swapped in during the walk.
    check_path(&b.path).map_err(|e| e.to_string())?;
    std::fs::remove_dir_all(&b.path).map_err(|e| e.to_string())
}

/// "1.4 GB", "820 MB", "12 KB", "0 bytes".
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return if bytes == 1 { "1 byte".into() } else { format!("{bytes} bytes") };
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 { format!("{value:.1} {}", UNITS[unit]) } else { format!("{value:.0} {}", UNITS[unit]) }
}

#[cfg(test)]
#[path = "housekeeping/tests.rs"]
mod tests;
