//! Account for every file independently of Git's stat cache, ignore rules and clean filters.
//! The caller checks the worktree registration and holds the directory through the move.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use super::super::git_checked;
use super::{check_cancelled, in_future, quoted, rested};
use crate::delete::is_link;
use crate::util::open_regular_file;

const UNKNOWN: &str = "Switch could not check every file in the worktree.";
pub(super) const CHANGED: &str = "The worktree changed during the check.";
const LINE_ENDINGS: &str = "Its files differ from the commit only in line endings, which Git can convert at checkout. \
                            Switch cannot verify such files, so it only lists the worktree.";
/// What one question can name.
const MOST_NAMES: usize = 50;
const MOST_CHARS: usize = 3000;

fn repository(folder: &Path) -> String {
    format!("It holds another Git repository or checkout: {}.", quoted(folder))
}

fn uncommitted(name: &str) -> String {
    format!("A change is not committed: {}.", quoted(Path::new(name)))
}

/// Why a file or folder last changed at `at` keeps the worktree.
fn unrested(name: &Path, at: std::time::SystemTime) -> Option<String> {
    if rested(Some(at)) {
        return None;
    }
    let (name, when) = (quoted(name), crate::clock::local_minute(at));
    Some(if in_future(at) {
        format!("It holds a date in the future, so Switch cannot tell when it changed: {name}, {when}.")
    } else {
        format!("Something in it changed in the last 24 hours: {name}, at {when}.")
    })
}

/// Why so many ignored files keep it, with the folder most of them are in: the outermost one
/// without a tracked file. `tracked` holds every folder with one.
fn too_many(ignored: &BTreeSet<PathBuf>, tracked: &BTreeSet<PathBuf>) -> Option<String> {
    let count = ignored.len();
    let limit = if count > MOST_NAMES {
        format!("The limit is {MOST_NAMES}.")
    } else if ignored.iter().map(|name| name.to_string_lossy().chars().count()).sum::<usize>() > MOST_CHARS {
        format!("The limit for their names together is {MOST_CHARS} characters.")
    } else {
        return None;
    };
    let mut folders = BTreeMap::new();
    for name in ignored {
        let outermost = name.ancestors().skip(1).filter(|folder| !tracked.contains(*folder)).last();
        *folders.entry(outermost.or(name.parent()).unwrap_or(name)).or_insert(0) += 1;
    }
    let (folder, most) = folders.into_iter().max_by_key(|(_, count)| *count)?;
    let most = if most == count { "all".to_owned() } else { most.to_string() };
    let folder = quoted(folder);
    Some(format!("Too many ignored files to name in one question: {count}, {most} of them in {folder}. {limit}"))
}

