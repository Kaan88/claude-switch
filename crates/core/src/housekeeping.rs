//! Housekeeping: a read-only inventory of what is left behind, with sizes (DESIGN.md "Housekeeping").
//!
//! [`scan`] only reads: the git worktrees of the session folders' repositories, folders that once
//! were worktrees and are no longer registered, cargo build output (in the folders the owner named,
//! the session folders' `target` folders and the `target-dir` cargo is told to use) with the free
//! space of each drive, and saved handover notes. [`remove`] moves what the user chose of it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::delete::{is_link, size_of};
use crate::{Config, Roots};

mod disk;
pub mod remove;
mod report;
mod timed;
mod worktree_add;
pub use disk::{Drive, drive_of, space};
pub use report::{
    Group, GroupKind, ItemAction, OrphanMark, Report, ReportItem, SMALL_GROUP_BYTES, Safety, powershell_path, report,
    shell_path,
};
pub use worktree_add::{CreatedWorktree, add_worktree, check_worktree_name, folder_in_worktree, undo_worktree};

/// Where to look.
#[derive(Clone, Debug, Default)]
pub struct Places {
    /// Sessions (lower case) that run or are open, and those they were handed over from.
    pub active: HashSet<String>,
    /// The session folders (each session's `cwd`), repeats allowed.
    pub folders: Vec<PathBuf>,
    /// Folders a running session or an open tab works in.
    pub busy: Vec<PathBuf>,
    /// The folders the owner named for build output (Settings › Sessions): each one, and each
    /// folder directly in it, that holds cargo's output.
    pub build_roots: Vec<PathBuf>,
    /// The target directory override from Cargo's environment, relative to each invocation folder.
    pub cargo_target_dir: Option<PathBuf>,
    /// The build directory override from Cargo's environment, likewise.
    pub cargo_build_dir: Option<PathBuf>,
    /// The headless program's own folder, where a running agent's lock lies.
    pub headless: Option<PathBuf>,
    /// The `CARGO_HOME` override, relative to each invocation folder if it isn't absolute.
    pub cargo_home: Option<PathBuf>,
    /// Optional boundary for ancestor config discovery in isolated inventories.
    pub cargo_config_root: Option<PathBuf>,
    /// The home folder, for the default Cargo home and to exclude the profile from inventory.
    pub home: Option<PathBuf>,
}

