//! A linked checkout must still belong to this repository, and no history may depend on
//! its private Git directory. Leave the registration in place so a restore can use it.
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Error, Read as _, Result};
use std::path::{Path, PathBuf};

use super::super::{
    ONLY_BRANCHES, SQUASHED, check_path, git_checked, holding, listed_worktrees_checked, merge_refs, not_merged,
    short_refs,
};
use super::quoted;
use crate::util::{dir_id, open_regular_file, path_file_id, read_regular_bounded};

const LOG_LIMIT: usize = 1024 * 1024;
const MOST_IDS: usize = 1024;

/// What a worktree that can go is, by Git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Checked {
    /// The registration's identity, with the branch and the commit.
    pub key: String,
    pub branch: String,
    pub commit: String,
    /// The branch that holds the commit, as shown.
    pub merged_into: String,
}

/// Why a worktree stays, in whole sentences of ours. Any other error is what Git or the system said.
#[derive(Debug)]
struct Reason(String);

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Reason {}

pub(super) fn reason(text: impl Into<String>) -> Error {
    Error::other(Reason(text.into()))
}

pub(super) fn said(e: Error) -> String {
    if e.get_ref().is_some_and(|own| own.is::<Reason>()) {
        e.to_string()
    } else {
        format!("Git could not confirm that this worktree can go ({e}).")
    }
}

pub(super) fn verify(repo: &Path, path: &Path, cancelled: &dyn Fn() -> bool) -> std::result::Result<Checked, String> {
    inspect(repo, path, || Ok(()), cancelled).map_err(said)
}

fn proceed(cancelled: &dyn Fn() -> bool) -> Result<()> {
    super::check_cancelled(cancelled).map_err(reason)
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

/// Nothing named `name` lies in the repository's Git directory: a lock, or history cut short.
fn absent(common: &Path, name: &str) -> Result<()> {
    match fs::symlink_metadata(common.join(name)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) if name.ends_with(".lock") => Err(locked(name, "the repository's Git directory")),
        Ok(_) => Err(reason(format!(
            "The repository's history is cut short or altered by {} in its Git directory.",
            quoted(Path::new(name))
        ))),
    }
}