pub(super) fn readable(name: &str) -> bool {
    !name.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

pub(super) type Inventory = BTreeMap<PathBuf, (bool, u64, std::time::SystemTime)>;

/// Include the marker and directories in the rest period. Do not prune ignored build output.
pub(super) fn inventory(root: &Path, cancelled: &dyn Fn() -> bool) -> Result<Inventory, String> {
    check_cancelled(cancelled)?;
    let read = |_: io::Error| UNKNOWN;
    let base = fs::symlink_metadata(root).map_err(read)?;
    if !base.is_dir() || is_link(&base) {
        return Err(UNKNOWN.into());
    }
    let changed = base.modified().map_err(read)?;
    let mut entries: Inventory = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(folder) = pending.pop() {
        check_cancelled(cancelled)?;
        let (mut head, mut storage) = (false, false);
        for item in fs::read_dir(&folder).map_err(read)? {
            check_cancelled(cancelled)?;
            let entry = item.map_err(read)?;
            let path = entry.path();
            let meta = entry.metadata().map_err(read)?;
            let modified = meta.modified().map_err(read)?;
            let relative = path.strip_prefix(root).map_err(|_| UNKNOWN)?.to_owned();
            if is_link(&meta) || !(meta.is_dir() || meta.is_file()) {
                return Err(format!("It holds a link or a special file: {}.", quoted(&relative)));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if meta.dev() != base.dev() {
                    return Err("Another drive is mounted in the worktree.".into());
                }
            }
            let name = entry.file_name();
            let name = name.to_str().filter(|s| readable(s)).ok_or(UNKNOWN)?;
            if name.eq_ignore_ascii_case(".git") && !(folder == root && name == ".git" && meta.is_file()) {
                return Err(repository(relative.parent().unwrap_or(&relative)));
            }
            head |= name.eq_ignore_ascii_case("HEAD");
            storage |= name.eq_ignore_ascii_case("objects") || name.eq_ignore_ascii_case("refs");
            if entries.insert(relative, (meta.is_file(), meta.len(), modified)).is_some() {
                return Err(UNKNOWN.into());
            }
            if meta.is_dir() {
                pending.push(path);
            }
        }
        if head && storage {
            return Err(repository(folder.strip_prefix(root).unwrap_or(&folder)));
        }
    }
    if !entries.contains_key(Path::new(".git")) {
        return Err("The worktree marker is missing.".into());
    }
    // A new file also changes its folder: name the file.
    let dates = || entries.iter().map(|(name, (file, _, at))| (*file, name.as_path(), *at));
    let newest_file = dates().filter(|(file, ..)| *file).max_by_key(|(.., at)| *at);
    let newest = dates().chain([(false, Path::new(""), changed)]).max_by_key(|(.., at)| *at);
    match newest_file.into_iter().chain(newest).find_map(|(_, name, at)| unrested(name, at)) {
        Some(why) => Err(why),
        None => Ok(entries),
    }
}

// An editor can change an already checked file while Git and the blob reads finish.
pub(super) fn unchanged(path: &Path, before: &Inventory, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    if &inventory(path, cancelled)? != before {
        return Err(CHANGED.into());
    }
    Ok(())
}

/// Compare the actual bytes even if an editor restored the old length and timestamp.
/// A checkout that needs a transformation to match the blob stays in place.
fn matches_blob(
    path: &Path,
    object: &str,
    executable: bool,
    normalize: bool,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<bool> {
    use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY, SHA256};
    let mut input = open_regular_file(path)?;
    let meta = input.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if executable != (meta.mode() & 0o100 != 0) {
            return Ok(false);
        }
    }
    #[cfg(not(unix))]
    let _ = executable;
    let mut hash = Context::new(match object.len() {
        40 => &SHA1_FOR_LEGACY_USE_ONLY,
        64 => &SHA256,
        _ => return Ok(false),
    });
    let mut buf = [0; 65536];
    let mut len = meta.len();
    // Only for a refusal message. Count CRLF pairs before hashing because the Git
    // blob header includes the unconverted size. Never run a checkout or clean filter.
    let read = |file: &mut fs::File, buf: &mut [u8]| {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        file.read(buf)
    };
    if normalize {
        use std::io::Seek as _;
        let mut cr = false;
        let mut pairs = 0;
        loop {
            let n = read(&mut input, &mut buf)?;
            if n == 0 {
                break;
            }
            for &byte in &buf[..n] {
                if cr {
                    if byte != b'\n' {
                        return Ok(false);
                    }
                    pairs += 1;
                } else if matches!(byte, 0 | b'\n') {
                    return Ok(false);
                }
                cr = byte == b'\r';
            }
        }
        if cr || pairs == 0 || pairs > len {
            return Ok(false);
        }
        len -= pairs;
        input.rewind()?;
    }
    hash.update(format!("blob {len}\0").as_bytes());
    loop {
        let mut n = read(&mut input, &mut buf)?;
        if n == 0 {
            break;
        }
        if normalize {
            let mut kept = 0;
            for i in 0..n {
                if buf[i] != b'\r' {
                    buf[kept] = buf[i];
                    kept += 1;
                }
            }
            n = kept;
        }
        hash.update(&buf[..n]);
    }
    let hex = b"0123456789abcdef";
    Ok(hash.finish().as_ref().iter().flat_map(|&b| [hex[(b >> 4) as usize], hex[(b & 15) as usize]]).eq(object.bytes()))
}

