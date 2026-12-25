//! The Git repositories in the writable folders that the user has approved. A sandboxed command can
//! make a repository, or put the files of one into a folder, and Git outside the sandbox runs the
//! programs that its config and hooks name (`core.fsmonitor` on any `git status` that enters it).
//! So before a Git command runs outside, what is new or changed since goes on its card.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::git;
use super::scan;
use crate::command_safety::{self, Shell};
use crate::path_policy::EnvView;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Repository {
    pub path: PathBuf,
    /// Over all in it that names a program, see [`mark`].
    mark: String,
}

/// What the user has to know before Git runs outside. Empty and whole: nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Unknown {
    pub repositories: Vec<Repository>,
    /// Why not every folder could be looked through.
    pub not_whole: Option<String>,
}

impl Unknown {
    pub fn is_empty(&self) -> bool {
        self.repositories.is_empty() && self.not_whole.is_none()
    }

    /// The line on the card. The answer approves all of them, so it names all of them.
    pub fn reason(&self, cwd: &Path) -> String {
        let not_whole = self.not_whole.as_ref().map(|why| {
            format!("Git may run programs named by a repository in here, and Switch could not look: {why:?}.")
        });
        if self.repositories.is_empty() {
            return not_whole.unwrap_or_default();
        }
        let real = crate::path_policy::resolve_path(Path::new(""), cwd);
        let name = |r: &Repository| {
            let path = crate::path_policy::strip_verbatim(r.path.clone());
            // The folder may be reached through a link, and the path found through it or not.
            match path.strip_prefix(&real).or_else(|_| path.strip_prefix(cwd)) {
                Ok(rel) if rel.as_os_str().is_empty() => "this folder".to_owned(),
                Ok(rel) => format!("{rel:?}"),
                Err(_) => format!("{path:?}"),
            }
        };
        let names: Vec<String> = self.repositories.iter().map(name).collect();
        let named = format!(
            "Git repositories here that are new to Switch or changed, whose settings can run programs: {}. Every Yes below trusts these repositories in all tabs, even after a restart, until their settings or hooks change.",
            names.join(", ")
        );
        not_whole.map_or(named.clone(), |more| format!("{named} {more}"))
    }
}

/// Approved repositories by path. In memory for all tabs; in the file for the next start.
type Marks = BTreeMap<String, String>;

#[derive(Default)]
struct Approvals {
    current: Marks,
    /// Some while the single writer is running. Later answers replace queued marks by path.
    pending: Option<BTreeMap<PathBuf, Marks>>,
}

static APPROVED: Mutex<Approvals> = Mutex::new(Approvals { current: BTreeMap::new(), pending: None });

fn key(path: &Path) -> String {
    crate::path_policy::strip_verbatim(path.to_path_buf())
        .into_os_string()
        .into_string()
        .expect("checked repository name")
}

/// An absent file is empty. An unreadable one grants nothing and must not be overwritten.
fn saved(file: &Path) -> Option<Marks> {
    match claude_switch_core::read_bounded(file, claude_switch_core::APP_FILE_LIMIT) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Marks::new()),
        Err(_) => None,
    }
}

/// Looks through `roots` for repositories that are not approved as they are now. Reads the disk.
pub(crate) fn unknown(roots: &[PathBuf], file: Option<&Path>) -> Unknown {
    let mut out = Unknown::default();
    let mut approved = file.and_then(saved).unwrap_or_default();
    approved.extend(APPROVED.lock().unwrap_or_else(|e| e.into_inner()).current.clone());
    for root in roots {
        let found = match scan::look(root) {
            Ok(found) => found,
            Err(why) => {
                out.not_whole.get_or_insert(why);
                continue;
            }
        };
        for path in found.git.into_iter().chain(found.bare) {
            let Some(mark) = mark(&path) else {
                out.not_whole
                    .get_or_insert_with(|| format!("could not verify all Git settings and hooks for {path:?}"));
                continue;
            };
            let repository = Repository { mark, path };
            if approved.get(&key(&repository.path)) != Some(&repository.mark) && !out.repositories.contains(&repository)
            {
                out.repositories.push(repository);
            }
        }
    }
    out
}