fn locked(name: &str, place: &str) -> Error {
    let name = quoted(Path::new(name));
    reason(format!("A Git command is running, or one crashed and left its lock: {name} in {place}."))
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
) -> Result<Checked> {
    proceed(cancelled)?;
    let text = |file: &Path, limit| read_text(file, limit, cancelled);
    let git = |dir: &Path, args: &[&str]| git_checked(dir, args, cancelled);
    let common = repo.join(".git");
    let marker = path.join(".git");
    let (admin, registration, back) = linked(repo, path, cancelled)?;
    let backlink = admin.join("gitdir");
    let list = listed_worktrees_checked(repo, cancelled)?;
    let base = list[0].branch.as_deref().ok_or_else(|| {
        reason("The main checkout is on no branch, so Switch cannot tell whether this one is merged.")
    })?;
    let mut matching = list.iter().skip(1).filter(|item| item.path == path);
    let tree = matching.next().ok_or_else(|| Error::other("Git no longer lists this worktree"))?;
    if matching.next().is_some() || tree.locked || tree.prunable {
        return Err(Error::other("the worktree is locked, prunable or listed twice"));
    }
    let branch = tree.branch.as_deref().ok_or_else(|| reason(format!("It is on no branch. {ONLY_BRANCHES}")))?;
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
            absent(&common, name)?;
        }
        for name in [base, branch] {
            absent(&common, &format!("refs/heads/{name}.lock"))?;
        }
        history(&admin, head, cancelled)
    };
    let commits = private()?;
    // Never use a replacement commit to prove reachability. Remote-tracking branches are
    // the same evidence of a push as in the list. No fetch or network access here.
    let refs = merge_refs(repo, base, cancelled)?;
    let merged_into = holding(repo, head, &refs, cancelled)?
        .map(|name| short_refs(std::slice::from_ref(name)).concat())
        .ok_or_else(|| reason(format!("{}. {SQUASHED}", not_merged(&short_refs(&refs)))))?;
    if holding(repo, head, &["--remotes".to_owned()], cancelled)?.is_none() {
        return Err(reason("It has commits that are on no remote."));
    }
    let unnamed = unnamed(repo, &commits, cancelled)?;
    let (logged, unread) = in_branch_logs(repo, &common, branch, &unnamed, cancelled)?;
    let mut lost = unnamed.difference(&logged);
    if let Some(first) = lost.next() {
        let count = lost.count() + 1;
        let (commits, are, them) = if count == 1 { ("commit", "is", "it") } else { ("commits", "are", "them") };
        let first = &first[..9];
        return Err(reason(match unread {
            Some(name) => format!(
                "{count} {commits} in this worktree's reflog {are} in no branch, the first is {first}, and the \
                 reflog of branch {} cannot be read.",
                quoted(Path::new(&name))
            ),
            None => format!(
                "{count} {commits} {are} only in this worktree's reflog, the first is {first}. Give {them} a branch \
                 if you still need {them}."
            ),
        }));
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
        || in_branch_logs(repo, &common, branch, &unnamed, cancelled)?.0 != unnamed
    {
        return Err(Error::other("the checkout changed during the history check"));
    }
    let unknown = || Error::other("could not identify the registration");
    let identity = [dir_id(&common), dir_id(&admin), path_file_id(&marker), path_file_id(&backlink)]
        .map(|id| id.map(|i| i.key()).ok_or_else(unknown))
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    proceed(cancelled)?;
    Ok(Checked {
        key: format!("{identity:?} {admin:?} {base:?} {branch:?} {head}"),
        branch: branch.to_owned(),
        commit: (*head).to_owned(),
        merged_into,
    })
}

