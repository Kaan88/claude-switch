//! A linked checkout must still belong to this repository, and no history may depend on
//! its private Git directory. Leave the registration in place so a restore can use it.
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Error, Read as _, Result};
use std::path::{Path, PathBuf};

use super::super::{check_path, git_checked, listed_worktrees_checked};
use crate::util::{dir_id, open_regular_file, path_file_id, read_regular_bounded};

pub(super) fn verify(repo: &Path, path: &Path, cancelled: &dyn Fn() -> bool) -> std::result::Result<String, String> {
    inspect(repo, path, || Ok(()), cancelled)
        .map_err(|e| format!("Git could not confirm that this worktree can go ({e})."))
}

fn proceed(cancelled: &dyn Fn() -> bool) -> Result<()> {
    super::check_cancelled(cancelled).map_err(Error::other)
}

fn read_text(path: &Path, limit: usize, cancelled: &dyn Fn() -> bool) -> Result<String> {
    proceed(cancelled)?;
    check_path(path)?;
    let mut file = open_regular_file(path)?;
    let mut bytes = Vec::new();
    let mut chunk = [0; 16384];
    loop {
        proceed(cancelled)?;
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return String::from_utf8(bytes).map_err(Error::other);
        }
        if bytes.len() + n > limit {
            return Err(Error::other("Git record exceeds its size limit"));
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
}

fn absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(Error::other("Git has a lock or special history")),
    }
}

fn same(actual: &Path, expected: &Path) -> Result<()> {
    check_path(actual)?;
    check_path(expected)?;
    if fs::canonicalize(actual)? != fs::canonicalize(expected)? {
        return Err(Error::other("the registration points somewhere else"));
    }
    Ok(())
}

/// Even a stale listing can name a directory now belonging to the main checkout.
/// Require both the linked marker and the admin directory's backlink.
pub(super) fn linked(repo: &Path, path: &Path, cancelled: &dyn Fn() -> bool) -> Result<(PathBuf, String, String)> {
    let text = |file: &Path, limit| read_text(file, limit, cancelled);
    let common = repo.join(".git");
    let marker = path.join(".git");
    check_path(&common)?;
    let registration = text(&marker, 65536)?;
    let admin = PathBuf::from(
        registration
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("gitdir: ")
            .ok_or_else(|| Error::other("no worktree registration"))?,
    );
    same(admin.parent().ok_or_else(|| Error::other("no worktree directory"))?, &common.join("worktrees"))?;
    check_path(&admin)?;
    let backlink = admin.join("gitdir");
    let back = text(&backlink, 65536)?;
    same(Path::new(back.trim_end_matches(['\r', '\n'])), &marker)?;
    if text(&admin.join("commondir"), 128)?.trim_end() != "../.." {
        return Err(Error::other("unknown repository layout"));
    }

    Ok((admin, registration, back))
}

pub(super) fn inspect(
    repo: &Path,
    path: &Path,
    after_walk: impl FnOnce() -> Result<()>,
    cancelled: &dyn Fn() -> bool,
) -> Result<String> {
    proceed(cancelled)?;
    let text = |file: &Path, limit| read_text(file, limit, cancelled);
    let git = |dir: &Path, args: &[&str]| git_checked(dir, args, cancelled);
    let common = repo.join(".git");
    let marker = path.join(".git");
    let (admin, registration, back) = linked(repo, path, cancelled)?;
    let backlink = admin.join("gitdir");
    let list = listed_worktrees_checked(repo, cancelled)?;
    let base = list[0].branch.as_deref().ok_or_else(|| Error::other("the main checkout has no branch"))?;
    let mut matching = list.iter().skip(1).filter(|item| item.path == path);
    let tree = matching.next().ok_or_else(|| Error::other("Git no longer lists this worktree"))?;
    if matching.next().is_some() || tree.locked || tree.prunable {
        return Err(Error::other("the worktree is locked, prunable or listed twice"));
    }
    let branch = tree.branch.as_deref().ok_or_else(|| Error::other("the worktree has no branch"))?;
    if !super::contents::readable(branch) || branch == base || !object(&tree.head, tree.head.len()) {
        return Err(Error::other("invalid branch or commit"));
    }
    let here = git(
        path,
        &["rev-parse", "--path-format=absolute", "--show-toplevel", "--absolute-git-dir", "--git-common-dir", "HEAD"],
    )?;
    let fields = here.lines().collect::<Vec<_>>();
    let [top, own, git_dir, head] = fields.as_slice() else {
        return Err(Error::other("unknown Git paths"));
    };
    same(Path::new(top), path)?;
    same(Path::new(own), &admin)?;
    same(Path::new(git_dir), &common)?;
    if *head != tree.head || text(&admin.join("HEAD"), 4096)?.trim_end() != format!("ref: refs/heads/{branch}") {
        return Err(Error::other("the checkout changed"));
    }
    // A walk can take seconds. Check the files and locks on both sides of it, including
    // the private log in case a detached commit was made and the branch restored.
    let private = || {
        for name in ["shallow", "info/grafts", "packed-refs.lock", "config.lock", "HEAD.lock"] {
            absent(&common.join(name))?;
        }
        for name in [base, branch] {
            absent(&common.join(format!("refs/heads/{name}.lock")))?;
        }
        history(&admin, head, cancelled)
    };
    let commits = private()?;
    // Never use a replacement commit to prove reachability. Remote-tracking branches are
    // the same evidence of a push as in the list. No fetch or network access here.
    for into in [format!("refs/heads/{base}"), "--remotes".to_owned()] {
        if !git(repo, &["--no-replace-objects", "rev-list", "-1", head, "--not", &into, "--"])?.is_empty() {
            return Err(Error::other("the branch is not merged and pushed"));
        }
    }
    let ids = commits.iter().map(String::as_str).collect::<Vec<_>>();
    for batch in ids.chunks(128) {
        proceed(cancelled)?;
        let mut args = vec!["--no-replace-objects", "rev-list", "-1"];
        args.extend_from_slice(batch);
        args.extend(["--not", "--branches", "--tags", "--remotes", "--"]);
        if !git(repo, &args)?.is_empty() {
            return Err(Error::other("the worktree's reflog still holds local commits"));
        }
    }
    proceed(cancelled)?;
    after_walk()?;
    proceed(cancelled)?;
    if listed_worktrees_checked(repo, cancelled)? != list
        || text(&marker, 65536)? != registration
        || text(&backlink, 65536)? != back
        || text(&admin.join("commondir"), 128)?.trim_end() != "../.."
        || text(&admin.join("HEAD"), 4096)?.trim_end() != format!("ref: refs/heads/{branch}")
        || private()? != commits
    {
        return Err(Error::other("the checkout changed during the history check"));
    }
    let unknown = || Error::other("could not identify the registration");
    let identity = [dir_id(&common), dir_id(&admin), path_file_id(&marker), path_file_id(&backlink)]
        .map(|id| id.map(|i| i.key()).ok_or_else(unknown))
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    proceed(cancelled)?;
    Ok(format!("{identity:?} {admin:?} {base:?} {branch:?} {head}"))
}