pub(super) fn inspect(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Vec<PathBuf>, String> {
    let before = inventory(path, cancelled)?;
    let mut files = BTreeSet::new();
    for (name, (file, _, _)) in &before {
        check_cancelled(cancelled)?;
        if *file {
            files.insert(name.clone());
        }
    }
    files.remove(Path::new(".git"));
    // Only plumbing that reads names and objects. No status, diff, checkout or filter invocation.
    let failure = |_: io::Error| check_cancelled(cancelled).err().unwrap_or_else(|| UNKNOWN.into());
    let query = |args: &[&str]| git_checked(path, args, cancelled).map_err(failure);
    let config = query(&["config", "--list", "--show-scope", "--null", "--name-only"])?;
    let mut settings = config.split_terminator('\0');
    while let Some(scope) = settings.next() {
        check_cancelled(cancelled)?;
        let name = settings.next().ok_or(UNKNOWN)?;
        if matches!(scope, "local" | "worktree")
            && (name.starts_with("filter.") || matches!(name, "core.hookspath" | "core.fsmonitor"))
        {
            return Err("The repository sets its own Git hooks or filters.".into());
        }
    }
    let tree = query(&["--no-replace-objects", "ls-tree", "-rz", "HEAD"])?;
    let mut expected = BTreeMap::new();
    for record in tree.split_terminator('\0') {
        check_cancelled(cancelled)?;
        let (info, name) = record.split_once('\t').ok_or(UNKNOWN)?;
        let shown = quoted(Path::new(name));
        let (mode, id) = info.split_once(" blob ").ok_or_else(|| format!("It has a submodule: {shown}."))?;
        if mode == "120000" {
            return Err(format!("Git tracks a symbolic link in it, which Switch cannot check: {shown}."));
        }
        if !matches!(mode, "100644" | "100755") || expected.insert(name, (mode, id)).is_some() {
            return Err(UNKNOWN.into());
        }
    }
    let index = query(&["ls-files", "-vz", "--stage"])?;
    let mut folders = BTreeSet::new();
    let mut converted = false;
    for record in index.split_terminator('\0') {
        check_cancelled(cancelled)?;
        let (info, name) = record.split_once('\t').ok_or(UNKNOWN)?;
        let (mode, id) = expected.remove(name).ok_or_else(|| uncommitted(name))?;
        // H excludes skip-worktree, lowercase tags (assume-unchanged) and conflicts.
        if info.starts_with(|tag: char| tag == 'S' || tag.is_ascii_lowercase()) {
            return Err(format!("Git is told not to look for changes in {}.", quoted(Path::new(name))));
        }
        if info != format!("H {mode} {id} 0") {
            return Err(uncommitted(name));
        }
        if !files.remove(Path::new(name)) {
            return Err(format!("A tracked file is missing: {}.", quoted(Path::new(name))));
        }
        let file = path.join(name);
        let matches = |normalize| matches_blob(&file, id, mode == "100755", normalize, cancelled).map_err(failure);
        if !matches(false)? {
            if !matches(true)? {
                return Err(format!("A tracked file differs from the commit: {}.", quoted(Path::new(name))));
            }
            converted = true;
        }
        for folder in Path::new(name).ancestors().skip(1) {
            if !folders.insert(folder.to_owned()) {
                break;
            }
        }
    }
    if let Some(name) = expected.keys().next() {
        return Err(uncommitted(name));
    }
    let ignored = query(&["ls-files", "--others", "--ignored", "--exclude-standard", "-z"])?;
    let mut names = BTreeSet::new();
    for name in ignored.split_terminator('\0') {
        check_cancelled(cancelled)?;
        names.insert(PathBuf::from(name));
    }
    let mut untracked = files.difference(&names);
    if let Some(first) = untracked.next() {
        let first = quoted(first);
        return Err(match untracked.count() {
            0 => format!("It holds a file that Git does not track: {first}."),
            more => format!("It holds {} files that Git does not track, the first is {first}.", more + 1),
        });
    }
    if files != names || query(&["ls-files", "-vz", "--stage"])? != index {
        return Err(CHANGED.into());
    }
    // Only once nothing else is wrong: this is then the whole difference.
    if converted {
        return Err(LINE_ENDINGS.into());
    }
    if let Some(why) = too_many(&names, &folders) {
        return Err(why);
    }
    unchanged(path, &before, cancelled)?;
    Ok(names.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::housekeeping::{check_git_version, git_command, git_output};
    use crate::util::testing::{TempDir, put};

    fn run(folder: &Path, args: &[&str]) {
        let mut git = git_command();
        git.arg("-C")
            .arg(folder)
            .args(["-c", "user.name=test", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
            .args(args);
        git_output(&mut git).unwrap();
    }

    fn fixture() -> Option<(TempDir, PathBuf)> {
        if let Err(e) = check_git_version() {
            assert!(e.to_string().contains("requires Git 2.45.1"), "{e}");
            return None;
        }
        let tmp = TempDir::new("hk-tree-contents");
        run(&tmp.0, &["init", "-q", "-b", "main"]);
        put(&tmp.0.join(".gitignore"), "target/\n");
        put(&tmp.0.join("tracked"), "first");
        run(&tmp.0, &["add", "."]);
        run(&tmp.0, &["commit", "-qm", "first"]);
        run(&tmp.0, &["worktree", "add", "-q", "-b", "feature", "checkout"]);
        let tree = tmp.0.join("checkout");
        Some((tmp, tree))
    }

    fn age(path: &Path) {
        if path.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                age(&entry.unwrap().path());
            }
        }
        date(path, std::time::SystemTime::now() - super::super::REST * 2);
    }

    fn date(path: &Path, at: std::time::SystemTime) {
        let mut options = fs::OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};
            options.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        #[cfg(not(windows))]
        options.read(true);
        options.open(path).unwrap().set_modified(at).unwrap();
    }

    #[test]
    fn a_date_in_the_future_keeps_the_tree_with_its_own_reason() {
        let Some((_tmp, tree)) = fixture() else { return };
        age(&tree);
        inspect(&tree, &|| false).unwrap();
        date(&tree.join("tracked"), std::time::SystemTime::now() + super::super::REST * 2);
        let why = inspect(&tree, &|| false).unwrap_err();
        assert!(why.contains("future") && why.contains("tracked") && !why.contains("24 hours"), "{why}");
    }

    #[test]
    fn a_changed_file_with_its_old_size_and_time_stays() {
        let Some((_tmp, tree)) = fixture() else { return };
        age(&tree);
        inspect(&tree, &|| false).unwrap();
        let file = tree.join("tracked");
        let old = fs::metadata(&file).unwrap();
        put(&file, "other");
        date(&file, old.modified().unwrap());
        let new = fs::metadata(&file).unwrap();
        assert_eq!((new.len(), new.modified().unwrap()), (old.len(), old.modified().unwrap()));
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), differs("tracked"));
    }

    #[test]
    fn autocrlf_checkout_is_kept_with_a_conversion_explanation() {
        let Some((_tmp, tree)) = fixture() else { return };
        run(&tree, &["config", "core.autocrlf", "true"]);
        let file = tree.join(".gitignore");
        fs::remove_file(&file).unwrap();
        run(&tree, &["-c", "core.autocrlf=true", "checkout", "--", ".gitignore"]);
        assert_eq!(fs::read(&file).unwrap(), b"target/\r\n");
        age(&tree);
        let why = inspect(&tree, &|| false).unwrap_err();
        assert!(why.contains("line endings") && why.contains("checkout"), "{why}");
        assert_eq!(fs::read(&file).unwrap(), b"target/\r\n");
        // Any other difference is named, also when it comes after a converted file.
        put(&tree.join("tracked"), "other");
        age(&tree);
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), differs("tracked"));
        put(&tree.join("tracked"), "first");
        put(&tree.join("draft"), "mine");
        age(&tree);
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), untracked("draft"));
        fs::remove_file(tree.join("draft")).unwrap();
        put(&file, "edited/\r\n");
        age(&tree);
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), differs(".gitignore"));
    }

    fn differs(name: &str) -> String {
        format!("A tracked file differs from the commit: \u{201c}{name}\u{201d}.")
    }

    fn untracked(name: &str) -> String {
        format!("It holds a file that Git does not track: \u{201c}{name}\u{201d}.")
    }

    #[test]
    fn cancellation_stops_a_blob_read_between_chunks() {
        let tmp = TempDir::new("hk-cancel-blob");
        let file = tmp.0.join("large");
        fs::write(&file, vec![b'x'; 4 * 65536]).unwrap();
        let polls = std::cell::Cell::new(0);
        let stop = || {
            polls.set(polls.get() + 1);
            polls.get() >= 2
        };
        let error = matches_blob(&file, &"0".repeat(40), false, false, &stop).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(polls.get(), 2);
    }

    #[test]
    fn only_resting_clean_trees_name_every_ignored_file() {
        let Some((_tmp, tree)) = fixture() else { return };
        put(&tree.join("target/z"), "keep");
        put(&tree.join("target/a b"), "keep");
        assert!(inspect(&tree, &|| false).unwrap_err().contains("24 hours"));
        age(&tree);
        assert_eq!(inspect(&tree, &|| false).unwrap(), [PathBuf::from("target/a b"), PathBuf::from("target/z")]);
        put(&tree.join("target/a b"), "recent");
        let why = inspect(&tree, &|| false).unwrap_err();
        let when = crate::clock::local_minute(fs::metadata(tree.join("target/a b")).unwrap().modified().unwrap());
        assert!(why.contains("24 hours") && why.contains("a b\u{201d}") && why.contains(&when), "{why}");
        put(&tree.join("draft"), "user work");
        age(&tree);
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), untracked("draft"));
        put(&tree.join("more"), "user work");
        age(&tree);
        let why = inspect(&tree, &|| false).unwrap_err();
        assert!(why.contains("2 files that Git does not track, the first is \u{201c}draft\u{201d}"), "{why}");
        fs::remove_file(tree.join("more")).unwrap();
        run(&tree, &["add", "draft"]);
        age(&tree);
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), uncommitted("draft"));
        run(&tree, &["rm", "-q", "--cached", "draft"]);
        fs::remove_file(tree.join("draft")).unwrap();
        fs::remove_file(tree.join("tracked")).unwrap();
        age(&tree);
        assert!(inspect(&tree, &|| false).unwrap_err().contains("missing: \u{201c}tracked\u{201d}"));
    }

    #[test]
    fn a_late_edit_or_backdated_addition_keeps_the_tree() {
        let Some((_tmp, tree)) = fixture() else { return };
        age(&tree);
        let before = inventory(&tree, &|| false).unwrap();
        put(&tree.join("tracked"), "other");
        assert!(unchanged(&tree, &before, &|| false).is_err());
        put(&tree.join("target/late"), "ignored");
        age(&tree);
        assert!(unchanged(&tree, &before, &|| false).unwrap_err().contains("changed during"));
    }

    #[test]
    fn hidden_index_changes_and_a_same_length_edit_stay() {
        let Some((_tmp, tree)) = fixture() else { return };
        age(&tree);
        assert!(inspect(&tree, &|| false).unwrap().is_empty());
        for flag in ["assume-unchanged", "skip-worktree"] {
            run(&tree, &["update-index", &format!("--{flag}"), "tracked"]);
            let why = inspect(&tree, &|| false).unwrap_err();
            assert_eq!(why, "Git is told not to look for changes in \u{201c}tracked\u{201d}.");
            run(&tree, &["update-index", &format!("--no-{flag}"), "tracked"]);
        }
        put(&tree.join("tracked"), "other");
        age(&tree);
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), differs("tracked"));
        run(&tree, &["config", "filter.test.clean", "touch ran"]);
        assert!(inspect(&tree, &|| false).unwrap_err().contains("filters"));
        assert!(!tree.join("ran").exists());
    }

    #[test]
    fn repositories_below_ignored_output_and_unprintable_or_long_lists_stay() {
        let Some((_tmp, tree)) = fixture() else { return };
        for i in 0..51 {
            put(&tree.join(format!("target/{i}")), "ignored");
        }
        age(&tree);
        let why = inspect(&tree, &|| false).unwrap_err();
        assert!(why.contains("Too many") && why.contains("51, all of them in \u{201c}target\u{201d}"), "{why}");
        assert!(why.ends_with("The limit is 50."), "{why}");
        assert!(!readable("target/\u{202e}exe"));
        assert!(!readable("target/first\nsecond"));
        run(&tree, &["init", "-q", "--bare", "target/deep/bare"]);
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), repository(Path::new("target/deep/bare")));
        put(&tree.join("target/.git"), "gitdir: outside");
        assert_eq!(inspect(&tree, &|| false).unwrap_err(), repository(Path::new("target")));
    }

    #[test]
    fn the_folder_most_ignored_files_are_in_is_the_outermost_one_git_does_not_track() {
        let tracked = ["", "app"].map(PathBuf::from).into();
        let deep = |k: usize| PathBuf::from(format!("app/out/{}/{k}", k % 2));
        let mut ignored: BTreeSet<PathBuf> = (0..60).map(deep).chain([PathBuf::from(".env")]).collect();
        let why = too_many(&ignored, &tracked).unwrap();
        let folder = quoted(Path::new("app/out"));
        assert!(why.contains(&format!("61, 60 of them in {folder}. The limit is 50.")), "{why}");
        ignored = (0..50).map(deep).collect();
        assert_eq!(too_many(&ignored, &tracked), None);
        ignored.insert(PathBuf::from("x".repeat(MOST_CHARS)));
        ignored.remove(&deep(0));
        assert!(too_many(&ignored, &tracked).unwrap().contains("3000 characters"));
    }

    #[test]
    fn a_tracked_symbolic_link_is_named() {
        let Some((_tmp, tree)) = fixture() else { return };
        run(&tree, &["config", "core.symlinks", "false"]);
        // Where Git makes no links, it writes a plain file.
        run(&tree, &["update-index", "--add", "--cacheinfo", &format!("120000,{},pointer", blob(&tree))]);
        run(&tree, &["commit", "-qm", "link"]);
        run(&tree, &["checkout", "--", "pointer"]);
        age(&tree);
        let why = inspect(&tree, &|| false).unwrap_err();
        assert!(why.contains("symbolic link") && why.contains("\u{201c}pointer\u{201d}"), "{why}");
    }

    fn blob(tree: &Path) -> String {
        let mut git = git_command();
        git.arg("-C").arg(tree).args(["rev-parse", "HEAD:tracked"]);
        git_output(&mut git).unwrap().trim().to_owned()
    }
}