/// The user approved a card that named these.
pub(crate) fn approve(repositories: &[Repository], file: Option<&Path>) {
    if repositories.is_empty() {
        return;
    }
    let marks: Marks = repositories.iter().map(|r| (key(&r.path), r.mark.clone())).collect();
    if enqueue(&APPROVED, marks, file) {
        crate::runtime::get().spawn_blocking(|| drain(&APPROVED, save));
    }
}

/// Only the first answer starts a writer. It also saves answers that arrive while it is busy.
fn enqueue(store: &Mutex<Approvals>, marks: Marks, file: Option<&Path>) -> bool {
    let mut approved = store.lock().unwrap_or_else(|e| e.into_inner());
    approved.current.extend(marks.clone());
    let Some(file) = file else { return false };
    let start = approved.pending.is_none();
    approved.pending.get_or_insert_default().entry(file.to_owned()).or_default().extend(marks);
    start
}

/// Never hold the lock used by the window while reading or writing the file.
fn drain(store: &Mutex<Approvals>, mut write: impl FnMut(&Path, Marks)) {
    loop {
        let mut approved = store.lock().unwrap_or_else(|e| e.into_inner());
        let Some((file, marks)) = approved.pending.as_mut().and_then(BTreeMap::pop_first) else {
            approved.pending = None;
            return;
        };
        drop(approved);
        write(&file, marks);
    }
}

fn save(file: &Path, marks: Marks) {
    // Hold the app's sidecar lock for the entire read, merge and replacement. Only the
    // background writer waits for another window. On failure the approval stays in memory.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let _lock = loop {
        match claude_switch_core::lock_app_file(file) {
            Ok(lock) => break lock,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => return,
        }
    };
    let Some(mut all) = saved(file) else { return };
    all.extend(marks);
    all.retain(
        |path, _| !matches!(Path::new(path).symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
    );
    if let Ok(bytes) = serde_json::to_vec(&all)
        && bytes.len() <= claude_switch_core::APP_FILE_LIMIT
    {
        let _ = claude_switch_core::write_recovery_file(file, &bytes);
    }
}