impl Places {
    /// The folders this process would look in, from its environment, besides the given ones.
    pub fn with_environment(mut self, home: &Path) -> Self {
        self.cargo_target_dir = environment_target(|key| std::env::var_os(key));
        self.cargo_build_dir = std::env::var_os("CARGO_BUILD_BUILD_DIR").map(PathBuf::from);
        self.headless = crate::native_lock::headless_folder();
        self.cargo_home = std::env::var_os("CARGO_HOME").filter(|path| !path.is_empty()).map(PathBuf::from);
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
    /// Whether its commit is in `base` or in the remote branch `base` follows, as last fetched,
    /// when those and their history are known.
    pub merged: Option<bool>,
    /// The branch that holds its commit (`origin/main`), or all it was looked for in.
    pub compared: Vec<String>,
    /// Commits of its own that no remote branch has.
    pub unpushed: usize,
    pub locked: bool,
    pub prunable: bool,
    /// The folder is gone; git still lists it.
    pub gone: bool,
    pub size: u64,
    /// A running session or an open tab works in it.
    pub busy: bool,
    /// A failure to read commit history.
    pub history_error: Option<String>,
    pub head: String,
    /// The inventory worker alone prepares the exact choice shown for confirmation.
    pub removal: Option<Result<remove::Removal, String>>,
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Build {
    /// Why it stays, in one sentence, when something speaks against removing it.
    pub kept: Option<String>,
    pub path: PathBuf,
    pub size: u64,
    /// The drive it is on ([`drive_of`]).
    pub drive: PathBuf,
}

/// What [`scan`] found.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub worktrees: Vec<Worktree>,
    pub loose: Vec<Loose>,
    pub builds: Vec<Build>,
    /// Folders whose configured build output was not resolved because their Cargo config uses includes.
    pub builds_using_includes: BTreeSet<PathBuf>,
    /// Why each folder's default target search was skipped.
    pub unchecked_default_builds: BTreeMap<PathBuf, String>,
    /// The drives of the build output and of the named build folders, with their free space.
    pub drives: Vec<Drive>,
    pub notes: Vec<crate::compact::HandoverNote>,
    /// Notes that are too new, or whose session runs, is open or went on in one that is.
    pub notes_in_use: HashSet<PathBuf>,
    /// The session ids with a transcript (lower case): the ones the window knows and the ones on disk.
    pub present: HashSet<String>,
    /// True when every account's `projects` folder was read without error.
    pub transcripts_complete: bool,
    /// Marks of these sessions cannot be classified because a hidden transcript is unreadable.
    pub uncertain_transcripts: HashSet<String>,
    /// What could not be looked at, in words.
    pub problems: Vec<String>,
}

/// Looks. `known` are the session ids the window lists (any case). Never fails: what could not
/// be read is said in [`Found::problems`].
pub fn scan(places: &Places, roots: &Roots, config: &Config, known: &HashSet<String>) -> Found {
    let mut found = Found { present: known.iter().map(|id| id.to_ascii_lowercase()).collect(), ..Found::default() };
    match transcript_ids(roots, config) {
        Ok(ids) => {
            found.present.extend(ids);
            found.transcripts_complete = true;
        }
        Err(e) => found.problems.push(format!("Could not read all accounts' transcripts: {e}")),
    }
    match crate::duplicates::hidden::inventory(roots, config) {
        Ok(hidden) => {
            for (id, present) in hidden {
                match present {
                    Some(true) => {
                        found.present.insert(id);
                    }
                    Some(false) => {}
                    None => {
                        found.uncertain_transcripts.insert(id);
                    }
                }
            }
        }
        Err(e) => {
            found.transcripts_complete = false;
            found.problems.push(format!("Could not verify hidden duplicate transcripts: {e}"));
        }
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
    let git_available = repos.is_empty()
        || match check_git_version() {
            Ok(()) => true,
            Err(error) => {
                found.problems.push(format!("Git inventory not checked: {error}"));
                false
            }
        };
    let mut trees: Vec<PathBuf> = Vec::new();
    let mut confirmed_repos: HashSet<String> = HashSet::new();
    let mut registered_trees: HashSet<String> = HashSet::new();
    for main in repos.iter().filter(|_| git_available) {
        match worktrees(main, &busy) {
            Ok(mut list) => {
                if cfg!(windows) {
                    for w in &mut list {
                        if !w.gone
                            && !w.busy
                            && !w.locked
                            && !w.prunable
                            && w.branch.is_some()
                            && w.history_error.is_none()
                            && w.merged == Some(true)
                            && w.unpushed == 0
                        {
                            w.removal = Some(remove::preview(&w.repo, &w.path, places).and_then(|choice| {
                                let latest = listed_worktrees(&w.repo).map_err(|e| e.to_string())?;
                                if latest[0].branch != w.base
                                    || !latest.iter().skip(1).any(|entry| {
                                        entry.path == w.path
                                            && entry.head == w.head
                                            && entry.branch == w.branch
                                            && !entry.locked
                                            && !entry.prunable
                                    })
                                {
                                    return Err("The worktree changed during the scan.".into());
                                }
                                Ok(choice)
                            }));
                        }
                    }
                }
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
            Err(e) => found.problems.push(format!("{}: {e}", main.display())),
        }
    }
    found.loose = loose
        .into_iter()
        .filter(|(path, repo)| {
            repo.as_deref().is_some_and(|r| confirmed_repos.contains(&key(r))) && !registered_trees.contains(&key(path))
        })
        .map(|(path, repo)| Loose {
            busy: busy.holds(&path),
            size: size_of(&path),
            error: former_contents(&path).err().map(|e| e.to_string()),
            repo,
            // Beside a worktree the path begins as Git prints it, which the shell does not take.
            path: canonical(&path).unwrap_or(path),
        })
        .collect();

    // Build output: the named folders, the projects' own `target`, and the `target-dir` cargo is told.
    let mut builds = Vec::new();
    for root in &places.build_roots {
        if is_target(root) {
            builds.push(root.clone());
        } else if check_path(root).is_ok() {
            for child in std::fs::read_dir(root).into_iter().flatten().flatten() {
                let path = child.path();
                builds.push(path.join("target"));
                builds.push(path);
            }
        }
    }
    if hashes_build_dir(repos.iter().chain(&trees).chain(&places.folders), places) {
        found
            .problems
            .push("Build folders under Cargo's {workspace-path-hash} lie two folders deep and are not listed".into());
    }
    let mut default_ancestors = HashSet::new();
    for project in repos.iter().chain(&trees).chain(&places.folders) {
        // Check the original spelling before taking ancestors. An innocent-looking ancestor
        // above a link can belong to an entirely different checkout.
        let unchecked = match has_link_component(project) {
            Ok(false) => None,
            Ok(true) => Some("path goes through a link".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Some("folder no longer exists".into()),
            Err(e) => Some(e.to_string()),
        };
        if let Some(reason) = unchecked {
            found.unchecked_default_builds.insert(project.to_path_buf(), reason);
            continue;
        }
        // Each previously visited ancestor already contributed its whole path to the checkout boundary.
        for ancestor in project.ancestors() {
            if places.cargo_config_root.as_ref().is_some_and(|root| !ancestor.starts_with(root))
                || !default_ancestors.insert(ancestor)
            {
                break;
            }
            builds.push(ancestor.join("target"));
            if !std::fs::symlink_metadata(ancestor.join(".git")).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
                break;
            }
        }
    }
    for project in repos.iter().chain(&trees).chain(folders) {
        match configured_target(project, places) {
            Ok(CargoTarget::Includes) => {
                found.builds_using_includes.insert(project.to_path_buf());
            }
            Ok(CargoTarget::Path(path)) => builds.push(path),
            Ok(CargoTarget::Default) => {}
            Err(error) => found.problems.push(format!("{}: build output not checked ({error})", project.display())),
        }
    }
    if places.folders.is_empty() {
        // An absolute environment override or a global configured path can be useful without sessions.
        let cargo_home = cargo_home(places).filter(|path| path.is_absolute());
        let config = cargo_home.as_deref().map(target_from_config).transpose();
        match config {
            Ok(Some(CargoTarget::Includes)) => found.builds_using_includes.extend(cargo_home),
            Ok(target) => {
                if let Some(path) = &places.cargo_target_dir {
                    if path.is_absolute() {
                        builds.push(path.clone());
                    }
                } else if let Some(CargoTarget::Path(path)) = target {
                    builds.push(path);
                }
            }
            Err(error) => found.problems.push(format!("Cargo home: build output not checked ({error})")),
        }
    }
    let outputs = remove::outputs_in_use(places);
    let mut seen = HashSet::new();
    for path in builds {
        if !is_target(&path) || holds_home(&path, home) || !seen.insert(key(&path)) {
            continue;
        }
        // The verified path has no links, so use its canonical spelling for display and copying.
        let Some(path) = canonical(&path) else { continue };
        let kept = if cfg!(windows) {
            remove::build_may_go(&path, places, outputs.as_deref())
                .and_then(|()| remove::stands_alone(&path, &|| false))
                .err()
        } else {
            Some(remove::ONLY_ON_WINDOWS.to_owned())
        };
        found.builds.push(Build { size: size_of(&path), drive: drive_of(&path), path, kept });
    }
    let mut drives: Vec<PathBuf> =
        found.builds.iter().map(|b| b.drive.clone()).chain(places.build_roots.iter().map(|r| drive_of(r))).collect();
    drives.sort();
    drives.dedup();
    found.drives = drives.into_iter().filter_map(|root| space(&root)).collect();

    match crate::compact::stored_notes(roots) {
        Ok(notes) => {
            let active = |id: &str| places.active.contains(&id.to_ascii_lowercase());
            let kept = notes.iter().filter(|n| crate::compact::note_in_use(roots, &n.path, &active).is_some());
            found.notes_in_use = kept.map(|n| n.path.clone()).collect();
            found.notes = notes;
        }
        Err(e) => found.problems.push(format!("Handover notes: {e}")),
    }
    found
}

/// The ids of transcripts in account and saved import projects, in lower case.
fn transcript_ids(roots: &Roots, config: &Config) -> io::Result<HashSet<String>> {
    let mut ids = HashSet::new();
    let mut seen_roots = HashSet::new();
    let mut seen_projects = HashSet::new();
    let mut complete = true;
    let dirs = crate::running::cli_dirs(roots, config, &mut complete);
    if !complete {
        return Err(io::Error::other("could not read the retained accounts"));
    }
    let mut projects_dirs: Vec<_> = dirs.into_iter().map(|(cli, _)| (cli.join("projects"), false)).collect();
    if !config.import_folder.trim().is_empty() {
        let picked = Path::new(&config.import_folder);
        if !picked.is_absolute() {
            return Err(io::Error::other(format!("import source is not absolute: {}", picked.display())));
        }

        let cli = crate::import::claude_dir(picked)
            .ok_or_else(|| io::Error::other(format!("could not read import source {}", picked.display())))?;
        projects_dirs.push((cli.join("projects"), true));
    }
    for (projects, required) in projects_dirs {
        // A broken link on the way to projects is an error, not absence.
        for ancestor in projects.ancestors() {
            match std::fs::symlink_metadata(ancestor) {
                Ok(_) if !std::fs::metadata(ancestor)?.is_dir() => return Err(io::ErrorKind::NotADirectory.into()),
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
        }
        let canonical = match std::fs::canonicalize(&projects) {
            Ok(path) => path,
            Err(e)
                if !required
                    && e.kind() == io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(&projects).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        };
        if !seen_roots.insert(canonical.clone()) {
            continue;
        }

        for folder in std::fs::read_dir(canonical)? {
            let folder = folder?;
            let meta = std::fs::symlink_metadata(folder.path())?;
            if !meta.is_dir() && !is_link(&meta) {
                continue;
            }

            let project = std::fs::canonicalize(folder.path())?;
            if !std::fs::metadata(&project)?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            if !seen_projects.insert(project.clone()) {
                continue;
            }

            for file in std::fs::read_dir(project)? {
                let path = file?.path();
                if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
                    && let Some(id) = path.file_stem().and_then(|name| name.to_str())
                {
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
    let mut lines = text.lines();
    let gitdir = tree.join(lines.next()?.strip_prefix("gitdir:")?.trim());
    if lines.next().is_some() {
        return None;
    }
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
fn git_command() -> Command {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().get(..4).is_some_and(|prefix| prefix.eq_ignore_ascii_case("GIT_")) {
            command.env_remove(key);
        }
    }
    command
        .args(["--no-lazy-fetch", "-c", "core.fsmonitor=false", "-c", "credential.helper="])
        .env("GIT_TERMINAL_PROMPT", "0")
        // Its messages are read ("not a git repository") and shown: always in English.
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        // Trace2 initializes before Git processes its command-line configuration.
        .env("GIT_TRACE2", "0")
        .env("GIT_TRACE2_PERF", "0")
        .env("GIT_TRACE2_EVENT", "0")
        .stdin(std::process::Stdio::null());
    // Fixtures supply their own Git settings, including local filters exercised by the tests.
    #[cfg(test)]
    command.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", tests::git_global_config());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn git(dir: &Path, args: &[&str]) -> io::Result<String> {
    git_checked(dir, args, &|| false)
}

fn git_checked(dir: &Path, args: &[&str], cancelled: &dyn Fn() -> bool) -> io::Result<String> {
    git_result(timed::output_checked(git_command().arg("-C").arg(dir).args(args), timed::GIT_LIMIT, cancelled)?)
}

fn check_git_version() -> io::Result<()> {
    let version = git_output(git_command().arg("version"))?;
    if supports_git(&version) {
        Ok(())
    } else {
        Err(io::Error::other(format!("requires Git 2.45.1 or later (reported {})", version.trim())))
    }
}

fn supports_git(output: &str) -> bool {
    let Some(version) = output.strip_prefix("git version ").and_then(|s| s.split_whitespace().next()) else {
        return false;
    };
    // Git for Windows appends a vendor suffix (including in its VFS build).
    let version = version.split_once(".windows.").or_else(|| version.split_once(".vfs.")).map_or(version, |(v, _)| v);
    let mut numbers = version.split('.');
    let (Some(major), Some(minor), Some(patch), None) =
        (numbers.next(), numbers.next(), numbers.next(), numbers.next())
    else {
        return false;
    };
    matches!((major.parse::<u32>(), minor.parse::<u32>(), patch.parse::<u32>()),
        (Ok(major), Ok(minor), Ok(patch)) if (major, minor, patch) >= (2, 45, 1))
}

fn git_output(command: &mut Command) -> io::Result<String> {
    git_result(timed::output(command, timed::GIT_LIMIT)?)
}

fn git_result(out: std::process::Output) -> io::Result<String> {
    if out.status.success() && out.stderr.is_empty() {
        String::from_utf8(out.stdout).map_err(io::Error::other)
    } else {
        Err(git_failure(&out))
    }
}

fn git_failure(out: &std::process::Output) -> io::Error {
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("unknown option: --no-lazy-fetch") {
        return io::Error::other("requires Git 2.45.1 or later (--no-lazy-fetch unavailable)");
    }
    let said = stderr.trim().lines().last().unwrap_or("").to_owned();
    io::Error::other(if said.is_empty() { format!("git ended with {}", out.status) } else { said })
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
    listed_worktrees_checked(repo, &|| false)
}

fn listed_worktrees_checked(repo: &Path, cancelled: &dyn Fn() -> bool) -> io::Result<Vec<Listed>> {
    let listed = parse_list(&git_checked(repo, &["worktree", "list", "--porcelain", "-z"], cancelled)?)?;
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
    let refs = base.as_deref().map(|base| merge_refs(&first.path, base, &|| false)).transpose();
    let refs = refs.map_err(|e| e.to_string());
    Ok(listed
        .map(|l| {
            let mut worktree = read_worktree(&first.path, base.clone(), &refs, l, busy);
            if !worktree.gone && check_path(&worktree.path).is_ok() {
                worktree.size = size_of(&worktree.path);
            }
            worktree
        })
        .collect())
}

/// What [`merge_refs`] gave for the repository's base; `None` when there is no base.
type MergeRefs = Result<Option<Vec<String>>, String>;

fn read_worktree(repo: &Path, base: Option<String>, refs: &MergeRefs, l: Listed, busy: &Busy) -> Worktree {
    let gone = std::fs::symlink_metadata(&l.path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    let mut w = Worktree {
        repo: repo.to_owned(),
        busy: !gone && busy.holds(&l.path),
        path: l.path,
        branch: l.branch,
        base,
        merged: None,
        compared: Vec::new(),
        unpushed: 0,
        locked: l.locked,
        prunable: l.prunable,
        gone,
        size: 0,
        history_error: None,
        head: l.head.clone(),
        removal: None,
    };
    w.history_error = read_commit_state(&mut w, &l.head, refs).err().map(|e| e.to_string());
    w
}

fn read_commit_state(w: &mut Worktree, head: &str, refs: &MergeRefs) -> io::Result<()> {
    if head.is_empty() {
        return Err(io::Error::other("Git did not report the checkout's commit"));
    }
    if let Some(refs) = refs.as_ref().map_err(|e| io::Error::other(e.clone()))? {
        let holder = holding(&w.repo, head, refs, &|| false)?;
        w.merged = Some(holder.is_some());
        w.compared = holder.map_or_else(|| short_refs(refs), |name| short_refs(std::slice::from_ref(name)));
    }
    let count = git(&w.repo, &["rev-list", "--count", head, "--not", "--remotes", "--"])?;
    w.unpushed = count.trim().parse().map_err(|_| io::Error::other("git gave no count"))?;
    Ok(())
}

/// The refs a merged commit is in: the remote-tracking branch that `base` follows, when there is
/// one, and `base` itself, which can be far behind it. Nothing is fetched.
fn merge_refs(repo: &Path, base: &str, cancelled: &dyn Fn() -> bool) -> io::Result<Vec<String>> {
    let own = format!("refs/heads/{base}");
    let list = |format: &str, name: &str| git_checked(repo, &["for-each-ref", format, name], cancelled);
    let mut refs = Vec::new();
    let upstream = list("--format=%(refname) %(upstream)", &own)?;
    let upstream = upstream.lines().filter_map(|line| line.split_once(' ')).find(|(name, _)| *name == own);
    // A branch can also follow a local one, and one that is gone is still named.
    if let Some((_, upstream)) = upstream.filter(|(_, upstream)| upstream.starts_with("refs/remotes/"))
        && list("--format=%(refname)", upstream)?.lines().any(|name| name == upstream)
    {
        refs.push(upstream.to_owned());
    }
    refs.push(own);
    Ok(refs)
}

/// The first of `refs` that holds the commit `head`. A replacement commit proves nothing.
fn holding<'a>(
    repo: &Path,
    head: &str,
    refs: &'a [String],
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Option<&'a String>> {
    for name in refs {
        let missing = ["--no-replace-objects", "rev-list", "-1", head, "--not", name, "--"];
        if git_checked(repo, &missing, cancelled)?.is_empty() {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// `refs` as they are shown: `main`, `origin/main`.
fn short_refs(refs: &[String]) -> Vec<String> {
    let short = |name: &String| {
        let short = name.strip_prefix("refs/heads/").or_else(|| name.strip_prefix("refs/remotes/"));
        short.unwrap_or(name).to_owned()
    };
    refs.iter().map(short).collect()
}

fn not_merged(compared: &[String]) -> String {
    format!("It is not merged: the tip of its branch is not in {}", compared.join(" or "))
}

const SQUASHED: &str = "After a squash or rebase merge Git cannot tell that the work is there.";
const ONLY_BRANCHES: &str = "Switch only moves worktrees on a branch.";

/// `path` as this system writes it: on Windows Git prints `C:/repo`.
pub fn shown_path(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) { text.replace('/', "\\") } else { text }
}
fn former_contents(path: &Path) -> io::Result<()> {
    check_path(path)?;
    for entry in std::fs::read_dir(path)? {
        if entry?.file_name() != ".git" {
            return Err(io::Error::other("contains files from the former checkout"));
        }
    }
    Ok(())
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

/// Check all components, including ones a later `..` would cancel.
fn check_path(path: &Path) -> io::Result<()> {
    if has_link_component(path)? {
        return Err(io::Error::other("the path is or goes through a link"));
    }
    Ok(())
}

/// A folder of cargo's build output: its `CACHEDIR.TAG` says cargo made it (and `dir` itself is
/// not a symlink or junction).
fn is_target(dir: &Path) -> bool {
    let tag_path = dir.join("CACHEDIR.TAG");
    check_path(dir).is_ok()
        && std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && !is_link(&m))
        && std::fs::symlink_metadata(&tag_path).is_ok_and(|m| m.is_file() && !is_link(&m))
        && crate::read_bounded(&tag_path, 4096).is_ok_and(|bytes| {
            let tag = String::from_utf8_lossy(&bytes);
            tag.lines().next() == Some("Signature: 8a477f597d28d172789f06886806bc55")
                && tag.lines().any(|line| line == "# This file is a cache directory tag created by cargo.")
        })
}

fn environment_target(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    get("CARGO_TARGET_DIR").or_else(|| get("CARGO_BUILD_TARGET_DIR")).map(PathBuf::from)
}

fn cargo_home(places: &Places) -> Option<PathBuf> {
    places.cargo_home.clone().or_else(|| places.home.as_ref().map(|home| home.join(".cargo")))
}

enum CargoTarget {
    Default,
    Path(PathBuf),
    Includes,
}

/// The folders whose Cargo configuration holds in `folder`, nearest first.
fn config_dirs<'a>(folder: &'a Path, places: &'a Places) -> impl Iterator<Item = PathBuf> + 'a {
    folder
        .ancestors()
        .take_while(|ancestor| places.cargo_config_root.as_ref().is_none_or(|root| ancestor.starts_with(root)))
        .map(|ancestor| ancestor.join(".cargo"))
        .chain(cargo_home(places).map(|home| folder.join(home)))
}

/// Every folder that a build started in `folder` may write to besides its own `target`, by any
/// configuration around it or by this process's environment. `None` when that cannot be told.
fn outputs(folder: &Path, places: &Places) -> io::Result<Option<Vec<PathBuf>>> {
    let mut all = Vec::new();
    for config in config_dirs(folder, places) {
        let Some(text) = config_text(&config)? else { continue };
        let read = toml_edit::Document::parse(text.as_str()).map_err(io::Error::other)?;
        if read.get("include").is_some() {
            return Ok(None);
        }
        for name in ["target-dir", "build-dir"] {
            if let Some(dir) = build_dir_in(&read, name)? {
                let Some(dir) = before_template(&dir) else { return Ok(None) };
                all.push(config.parent().unwrap_or(&config).join(dir));
            }
        }
    }
    for dir in [&places.cargo_target_dir, &places.cargo_build_dir].into_iter().flatten() {
        if !dir.as_os_str().is_empty() {
            let Some(dir) = before_template(dir) else { return Ok(None) };
            all.push(folder.join(dir));
        }
    }
    Ok(Some(all))
}

/// Whether Cargo is told to build into folders named by a hash of the workspace's path, which lie
/// deeper than [`scan`] looks.
fn hashes_build_dir<'a>(projects: impl Iterator<Item = &'a PathBuf>, places: &'a Places) -> bool {
    let hashed = |dir: &Path| dir.to_string_lossy().contains("{workspace-path-hash}");
    if let Some(dir) = places.cargo_build_dir.as_deref().filter(|dir| !dir.as_os_str().is_empty()) {
        return hashed(dir);
    }
    let told = |config: PathBuf| {
        let text = config_text(&config).ok()??;
        let read = toml_edit::Document::parse(text.as_str()).ok()?;
        build_dir_in(&read, "build-dir").ok()?
    };
    let configs: BTreeSet<PathBuf> =
        projects.flat_map(|project| config_dirs(project, places)).chain(cargo_home(places)).collect();
    configs.into_iter().filter_map(told).any(|dir| hashed(&dir))
}

/// The folder that a path with a template (`D:/build/{workspace-path-hash}`) lies in for certain.
fn before_template(dir: &Path) -> Option<PathBuf> {
    let text = dir.to_string_lossy();
    let Some((fixed, _)) = text.split_once('{') else { return Some(dir.to_owned()) };
    fixed.rfind(['/', '\\']).map(|end| PathBuf::from(&fixed[..=end]))
}

fn configured_target(folder: &Path, places: &Places) -> io::Result<CargoTarget> {
    let mut nearest = CargoTarget::Default;
    let mut unreadable = None;
    for config in config_dirs(folder, places) {
        match target_from_config(&config) {
            Ok(CargoTarget::Includes) => return Ok(CargoTarget::Includes),
            Ok(path @ CargoTarget::Path(_)) if matches!(nearest, CargoTarget::Default) => nearest = path,
            Ok(_) => {}
            Err(error) => {
                unreadable.get_or_insert(error);
            }
        }
    }
    if let Some(error) = unreadable {
        return Err(error);
    }
    match &places.cargo_target_dir {
        Some(target) if target.as_os_str().is_empty() => Ok(CargoTarget::Default),
        Some(target) => Ok(CargoTarget::Path(folder.join(target))),
        None => Ok(nearest),
    }
}

/// Cargo selects the extensionless file first.
fn config_text(config_dir: &Path) -> io::Result<Option<String>> {
    for name in ["config", "config.toml"] {
        match crate::read_bounded(&config_dir.join(name), 256 * 1024) {
            Ok(bytes) => return String::from_utf8(bytes).map(Some).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// Cargo resolves paths from the config directory's parent.
fn target_from_config(config_dir: &Path) -> io::Result<CargoTarget> {
    let Some(text) = config_text(config_dir)? else { return Ok(CargoTarget::Default) };
    let config = toml_edit::Document::parse(text.as_str()).map_err(io::Error::other)?;
    if config.get("include").is_some() {
        return Ok(CargoTarget::Includes);
    }
    Ok(match build_dir_in(&config, "target-dir")? {
        Some(target) => CargoTarget::Path(config_dir.parent().unwrap_or(config_dir).join(target)),
        None => CargoTarget::Default,
    })
}

fn build_dir_in(config: &toml_edit::Document<&str>, name: &str) -> io::Result<Option<PathBuf>> {
    let Some(dir) = config.get("build").and_then(|build| build.get(name)) else { return Ok(None) };
    let path = dir
        .as_str()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| io::Error::other(format!("invalid Cargo build.{name}")))?;
    Ok(Some(PathBuf::from(path)))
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
