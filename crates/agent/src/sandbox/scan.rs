//! A look through a writable folder for Git repositories and for files that programs outside the
//! sandbox take commands from ([`crate::path_policy::PROTECTED_NAMES`]).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// How much one look may read. A folder with more is not looked through: what depends on it asks.
pub(crate) const MAX_ENTRIES: usize = 1_000_000;
const MAX_TIME: Duration = Duration::from_secs(10);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// Each `.git`, folder or file, also in a protected folder: a new one of those can be made with a
    /// repository in it.
    pub git: Vec<PathBuf>,
    /// Folders that are a repository themselves, as Git takes one with these files in it.
    pub bare: Vec<PathBuf>,
    /// The other protected files and folders. Not those of installed packages (`node_modules`).
    pub protected: Vec<PathBuf>,
}

/// Whether some system takes `name` for `.git`: in another case, by its short name, or with
/// characters that Windows or a Mac leaves out.
pub(crate) fn is_git_name(name: &str) -> bool {
    let plain: String = name
        .chars()
        .filter(
            |c| !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'),
        )
        .collect();
    let plain = plain.split(':').next().unwrap_or("").trim_end_matches(['.', ' ']).to_ascii_lowercase();
    plain == ".git" || plain == "git~1"
}

/// Whether Git takes `dir` for a repository without a `.git`.
pub(super) fn is_bare(dir: &Path) -> bool {
    dir.join("commondir").exists() || (dir.join("objects").exists() && dir.join("refs").exists())
}

thread_local! {
    static NO_LOOKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` without a look at a folder, which may take seconds: each gives `Err`, so what depends on
/// it asks. For the window's thread, which only checks waiting cards again.
pub(crate) fn without_looks<T>(f: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            NO_LOOKS.set(self.0);
        }
    }
    let _back = Back(NO_LOOKS.replace(true));
    f()
}

/// `Err` where the look could not be whole, with what stood in its way. Links are not followed.
pub(crate) fn look(root: &Path) -> Result<Found, String> {
    if NO_LOOKS.get() {
        return Err(format!("{} is not looked through here", root.display()));
    }
    look_up_to(root, MAX_ENTRIES, MAX_TIME)
}

fn look_up_to(root: &Path, max_entries: usize, max_time: Duration) -> Result<Found, String> {
    let found = Mutex::new(Found::default());
    let failed: Mutex<Option<String>> = Mutex::new(None);
    let (seen, stop, start) = (AtomicUsize::new(0), AtomicBool::new(false), Instant::now());
    let fail = |why: String| {
        failed.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(why);
        stop.store(true, Ordering::Relaxed);
        ignore::WalkState::Quit
    };
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
    let walk =
        ignore::WalkBuilder::new(root).standard_filters(false).follow_links(false).threads(threads).build_parallel();
    walk.run(|| {
        Box::new(|entry| {
            if stop.load(Ordering::Relaxed) {
                return ignore::WalkState::Quit;
            }
            let count = seen.fetch_add(1, Ordering::Relaxed);
            if count >= max_entries || (count % 256 == 0 && start.elapsed() > max_time) {
                return fail(format!("{} holds too many files", root.display()));
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => return if others_folder(&e) { ignore::WalkState::Continue } else { fail(e.to_string()) },
            };
            if entry.depth() == 0 {
                return ignore::WalkState::Continue;
            }
            let name = entry.file_name().to_string_lossy();
            let add = |to: fn(&mut Found) -> &mut Vec<PathBuf>, path: PathBuf| {
                to(&mut found.lock().unwrap_or_else(|e| e.into_inner())).push(path);
            };
            if is_git_name(&name) {
                add(|f| &mut f.git, entry.into_path());
                return ignore::WalkState::Skip;
            }
            if name.eq_ignore_ascii_case("HEAD")
                && let Some(folder) = entry.path().parent()
                && is_bare(folder)
            {
                add(|f| &mut f.bare, folder.to_path_buf());
            }
            if crate::path_policy::protected_name(entry.file_name()).is_some()
                && !entry.path().components().any(|c| c.as_os_str() == "node_modules")
            {
                add(|f| &mut f.protected, entry.into_path());
            }
            ignore::WalkState::Continue
        })
    });
    if let Some(why) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(why);
    }
    let mut found = found.into_inner().unwrap_or_else(|e| e.into_inner());
    found.git.sort();
    found.bare.sort();
    found.bare.dedup();
    found.protected.sort();
    Ok(found)
}

/// Whether what could not be read is a folder of another user, which a sandboxed command cannot
/// write to either, or went away meanwhile.
fn others_folder(error: &ignore::Error) -> bool {
    match error {
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => others_folder(err),
        ignore::Error::WithPath { path, err } => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                // SAFETY: no arguments, and it cannot fail.
                let me = unsafe { libc::geteuid() };
                if path.symlink_metadata().is_ok_and(|m| m.uid() != me) {
                    return true;
                }
            }
            let _ = path;
            others_folder(err)
        }
        ignore::Error::Io(e) => e.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories_and_protected_files_are_found_at_any_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for folder in [
            ".git/sub/.git",
            "a/b/.Git",
            "bare/objects",
            "bare/refs",
            "x/y/.vscode",
            "node_modules/p/.vscode",
            "node_modules/p/.git",
            "src/.vscode/x/.git",
            "plain/objects",
            "linked",
        ] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["bare/HEAD", "plain/HEAD", "linked/HEAD", "linked/commondir", ".envrc", "a/.gitignore"] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let found = look(root).unwrap();
        let git = [".git", "a/b/.Git", "node_modules/p/.git", "src/.vscode/x/.git"].map(|p| root.join(p));
        assert_eq!(found.git, git);
        assert_eq!(found.bare, [root.join("bare"), root.join("linked")]);
        assert_eq!(found.protected, [root.join(".envrc"), root.join("src/.vscode"), root.join("x/y/.vscode")]);
        assert!(look_up_to(root, 5, MAX_TIME).unwrap_err().contains("too many files"));
        assert!(look(&root.join("missing")).is_ok_and(|f| f == Found::default()));
    }

    #[test]
    fn other_spellings_of_git_count() {
        for name in [".git", ".GIT", "GIT~1", "git~1", ".git.", ".git ", ".g\u{200c}it", ".git::$INDEX_ALLOCATION"] {
            assert!(is_git_name(name), "{name:?}");
        }
        for name in [".gitignore", "git", ".github", "git~10", ""] {
            assert!(!is_git_name(name), "{name:?}");
        }
    }

    #[test]
    fn the_windows_thread_gets_no_look() {
        let dir = tempfile::tempdir().unwrap();
        assert!(without_looks(|| look(dir.path())).is_err());
        assert!(look(dir.path()).is_ok());
    }

    /// `CS_LOOK_AT=<folder> cargo test … -- --ignored a_look_at_a_folder_takes` prints the cost.
    #[test]
    #[ignore = "measures a folder of this computer"]
    fn a_look_at_a_folder_takes() {
        let root = std::env::var_os("CS_LOOK_AT").expect("CS_LOOK_AT");
        for _ in 0..3 {
            let start = Instant::now();
            let found = look(Path::new(&root));
            println!("{:?} {:?}", start.elapsed(), found.map(|f| (f.git.len(), f.bare.len(), f.protected.len())));
        }
        println!("{} entries", ignore::WalkBuilder::new(&root).standard_filters(false).build().count());
    }
}