/// Missing optional inputs are normal. A broken link or any other read failure
/// means we cannot identify this repository safely.
fn optional(path: &Path, max: usize) -> Option<Vec<u8>> {
    match path.symlink_metadata() {
        Ok(_) if path.metadata().ok()?.is_file() => claude_switch_core::read_bounded(path, max).ok(),
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

/// A hash over what makes Git run something for this repository, or leads it elsewhere: config,
/// pointers, attributes and hooks. Not what a fetch, a push or a new branch changes.
fn mark(path: &Path) -> Option<String> {
    path.to_str()?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut eat = |name: &str, bytes: &[u8]| {
        ctx.update(&(name.len() as u64).to_le_bytes());
        ctx.update(name.as_bytes());
        ctx.update(&(bytes.len() as u64).to_le_bytes());
        ctx.update(bytes);
    };
    // Invalidate marks made before the complete-read and executable checks.
    eat("version", b"2");
    // Beside `.git`, or in the folder of a bare one.
    let is_git = path.file_name().is_some_and(|n| scan::is_git_name(&n.to_string_lossy()));
    let tree = path.parent().filter(|_| is_git).unwrap_or(path);
    let mut dirs = vec![path.to_path_buf()];
    if path.metadata().ok()?.is_file() {
        eat("pointer", &claude_switch_core::read_bounded(path, 4096).ok()?);
        dirs = git::pointed(path);
        dirs.first()?;
    } else if let Some(common) = git::common_of(path) {
        dirs.push(common);
    }
    // The hooks folder and config files elsewhere that its own config names.
    let named = git::named_by(tree, &dirs);
    for file in named.config {
        let text = optional(&file, 1 << 20)?;
        eat(file.to_str()?, git::without_branches(std::str::from_utf8(&text).ok()?).as_bytes());
    }
    let mut hook_folders = named.hooks;
    for dir in dirs {
        hook_folders.push(dir.join("hooks"));
        eat("folder", dir.to_str()?.as_bytes());
        for file in ["commondir", "gitdir"] {
            let pointer = optional(&dir.join(file), 4096)?;
            eat(file, std::str::from_utf8(&pointer).ok()?.as_bytes());
        }
        for file in ["info/attributes", "objects/info/alternates"] {
            eat(file, &optional(&dir.join(file), 1 << 20)?);
        }
        for file in ["config", "config.worktree"] {
            let bytes = optional(&dir.join(file), 1 << 20)?;
            eat(file, git::without_branches(std::str::from_utf8(&bytes).ok()?).as_bytes());
        }
    }
    for folder in hook_folders {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && folder.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                continue;
            }
            Err(_) => return None,
        };
        let mut hooks = Vec::new();
        for entry in entries {
            let hook = entry.ok()?.path();
            if hook.extension().is_none_or(|e| e != "sample") {
                hooks.push(hook);
            }
        }
        hooks.sort();
        for hook in hooks {
            let metadata = hook.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let executable = metadata.permissions().mode() & 0o111;
                eat("execute bits", &executable.to_le_bytes());
            }
            eat(hook.to_str()?, &claude_switch_core::read_bounded(&hook, 64 << 20).ok()?);
        }
    }
    Some(ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether a script runs Git, or may: also a program that runs it (`gh`), code that has its name,
/// and a script that cannot be read.
pub(crate) fn runs_git(shell: Shell, script: &str, cwd: &Path) -> bool {
    let named = || script.to_ascii_lowercase().contains("git");
    let analysis = command_safety::analyze_with_context(shell, script, cwd, &EnvView::process());
    if analysis.unanalyzable.is_some() {
        return named();
    }
    let mut programs = analysis.commands.iter().filter_map(|c| c.words.first()).map(|w| crate::rules::program_name(w));
    programs.any(|p| {
        p == "git"
            || p.starts_with("git-")
            || matches!(&*p, "gh" | "glab" | "hub" | "tig" | "lazygit" | "jj" | "scalar")
            || (crate::rules::runs_other_programs(&p) && named())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_git_inputs_cannot_be_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = root.join(".git");
        std::fs::create_dir_all(git.join("hooks")).unwrap();
        for (file, max) in [("config", 1 << 20), ("hooks/pre-commit", 64 << 20), ("commondir", 4096)] {
            let path = git.join(file);
            std::fs::File::create(&path).unwrap().set_len(max + 1).unwrap();
            let found = unknown(&[root.to_owned()], None);
            assert!(found.not_whole.is_some() && found.repositories.is_empty(), "{file}");
            std::fs::remove_file(path).unwrap();
        }
        std::fs::create_dir(git.join("hooks/pre-commit")).unwrap();
        let found = unknown(&[root.to_owned()], None);
        assert!(found.not_whole.is_some() && found.repositories.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn enabling_a_hook_needs_new_approval() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join(".git");
        std::fs::create_dir_all(git.join("hooks")).unwrap();
        let hook = git.join("hooks/pre-commit");
        std::fs::write(&hook, "test").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o644)).unwrap();
        let before = mark(&git);
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_ne!(before, mark(&git));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_reached_through_a_link_is_still_this_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (real, link) = (dir.path().join("real"), dir.path().join("link"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let repository = |path: PathBuf| Repository { path, mark: String::new() };
        let repositories = vec![repository(link.clone()), repository(link.join("sub/.git"))];
        let why = Unknown { repositories, not_whole: None }.reason(&link);
        assert!(why.contains("this folder") && why.contains("\"sub/.git\""), "{why}");
    }

    // A Mac's disk refuses names that are not UTF-8.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn ambiguous_names_do_not_hide_repository_approvals() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(std::ffi::OsStr::from_bytes(b"bad\xff")).join(".git")).unwrap();
        std::fs::create_dir_all(root.join("one, two\nthree/.git")).unwrap();
        let found = unknown(&[root.to_owned()], None);
        assert!(found.not_whole.is_some());
        assert_eq!(found.repositories.len(), 1);
        let reason = found.reason(root);
        assert!(!reason.contains('\n') && reason.contains("all tabs") && reason.contains("restart"), "{reason}");
    }

    #[test]
    fn an_unreadable_approval_list_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("approved.json");
        let damaged = b"{\"other\":";
        std::fs::write(&file, damaged).unwrap();
        save(&file, Marks::from([(key(dir.path()), "new".into())]));
        assert_eq!(std::fs::read(&file).unwrap(), damaged);
    }

    #[test]
    fn simultaneous_windows_keep_both_sets_of_approvals() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("approved.json");
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for repository in [&first, &second] {
                let start = &start;
                let file = &file;
                scope.spawn(move || {
                    start.wait();
                    save(file, Marks::from([(key(repository), "approved".into())]));
                });
            }
        });
        let actual: Marks = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(actual, Marks::from([(key(&first), "approved".into()), (key(&second), "approved".into())]));
    }

    #[cfg(unix)]
    #[test]
    fn only_a_missing_repository_is_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("approved.json");
        let missing = key(&dir.path().join("gone"));
        // Metadata for an overlong component fails for a reason other than NotFound.
        let unreadable = key(&dir.path().join("x".repeat(5000)));
        let old = Marks::from([(missing.clone(), "old".into()), (unreadable.clone(), "keep".into())]);
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
        save(&file, Marks::from([(key(dir.path()), "new".into())]));
        let actual: Marks = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(!actual.contains_key(&missing));
        assert_eq!(actual[&unreadable], "keep");
    }

    #[test]
    fn a_slow_save_leaves_the_next_card_free_and_writes_the_last_answer() {
        let store = Mutex::new(Approvals::default());
        let file = Path::new("approved.json");
        let marks = |mark: &str| Marks::from([("project".to_owned(), mark.to_owned())]);
        assert!(enqueue(&store, marks("first"), Some(file)));
        let mut written = Vec::new();
        drain(&store, |path, batch| {
            assert_eq!(path, file);
            assert!(store.try_lock().is_ok(), "the writer held the card lock");
            if written.is_empty() {
                assert!(!enqueue(&store, marks("second"), Some(file)));
                assert!(!enqueue(&store, marks("last"), Some(file)));
                assert_eq!(store.lock().unwrap().current, marks("last"));
            }
            written.push(batch);
        });
        assert_eq!(written, [marks("first"), marks("last")]);
        assert!(store.lock().unwrap().pending.is_none());
    }

    fn wait_for_writes() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while APPROVED.lock().unwrap().pending.is_some() {
            assert!(std::time::Instant::now() < deadline, "repository approvals did not reach disk");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn a_new_or_changed_repository_is_unknown_until_it_is_approved() {
        let dir = tempfile::tempdir().unwrap();
        let (root, file) = (dir.path().join("project"), dir.path().join("approved.json"));
        std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
        std::fs::write(root.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
        let roots = [root.clone()];
        let look = || unknown(&roots, Some(&file));
        let first = look();
        assert_eq!(first.repositories.len(), 1);
        assert!(first.reason(&root).contains(".git"), "{}", first.reason(&root));
        approve(&first.repositories, Some(&file));
        assert!(look().is_empty());
        // Another start of Switch reads the file.
        wait_for_writes();
        APPROVED.lock().unwrap().current.remove(&key(&first.repositories[0].path));
        assert!(look().is_empty());

        // What a push or a new branch writes is no change; a program is.
        let config = root.join(".git/config");
        std::fs::write(&config, "[core]\n\tbare = false\n[branch \"x\"]\n\tremote = origin\n\tmerge = refs/heads/x\n\tvscode-merge-base = o/main\n\tgh-merge-base = main\n[remote \"o\"]\n\tgh-resolved = base\n")
            .unwrap();
        assert!(look().is_empty());
        for (file, text) in [
            ("config", "[core]\n\tbare = false\n\tfsmonitor = evil\n"),
            ("config", "[core]\n\tbare = false\n[remote \"x\"]\n\tuploadpack = evil\n"),
            ("hooks/pre-commit", "evil"),
            ("commondir", "../evil"),
            ("config.worktree", "[core]\n\tfsmonitor = evil\n"),
        ] {
            let path = root.join(".git").join(file);
            let before = std::fs::read(&path).ok();
            std::fs::write(&path, text).unwrap();
            assert_eq!(look().repositories.len(), 1, "{file}: {text}");
            match before {
                Some(before) => std::fs::write(&path, before).unwrap(),
                None => std::fs::remove_file(&path).unwrap(),
            }
            assert!(look().is_empty(), "{file}");
        }

        // What its config names elsewhere counts too.
        std::fs::write(&config, "[core]\n\thooksPath = tools/hooks\n[include]\n\tpath = ../team.inc\n").unwrap();
        approve(&look().repositories, Some(&file));
        for named in ["tools/hooks/pre-commit", "team.inc"] {
            let path = root.join(named);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "[core]\nfsmonitor = evil\n").unwrap();
            assert_eq!(look().repositories.len(), 1, "{named}");
            std::fs::remove_file(&path).unwrap();
            assert!(look().is_empty(), "{named}");
        }

        // A planted one, a pointer file, and the files of a bare one in the folder itself.
        std::fs::create_dir_all(root.join("sub/.git")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        std::fs::write(root.join("other/.git"), "gitdir: ../sub/.git\n").unwrap();
        for folder in ["objects", "refs"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let planted = look();
        assert_eq!(planted.repositories.len(), 3, "{planted:?}");
        assert!(planted.reason(&root).contains("this folder"), "{}", planted.reason(&root));
        approve(&planted.repositories, Some(&file));
        assert!(look().is_empty());
        // Where a pointer leads counts as part of it.
        std::fs::write(root.join("sub/.git/config"), "[core]\nfsmonitor=evil\n").unwrap();
        assert_eq!(look().repositories.len(), 2);
        wait_for_writes();
    }

    #[test]
    fn a_card_names_what_was_found_also_where_the_look_was_not_whole() {
        let cwd = Path::new("/w");
        let found = Repository { path: cwd.join("planted/.git"), mark: String::new() };
        let both = Unknown { repositories: vec![found], not_whole: Some("/big holds too many files".into()) };
        let text = both.reason(cwd);
        assert!(text.contains("planted") && text.contains("/big"), "{text}");
    }

    #[test]
    fn a_card_names_every_repository_that_its_answer_approves() {
        let root = std::env::temp_dir().join("project");
        let repository = |n: usize| Repository { path: root.join(format!("tree{n}/.git")), mark: String::new() };
        let unknown = Unknown { repositories: (0..20).map(repository).collect(), not_whole: None };
        let why = unknown.reason(&root);
        assert!((0..20).all(|n| why.contains(&format!("tree{n}/"))), "{why}");
    }

    #[test]
    fn commands_that_run_git_are_known() {
        let cwd = Path::new(if cfg!(windows) { "C:\\w" } else { "/w" });
        for (shell, script) in [
            (Shell::Bash, "git status"),
            (Shell::Bash, "cd x && git add -A && git commit -m x"),
            (Shell::Bash, "/usr/bin/git -C sub status"),
            (Shell::Bash, "gh pr create"),
            (Shell::Bash, "bash -c 'git status'"),
            (Shell::Bash, "timeout 5 git fetch"),
            (Shell::Bash, "python3 -c \"import os; os.system('git status')\""),
            (Shell::Bash, "eval git status"),
            (Shell::PowerShell, "git commit -m x"),
            (Shell::PowerShell, "& 'C:\\Program Files\\Git\\cmd\\git.exe' status"),
        ] {
            assert!(runs_git(shell, script, cwd), "{shell:?}: {script}");
        }
        for script in ["cargo build", "echo git", "cat .gitignore"] {
            assert!(!runs_git(Shell::Bash, script, cwd), "{script}");
        }
    }
}