fn object(value: &str, n: usize) -> bool {
    matches!(n, 40 | 64) && value.len() == n && value.bytes().all(|b| b.is_ascii_hexdigit())
}

// Recognise only the plain files layout we know. This keeps interrupted rebases, bisects,
// merges, private refs, locks and future Git operations without guessing their names.
fn history(admin: &Path, head: &str, cancelled: &dyn Fn() -> bool) -> Result<BTreeSet<String>> {
    proceed(cancelled)?;
    let text = |file: &Path, limit| read_text(file, limit, cancelled);
    let mut ids = BTreeSet::new();
    let bad = || Error::other("an unfinished operation or unknown file in the worktree's Git directory");
    for item in fs::read_dir(admin)? {
        proceed(cancelled)?;
        let item = item?;
        let path = item.path();
        check_path(&path)?;
        match item.file_name().to_str() {
            Some("HEAD" | "gitdir" | "commondir" | "index" | "COMMIT_EDITMSG" | "FETCH_HEAD")
                if item.file_type()?.is_file() => {}
            // Git rerere can leave an empty record after all conflicts have gone.
            Some("MERGE_RR") if item.file_type()?.is_file() => {
                read_regular_bounded(&path, 0)?;
            }
            Some("ORIG_HEAD") => {
                ids.insert(text(&path, 128)?.trim_end().to_owned());
            }
            Some("refs") if fs::read_dir(&path)?.next().is_none() => {}
            Some("logs") => {
                for log in fs::read_dir(path)? {
                    proceed(cancelled)?;
                    if log?.file_name() != "HEAD" {
                        return Err(bad());
                    }
                }
            }
            _ => return Err(bad()),
        }
    }
    // Read both sides of every update. Git's displayed reflog omits the oldest old id
    // and can silently ignore malformed entries.
    let log = text(&admin.join("logs/HEAD"), 1024 * 1024)?;
    let invalid = || Error::other("incomplete worktree reflog");
    if log.is_empty() || !log.ends_with('\n') {
        return Err(invalid());
    }
    for line in log.lines() {
        proceed(cancelled)?;
        let mut fields = line.splitn(3, ' ');
        let old = fields.next().ok_or_else(invalid)?;
        let new = fields.next().ok_or_else(invalid)?;
        if fields.next().is_none_or(str::is_empty) || !object(old, head.len()) || !object(new, head.len()) {
            return Err(invalid());
        }
        // A branch rename may log deletion followed by creation. The all-zero id on
        // either side denotes an absent ref. Every actual commit still needs checking.
        let absent = |id: &str| id.bytes().all(|b| b == b'0');
        if absent(old) && absent(new) {
            return Err(invalid());
        }
        for id in [old, new] {
            if !absent(id) {
                ids.insert(id.to_owned());
            }
        }
    }
    if ids.iter().any(|id| !object(id, head.len())) || ids.len() > 1024 {
        return Err(invalid());
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::housekeeping::tests::{repo, run};
    use crate::util::testing::{TempDir, put};

    #[test]
    fn a_clean_branch_needs_a_remote_and_an_unchanged_unlocked_registration() {
        let t = TempDir::new("hk-registered");
        let Some(main) = repo(&t.0) else { return };
        let tree = main.with_file_name("tree");
        run(&main, &["worktree", "add", "-qb", "topic", tree.to_str().unwrap()]);
        assert!(verify(&main, &tree, &|| false).is_err());
        run(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let first = verify(&main, &tree, &|| false).unwrap();
        run(&tree, &["branch", "-m", "renamed"]);
        assert_ne!(first, verify(&main, &tree, &|| false).unwrap());
        run(&main, &["worktree", "lock", tree.to_str().unwrap()]);
        assert!(verify(&main, &tree, &|| false).is_err());
        run(&main, &["worktree", "unlock", tree.to_str().unwrap()]);
        let admin = main.join(".git/worktrees/tree");
        put(&admin.join("rebase-merge/head-name"), "refs/heads/renamed\n");
        assert!(verify(&main, &tree, &|| false).is_err());
        fs::remove_dir_all(admin.join("rebase-merge")).unwrap();
        assert!(verify(&main, &tree, &|| false).is_ok());
        put(&admin.join("gitdir"), &format!("{}\n", main.join(".git").display()));
        assert!(verify(&main, &tree, &|| false).is_err());
    }

    #[test]
    fn only_an_empty_regular_merge_rr_is_harmless() {
        let t = TempDir::new("hk-rerere");
        let Some(main) = repo(&t.0) else { return };
        let tree = main.with_file_name("tree");
        run(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        run(&main, &["worktree", "add", "-qb", "topic", tree.to_str().unwrap()]);
        let marker = main.join(".git/worktrees/tree/MERGE_RR");
        let clean = verify(&main, &tree, &|| false).unwrap();
        put(&marker, "");
        assert_eq!(verify(&main, &tree, &|| false).unwrap(), clean);
        put(&marker, "pending");
        assert!(verify(&main, &tree, &|| false).is_err());
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        assert!(verify(&main, &tree, &|| false).is_err());
        fs::remove_dir(&marker).unwrap();
        let empty = main.join("empty");
        put(&empty, "");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&empty, &marker).unwrap();
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_file(&empty, &marker) {
            assert!(matches!(e.raw_os_error(), Some(1314)), "{e}");
            return;
        }
        assert!(verify(&main, &tree, &|| false).is_err());
    }

    #[test]
    fn cancellation_after_the_history_walk_prevents_a_successful_check() {
        let t = TempDir::new("hk-cancel-registration");
        let Some(main) = repo(&t.0) else { return };
        let tree = main.with_file_name("tree");
        run(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        run(&main, &["worktree", "add", "-qb", "topic", tree.to_str().unwrap()]);
        let stop = std::cell::Cell::new(false);
        let result = inspect(
            &main,
            &tree,
            || {
                stop.set(true);
                Ok(())
            },
            &|| stop.get(),
        );
        assert!(stop.get());
        assert!(result.is_err());
    }

    #[test]
    fn a_change_during_the_history_walk_stops_the_move() {
        let t = TempDir::new("hk-during-history");
        let Some(main) = repo(&t.0) else { return };
        let tree = main.with_file_name("tree");
        run(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        run(&main, &["worktree", "add", "-qb", "topic", tree.to_str().unwrap()]);
        verify(&main, &tree, &|| false).unwrap();
        let changed = inspect(
            &main,
            &tree,
            || {
                run(&tree, &["checkout", "-q", "--detach"]);
                run(&tree, &["commit", "-q", "--allow-empty", "-m", "private"]);
                run(&tree, &["checkout", "-q", "topic"]);
                Ok(())
            },
            &|| false,
        );
        assert!(changed.unwrap_err().to_string().contains("during the history check"));
    }

    #[test]
    fn leaving_a_detached_commit_keeps_the_tree_until_that_commit_has_a_branch() {
        let t = TempDir::new("hk-private-log");
        let Some(main) = repo(&t.0) else { return };
        let tree = main.with_file_name("tree");
        run(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        run(&main, &["worktree", "add", "-qb", "topic", tree.to_str().unwrap()]);
        run(&tree, &["checkout", "-q", "--detach"]);
        run(&tree, &["commit", "-q", "--allow-empty", "-m", "private"]);
        let private = run(&tree, &["rev-parse", "HEAD"]);
        run(&tree, &["checkout", "-q", "topic"]);
        assert!(verify(&main, &tree, &|| false).unwrap_err().contains("reflog"));
        run(&main, &["branch", "saved", private.trim()]);
        verify(&main, &tree, &|| false).unwrap();
        run(&tree, &["commit", "-q", "--allow-empty", "-m", "not merged"]);
        run(&main, &["update-ref", "refs/remotes/origin/topic", "topic"]);
        assert!(verify(&main, &tree, &|| false).is_err());
    }
}
