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

use crate::delete::{Bin, remove_for_good, size_of};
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
    /// The branch of the main worktree, which "merged" is measured against.
    pub base: Option<String>,
    /// Its commit is in `base`.
    pub merged: bool,
    /// Uncommitted changes and untracked files (ignored files aside).
    pub changes: usize,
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
        if self.gone {
            return None;
        }
        let mut work = Vec::new();
        if self.changes > 0 {
            work.push(plural(self.changes, "uncommitted change"));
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
}

/// A folder of cargo's build output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    pub path: PathBuf,
    /// The folder whose output it is (a session folder, a repository or a worktree), when known.
    pub project: Option<PathBuf>,
    pub size: u64,
    /// The drive it is on ([`drive_of`]).
    pub drive: PathBuf,
    /// A running session or an open tab works in it or in its project.
    pub busy: bool,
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
    found.present.extend(transcript_ids(config));
    let busy = Busy::new(&places.busy);
    let home = places.home.as_deref();

    // Each session folder's repository, and the folders that are no longer worktrees.
    let mut repos: BTreeSet<PathBuf> = BTreeSet::new();
    let mut loose: BTreeMap<PathBuf, Option<PathBuf>> = BTreeMap::new();
    let mut seen = HashSet::new();
    let folders: Vec<&PathBuf> = places.folders.iter().filter(|f| seen.insert(key(f))).collect();
    for folder in &folders {
        match marker(folder) {
            Some(Marker::Repo { main }) => _ = repos.insert(main),
            Some(Marker::Loose { tree, main }) if !holds_home(&tree, home) => {
                if let Some(main) = &main {
                    repos.insert(main.clone());
                }
                loose.insert(tree, main);
            }
            _ => {}
        }
    }
    let mut git_missing = false;
    let mut trees: Vec<PathBuf> = Vec::new();
    for main in &repos {
        match worktrees(main, &busy) {
            Ok(list) => {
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
        .map(|(path, repo)| Loose { busy: busy.holds(&path), size: size_of(&path), repo, path })
        .collect();

    // Build output: the named folders, the projects' own `target`, and the `target-dir` cargo is told.
    let mut builds: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for root in &places.build_roots {
        if is_target(root) {
            builds.push((root.clone(), None));
            continue;
        }
        for child in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let path = child.path();
            if is_target(&path) {
                builds.push((path, None));
            } else if is_target(&path.join("target")) {
                builds.push((path.join("target"), Some(path)));
            }
        }
    }
    let projects: Vec<PathBuf> =
        repos.iter().cloned().chain(trees).chain(folders.iter().map(|f| (*f).clone())).collect();
    for project in &projects {
        let target = project.join("target");
        if is_target(&target) {
            builds.push((target, Some(project.clone())));
        }
        if let Some(dir) = configured_target(project).filter(|d| is_target(d)) {
            builds.push((dir, Some(project.clone())));
        }
    }
    if let Some(home) = home
        && let Some(dir) = configured_target(home).filter(|d| is_target(d))
    {
        builds.push((dir, None));
    }
    if let Some(dir) = places.cargo_target_dir.as_ref().filter(|d| is_target(d)) {
        builds.push((dir.clone(), None));
    }
    let mut seen = HashSet::new();
    for (path, project) in builds {
        if !seen.insert(key(&path)) || holds_home(&path, home) {
            continue;
        }
        let busy = busy.holds(&path) || project.as_deref().is_some_and(|p| busy.holds(p));
        let drive = drive_of(&path);
        found.builds.push(Build { size: size_of(&path), drive, busy, project, path });
    }
    let mut drives: Vec<PathBuf> =
        found.builds.iter().map(|b| b.drive.clone()).chain(places.build_roots.iter().map(|r| drive_of(r))).collect();
    drives.sort();
    drives.dedup();
    found.drives = drives.into_iter().filter_map(|root| space(&root)).collect();

    let present = found.present.clone();
    match crate::compact::left_notes(roots, &|id| present.contains(id)) {
        Ok(notes) => found.notes = notes,
        Err(e) => found.problems.push(format!("Handover notes: {e}")),
    }
    found
}

/// The ids of every transcript in every account's `projects` folder, in lower case.
pub fn transcript_ids(config: &Config) -> HashSet<String> {
    let mut ids = HashSet::new();
    let mut seen = HashSet::new();
    for account in &config.accounts {
        let projects = account.cli_dir.join("projects");
        if !crate::sessions::first_visit(&mut seen, &projects) {
            continue;
        }
        for folder in std::fs::read_dir(&projects).into_iter().flatten().flatten() {
            for file in std::fs::read_dir(folder.path()).into_iter().flatten().flatten() {
                let name = file.file_name();
                if let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) {
                    ids.insert(id.to_ascii_lowercase());
                }
            }
        }
    }
    ids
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

/// What a folder's `.git` says.
#[derive(Debug, PartialEq, Eq)]
enum Marker {
    /// In a repository (its main worktree) or one of its linked worktrees.
    Repo { main: PathBuf },
    /// `tree` was a worktree; `main` is its repository's main worktree when that is still there.
    Loose { tree: PathBuf, main: Option<PathBuf> },
}

/// The marker of the nearest folder at or above `folder` that has a `.git`.
fn marker(folder: &Path) -> Option<Marker> {
    if !folder.is_dir() {
        return None;
    }
    folder.ancestors().find(|tree| std::fs::symlink_metadata(tree.join(".git")).is_ok()).and_then(own_marker)
}

/// The marker of `tree`'s own `.git`, when it has one.
fn own_marker(tree: &Path) -> Option<Marker> {
    let dot = tree.join(".git");
    let meta = std::fs::symlink_metadata(&dot).ok()?;
    let canonical = |p: &Path| canonical(p).unwrap_or_else(|| p.to_owned());
    if meta.is_dir() {
        return Some(Marker::Repo { main: canonical(tree) });
    }
    if !meta.is_file() {
        return None;
    }
    let text = String::from_utf8(crate::read_bounded(&dot, 4096).ok()?).ok()?;
    let gitdir = tree.join(text.trim().strip_prefix("gitdir:")?.trim());
    if gitdir.is_dir() {
        let common = match crate::read_bounded(&gitdir.join("commondir"), 4096) {
            Ok(bytes) => gitdir.join(String::from_utf8(bytes).ok()?.trim()),
            // A submodule's own git folder: its repository is itself.
            Err(_) => return Some(Marker::Repo { main: canonical(tree) }),
        };
        let main = common.parent().filter(|_| common.file_name().is_some_and(|n| n == ".git"))?;
        return Some(Marker::Repo { main: canonical(main) });
    }
    // `<main>/.git/worktrees/<name>`, gone.
    let common = gitdir.parent().filter(|p| p.file_name().is_some_and(|n| n == "worktrees")).and_then(Path::parent)?;
    let main =
        common.parent().filter(|_| common.file_name().is_some_and(|n| n == ".git") && common.is_dir()).map(canonical);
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
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let said = String::from_utf8_lossy(&out.stderr).trim().lines().last().unwrap_or("").to_owned();
        Err(io::Error::other(if said.is_empty() { format!("git ended with {}", out.status) } else { said }))
    }
}