/// Lower case only, as Git writes them: they are compared with what Git prints.
fn object(value: &str, n: usize) -> bool {
    matches!(n, 40 | 64) && value.len() == n && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Those of `ids` that no branch, tag or remote-tracking branch holds.
fn unnamed(repo: &Path, ids: &BTreeSet<String>, cancelled: &dyn Fn() -> bool) -> Result<BTreeSet<String>> {
    let mut unnamed = BTreeSet::new();
    let ids = ids.iter().map(String::as_str).collect::<Vec<_>>();
    for batch in ids.chunks(128) {
        proceed(cancelled)?;
        let list = |first: &[&str], known: &[&str]| {
            let mut args = vec!["--no-replace-objects", "rev-list"];
            args.extend_from_slice(first);
            args.extend_from_slice(batch);
            args.extend(["--not", "--branches", "--tags", "--remotes"]);
            args.extend_from_slice(known);
            args.push("--");
            git_checked(repo, &args, cancelled)
        };
        let commits = list(&[], &[])?;
        let commits = commits.lines().collect::<BTreeSet<_>>();
        if commits.is_empty() {
            continue;
        }
        let own = batch.iter().copied().filter(|id| commits.contains(id)).collect::<Vec<_>>();
        // Every other commit found has to lie behind one of these; an id can also name a tag.
        if !list(&["-1"], &own)?.is_empty() {
            return Err(Error::other("the worktree's reflog names something other than commits"));
        }
        unnamed.extend(own.into_iter().map(str::to_owned));
    }
    Ok(unnamed)
}

/// Those of `wanted` that the reflog of a branch which still exists names too, so that they are
/// there after the worktree and its own log are gone. An amended or rebased commit is one. Also the
/// first branch whose log could not be read, which proves nothing.
fn in_branch_logs(
    repo: &Path,
    common: &Path,
    own: &str,
    wanted: &BTreeSet<String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(BTreeSet<String>, Option<String>)> {
    let (mut found, mut unread) = (BTreeSet::new(), None);
    let Some(length) = wanted.first().map(String::len) else { return Ok((found, unread)) };
    let names = git_checked(repo, &["for-each-ref", "--format=%(refname)", "refs/heads/"], cancelled)?;
    let mut names = names.lines().filter_map(|name| name.strip_prefix("refs/heads/")).collect::<Vec<_>>();
    names.sort_by_key(|name| *name != own);
    for name in names {
        proceed(cancelled)?;
        if found.len() == wanted.len() {
            break;
        }
        let log = common.join("logs/refs/heads").join(name);
        match read_text(&log, LOG_LIMIT, cancelled).and_then(|text| logged(&text, length)) {
            Ok(ids) => found.extend(ids.into_iter().filter(|id| wanted.contains(id))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                unread.get_or_insert_with(|| name.to_owned());
            }
        }
    }
    proceed(cancelled)?;
    Ok((found, unread))
}

/// Both sides of every update in a reflog. Git's displayed reflog omits the oldest old id and can
/// silently ignore malformed entries. Git leaves an empty file once every entry expired.
fn logged(log: &str, length: usize) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    let invalid = || Error::other("it is damaged");
    if !log.is_empty() && !log.ends_with('\n') {
        return Err(invalid());
    }
    for line in log.lines() {
        let mut fields = line.splitn(3, ' ');
        let old = fields.next().ok_or_else(invalid)?;
        let new = fields.next().ok_or_else(invalid)?;
        if fields.next().is_none_or(str::is_empty) || !object(old, length) || !object(new, length) {
            return Err(invalid());
        }
        // A branch rename may log deletion followed by creation. The all-zero id on
        // either side denotes an absent ref. Every actual commit still needs checking.
        let absent = |id: &str| id.bytes().all(|b| b == b'0');
        if absent(old) && absent(new) {
            return Err(invalid());
        }
        ids.extend([old, new].into_iter().filter(|id| !absent(id)).map(str::to_owned));
    }
    Ok(ids)
}

// Recognise only the plain files layout we know. This keeps interrupted rebases, bisects,
// merges, private refs, locks and future Git operations without guessing their names.
fn history(admin: &Path, head: &str, cancelled: &dyn Fn() -> bool) -> Result<BTreeSet<String>> {
    proceed(cancelled)?;
    let text = |file: &Path, limit| read_text(file, limit, cancelled);
    let mut ids = BTreeSet::new();
    let unknown = |name: &Path| {
        if name.extension().is_some_and(|end| end == "lock") {
            return locked(&name.to_string_lossy(), "the worktree's Git directory");
        }
        reason(format!(
            "An unfinished Git operation, or a file Switch does not know, is in the worktree's Git directory: {}.",
            quoted(name)
        ))
    };
    for item in fs::read_dir(admin)? {
        proceed(cancelled)?;
        let item = item?;
        let path = item.path();
        check_path(&path)?;
        let own = item.file_name();
        let own = Path::new(&own);
        match own.to_str() {
            Some("HEAD" | "gitdir" | "commondir" | "index" | "COMMIT_EDITMSG" | "FETCH_HEAD")
                if item.file_type()?.is_file() => {}
            // Git rerere can leave an empty record after all conflicts have gone.
            Some("MERGE_RR") if item.file_type()?.is_file() => {
                read_regular_bounded(&path, 0).map_err(|_| unknown(own))?;
            }
            Some("ORIG_HEAD") => {
                ids.insert(text(&path, 128)?.trim_end().to_owned());
            }
            Some("refs") if fs::read_dir(&path)?.next().is_none() => {}
            Some("logs") => {
                for log in fs::read_dir(path)? {
                    proceed(cancelled)?;
                    let log = log?.file_name();
                    if log != "HEAD" {
                        return Err(unknown(&own.join(log)));
                    }
                }
            }
            _ => return Err(unknown(own)),
        }
    }
    if ids.iter().any(|id| !object(id, head.len())) {
        return Err(reason("\u{201c}ORIG_HEAD\u{201d} in the worktree's Git directory names no commit."));
    }
    match text(&admin.join("logs/HEAD"), LOG_LIMIT).and_then(|log| logged(&log, head.len())) {
        Ok(log) => ids.extend(log),
        Err(e) => {
            proceed(cancelled)?;
            return Err(reason(format!("This worktree's reflog cannot be read ({e}).")));
        }
    }
    if ids.len() > MOST_IDS {
        return Err(reason(format!(
            "This worktree's reflog names {} commits, and Switch checks at most {MOST_IDS}.",
            ids.len()
        )));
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

    /// `repo`'s `main` with `origin/main` as its upstream, and a worktree on `topic`.
    fn followed(t: &TempDir) -> Option<(PathBuf, PathBuf)> {
        let main = repo(&t.0)?;
        let tree = main.with_file_name("tree");
        run(&main, &["config", "remote.origin.url", "nowhere"]);
        run(&main, &["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]);
        run(&main, &["config", "branch.main.remote", "origin"]);
        run(&main, &["config", "branch.main.merge", "refs/heads/main"]);
        run(&main, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        run(&main, &["worktree", "add", "-qb", "topic", tree.to_str().unwrap()]);
        Some((main, tree))
    }

    #[test]
    fn a_branch_merged_only_upstream_counts_and_one_merged_nowhere_does_not() {
        let t = TempDir::new("hk-upstream");
        let Some((main, tree)) = followed(&t) else { return };
        run(&tree, &["commit", "-q", "--allow-empty", "-m", "merged on the server"]);
        run(&main, &["update-ref", "refs/remotes/origin/topic", "topic"]);
        let why = verify(&main, &tree, &|| false).unwrap_err();
        assert!(why.contains("not in origin/main or main") && why.contains("squash"), "{why}");
        run(&main, &["update-ref", "refs/remotes/origin/main", "topic"]);
        assert_eq!(verify(&main, &tree, &|| false).unwrap().merged_into, "origin/main");
        // Another remote branch is no base, and an upstream that is gone is none either.
        run(&main, &["config", "--unset", "branch.main.merge"]);
        assert!(verify(&main, &tree, &|| false).is_err());
        run(&main, &["config", "branch.main.merge", "refs/heads/main"]);
        verify(&main, &tree, &|| false).unwrap();
        run(&main, &["update-ref", "-d", "refs/remotes/origin/main"]);
        assert!(verify(&main, &tree, &|| false).is_err());
    }

    #[test]
    fn an_amended_commit_goes_only_while_the_log_of_a_living_branch_has_it() {
        let t = TempDir::new("hk-amended");
        let Some((main, tree)) = followed(&t) else { return };
        run(&tree, &["commit", "-q", "--allow-empty", "-m", "first try"]);
        let old = run(&tree, &["rev-parse", "HEAD"]);
        run(&tree, &["commit", "-q", "--allow-empty", "--amend", "-m", "second try"]);
        run(&main, &["merge", "-q", "--ff-only", "topic"]);
        run(&main, &["update-ref", "refs/remotes/origin/main", "topic"]);
        verify(&main, &tree, &|| false).unwrap();
        // The same commit, once no branch's log names it.
        let log = main.join(".git/logs/refs/heads/topic");
        let whole = fs::read_to_string(&log).unwrap();
        put(&log, "");
        let why = verify(&main, &tree, &|| false).unwrap_err();
        assert!(why.contains("1 commit is only in this worktree's reflog") && why.contains(&old[..9]), "{why}");
        // A damaged or unreadable log proves nothing.
        put(&log, &format!("{whole}no log line\n"));
        assert!(verify(&main, &tree, &|| false).is_err());
        fs::remove_file(&log).unwrap();
        fs::create_dir(&log).unwrap();
        assert!(verify(&main, &tree, &|| false).is_err());
        fs::remove_dir(&log).unwrap();
        // Nor does what is left of a deleted branch's log.
        put(&main.join(".git/logs/refs/heads/deleted"), &whole);
        assert!(whole.contains(old.trim()) && verify(&main, &tree, &|| false).is_err());
        put(&log, &whole);
        verify(&main, &tree, &|| false).unwrap();
    }

    /// Its log can lose the commit while the files are looked at.
    #[test]
    fn a_branch_log_that_is_cleared_during_the_check_keeps_the_tree() {
        let t = TempDir::new("hk-log-cleared");
        let Some((main, tree)) = followed(&t) else { return };
        run(&tree, &["commit", "-q", "--allow-empty", "-m", "first try"]);
        run(&tree, &["commit", "-q", "--allow-empty", "--amend", "-m", "second try"]);
        run(&main, &["update-ref", "refs/remotes/origin/main", "topic"]);
        verify(&main, &tree, &|| false).unwrap();
        let clear = || {
            put(&main.join(".git/logs/refs/heads/topic"), "");
            Ok(())
        };
        let why = inspect(&main, &tree, clear, &|| false).unwrap_err().to_string();
        assert!(why.contains("during the history check"), "{why}");
    }

    #[test]
    fn what_is_in_the_way_is_named() {
        let t = TempDir::new("hk-named");
        let Some((main, tree)) = followed(&t) else { return };
        let common = main.join(".git");
        let own = common.join("worktrees/tree");
        for (file, words) in [
            (own.join("index.lock"), ["index.lock", "crashed"]),
            (own.join("MERGE_HEAD"), ["MERGE_HEAD", "unfinished"]),
            (common.join("packed-refs.lock"), ["packed-refs.lock", "crashed"]),
            (common.join("shallow"), ["shallow", "cut short"]),
        ] {
            put(&file, "");
            // An empty `shallow` is no fault to Git itself.
            let why = verify(&main, &tree, &|| false).unwrap_err();
            assert!(words.iter().all(|word| why.contains(word)) && why.ends_with('.'), "{why}");
            fs::remove_file(&file).unwrap();
        }
        verify(&main, &tree, &|| false).unwrap();
        run(&tree, &["checkout", "-q", "--detach"]);
        assert!(verify(&main, &tree, &|| false).unwrap_err().starts_with("It is on no branch."));
    }

    #[test]
    fn a_commit_of_a_deleted_branch_keeps_the_tree() {
        let t = TempDir::new("hk-deleted-branch");
        let Some((main, tree)) = followed(&t) else { return };
        run(&tree, &["switch", "-qc", "aside"]);
        run(&tree, &["commit", "-q", "--allow-empty", "-m", "only here"]);
        run(&tree, &["switch", "-q", "topic"]);
        verify(&main, &tree, &|| false).unwrap();
        run(&main, &["branch", "-qD", "aside"]);
        assert!(verify(&main, &tree, &|| false).unwrap_err().contains("reflog"));
    }

    #[test]
    fn an_expired_log_holds_nothing_and_a_damaged_or_missing_one_keeps_the_tree() {
        let t = TempDir::new("hk-empty-log");
        let Some((main, tree)) = followed(&t) else { return };
        let log = main.join(".git/worktrees/tree/logs/HEAD");
        let whole = fs::read_to_string(&log).unwrap();
        put(&log, "");
        verify(&main, &tree, &|| false).unwrap();
        for damaged in ["\n", "no log line\n", whole.trim_end()] {
            put(&log, damaged);
            assert!(verify(&main, &tree, &|| false).is_err(), "{damaged:?}");
        }
        let line = |n: usize| format!("{n:040x} {:040x} t <t@example.invalid> 0 +0000\tx\n", n + 1);
        // One more is in `ORIG_HEAD`, which `git worktree add` writes.
        put(&log, &(1..1099).map(line).collect::<String>());
        let why = verify(&main, &tree, &|| false).unwrap_err();
        assert!(why.contains("1100 commits") && why.contains("at most 1024"), "{why}");
        fs::remove_file(&log).unwrap();
        assert!(verify(&main, &tree, &|| false).is_err());
        fs::create_dir(&log).unwrap();
        assert!(verify(&main, &tree, &|| false).is_err());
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