/// One block of `git worktree list --porcelain`.
#[derive(Debug, Default, PartialEq, Eq)]
struct Listed {
    path: PathBuf,
    head: String,
    branch: Option<String>,
    locked: bool,
    prunable: bool,
}

fn parse_list(text: &str) -> Vec<Listed> {
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let mut l = Listed::default();
        for line in block.lines() {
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
        if !l.path.as_os_str().is_empty() {
            out.push(l);
        }
    }
    out
}

/// The linked worktrees of the repository whose main worktree is `main`, each read.
fn worktrees(main: &Path, busy: &Busy) -> io::Result<Vec<Worktree>> {
    let mut listed = parse_list(&git(main, &["worktree", "list", "--porcelain"])?).into_iter();
    let Some(first) = listed.next() else { return Ok(Vec::new()) };
    let base = first.branch.clone();
    Ok(listed.map(|l| read_worktree(&first.path, base.clone(), l, busy)).collect())
}

fn read_worktree(repo: &Path, base: Option<String>, l: Listed, busy: &Busy) -> Worktree {
    let gone = l.prunable || !l.path.is_dir();
    let mut w = Worktree {
        repo: repo.to_owned(),
        busy: !gone && busy.holds(&l.path),
        path: l.path,
        branch: l.branch,
        base,
        merged: false,
        changes: 0,
        unpushed: 0,
        locked: l.locked,
        gone,
        size: 0,
        error: None,
    };
    if gone {
        return w;
    }
    w.size = size_of(&w.path);
    if let Err(e) = read_state(&mut w, &l.head) {
        w.error = Some(e.to_string());
    }
    w
}

/// Changes, merged and unpushed, read again.
fn read_state(w: &mut Worktree, head: &str) -> io::Result<()> {
    w.changes = git(&w.path, &["status", "--porcelain"])?.lines().filter(|l| !l.trim().is_empty()).count();
    let head = if head.is_empty() { git(&w.path, &["rev-parse", "HEAD"])?.trim().to_owned() } else { head.to_owned() };
    w.merged = match &w.base {
        Some(base) => is_ancestor(&w.repo, &head, base)?,
        None => false,
    };
    let count = git(&w.repo, &["rev-list", "--count", &head, "--not", "--remotes"])?;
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

/// A folder of cargo's build output: its `CACHEDIR.TAG` says cargo made it.
pub fn is_target(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
        && crate::read_bounded(&dir.join("CACHEDIR.TAG"), 4096).is_ok_and(|bytes| {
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
pub fn remove_worktree(w: &Worktree, busy: &[PathBuf]) -> Result<(), String> {
    let busy = Busy::new(busy);
    let path = w.path.to_string_lossy().into_owned();
    let listed = parse_list(&git(&w.repo, &["worktree", "list", "--porcelain"]).map_err(|e| e.to_string())?);
    let base = listed.first().and_then(|l| l.branch.clone());
    let Some(l) = listed.into_iter().skip(1).find(|l| key(&l.path) == key(&w.path)) else {
        return Err("git no longer lists it".into());
    };
    let now = read_worktree(&w.repo, base, l, &busy);
    if let Some(why) = now.kept() {
        return Err(why);
    }
    git(&w.repo, &["worktree", "remove", &path]).map(|_| ()).map_err(|e| e.to_string())
}

/// Moves a folder that once was a worktree to the Recycle Bin (it may hold work git can no longer
/// tell of), after checking again that it is one and that nothing works in it.
pub fn remove_loose(l: &Loose, busy: &[PathBuf], bin: &dyn Bin) -> Result<(), String> {
    if !matches!(own_marker(&l.path), Some(Marker::Loose { .. })) {
        return Err("it is no longer a left-over worktree folder".into());
    }
    if Busy::new(busy).holds(&l.path) {
        return Err("a running session or an open tab works in it".into());
    }
    bin.check(&[&l.path]).map_err(|e| e.to_string())?;
    bin.recycle(&l.path).map_err(|e| e.to_string())?;
    match l.path.try_exists() {
        Ok(false) => Ok(()),
        _ => Err("it is still there".into()),
    }
}

/// Deletes cargo's build output for good (cargo builds it again), after checking again that it
/// is cargo's and that nothing works in it or its project.
pub fn remove_build(b: &Build, busy: &[PathBuf]) -> Result<(), String> {
    if !is_target(&b.path) {
        return Err("it no longer holds cargo's build output".into());
    }
    let busy = Busy::new(busy);
    if busy.holds(&b.path) || b.project.as_deref().is_some_and(|p| busy.holds(p)) {
        return Err("a running session or an open tab works in its project".into());
    }
    remove_for_good(&b.path).map_err(|e| e.to_string())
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
