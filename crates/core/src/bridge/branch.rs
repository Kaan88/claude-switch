//! The Git branch a job ran on. The bridge does not write it down, and a job's folder may be on
//! another branch by the time anyone looks, so it is read from the checkout's own log of `HEAD`:
//! today's branch, with every switch since the job started undone. Git is not run, and paths
//! outside the local fixed volumes are refused (`grouping::repository`).

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The most of a checkout's `HEAD` log read; its newest lines are kept.
const LOG: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    /// The repository: its shared Git directory, as a comparable key.
    pub repo: String,
    /// `None` while `HEAD` was detached.
    pub name: Option<String>,
    /// When the branch was made (seconds since 1970), when its own log still says so: a name used
    /// again later is another branch.
    pub created_s: Option<u64>,
    /// What this worktree was on when the job started, when the log reaches that far.
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub worktree: Option<String>,
}

impl Branch {
    /// Whether jobs that started at `mine_s` and `theirs_s` ran on one and the same named branch.
    pub fn same(&self, mine_s: u64, other: &Self, theirs_s: u64) -> bool {
        let born = self.created_s.max(other.created_s).unwrap_or(0);
        self.name.is_some() && self.name == other.name && self.repo == other.repo && mine_s >= born && theirs_s >= born
    }
}

struct Entry<'a> {
    from_nothing: bool,
    at_s: u64,
    message: &'a str,
}

/// `<old> <new> <name> <<mail>> <seconds> <zone>\t<message>`.
fn entry(line: &str) -> Option<Entry<'_>> {
    let (head, message) = line.split_once('\t').unwrap_or((line, ""));
    let old = head.split(' ').next().filter(|sha| sha.len() >= 40)?;
    let at_s = head.rsplit_once("> ")?.1.split(' ').next()?.parse().ok()?;
    Some(Entry { from_nothing: old.bytes().all(|b| b == b'0'), at_s, message })
}

fn is_commit(name: &str) -> bool {
    matches!(name.len(), 40 | 64) && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The branch `HEAD` named at `at_s`, from today's and its log. `None` when the log does not
/// reach back that far (the checkout is newer than the job, or its log was trimmed).
fn head_at(today: Option<String>, log: &str, at_s: u64) -> Option<Option<String>> {
    let mut name = today;
    // A renamed branch goes by its present name in the lines before the renaming too.
    let mut renamed: HashMap<&str, String> = HashMap::new();
    for line in log.lines().rev() {
        let Some(entry) = entry(line) else { continue };
        if entry.at_s <= at_s {
            return Some(name);
        }
        if let Some((from, _)) = entry.message.strip_prefix("checkout: moving from ").and_then(|m| m.split_once(" to "))
        {
            name = (!is_commit(from)).then(|| renamed.get(from).cloned().unwrap_or_else(|| from.to_owned()));
        } else if let Some((old, new)) =
            entry.message.strip_prefix("Branch: renamed refs/heads/").and_then(|m| m.split_once(" to refs/heads/"))
        {
            let new = renamed.get(new).cloned().unwrap_or_else(|| new.to_owned());
            renamed.insert(old, new);
        }
    }
    None
}

/// The branch `folder`'s checkout was on at `at_s` (seconds since 1970). `None` when that cannot
/// be known: no repository, a folder that is gone, a worktree's left-over folder, or a log that
/// does not reach back.
pub fn at(folder: &Path, at_s: u64) -> Option<Branch> {
    let repository = checkout(folder)?;
    let log = repository.head_log(LOG)?;
    let name = head_at(repository.head()?, &log, at_s)?;
    let revision = log
        .lines()
        .rev()
        .find(|line| entry(line).is_some_and(|e| e.at_s <= at_s))
        .and_then(|line| line.split(' ').nth(1))
        .filter(|sha| is_commit(sha))
        .map(str::to_owned);
    let worktree = repository.tree.to_str().map(str::to_owned);
    let created_s = name
        .as_deref()
        .and_then(|name| repository.branch_log_start(name))
        .and_then(|line| entry(&line).filter(|e| e.from_nothing).map(|e| e.at_s))
        // The name was given again after the job: that branch says nothing of the job's.
        .filter(|&created| created <= at_s);
    Some(Branch { repo: super::ledger::folder_key(&repository.common), name, created_s, revision, worktree })
}

/// The repository of `folder`, unless it is what is left of a worktree: the checkout around that
/// is on a branch of its own, which says nothing of the worktree's.
fn checkout(folder: &Path) -> Option<crate::grouping::Repository> {
    crate::grouping::repository(folder).filter(|r| !r.in_lost_worktree())
}

/// The commit `folder`'s checkout is at, by its log of `HEAD`.
pub fn head_commit(folder: &Path) -> Option<String> {
    let log = checkout(folder)?.head_log(16 * 1024)?;
    let sha = log.lines().next_back()?.split(' ').nth(1)?;
    is_commit(sha).then(|| sha.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{TempDir, put};

    const A: &str = "1111111111111111111111111111111111111111";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    fn line(old: &str, at_s: u64, message: &str) -> String {
        format!("{old} {A} A Tester <a@example.com> {at_s} +0300\t{message}\n")
    }

    #[test]
    fn switches_after_the_job_are_undone_and_renames_keep_the_present_name() {
        let log = [
            line(ZERO, 100, "clone: from https://example.com/a > b"),
            line(A, 200, "checkout: moving from main to old/name"),
            line(A, 250, "commit: moving from x to y"),
            line(A, 300, "Branch: renamed refs/heads/old/name to refs/heads/feat/one"),
            line(A, 400, &format!("checkout: moving from feat/one to {A}")),
            line(A, 500, &format!("checkout: moving from {A} to main")),
        ]
        .concat();
        let at = |s| head_at(Some("main".into()), &log, s);
        assert_eq!(at(99), None, "before the checkout existed");
        assert_eq!(at(150), Some(Some("main".into())));
        assert_eq!(at(260), Some(Some("feat/one".into())));
        assert_eq!(at(350), Some(Some("feat/one".into())));
        assert_eq!(at(450), Some(None), "detached");
        assert_eq!(at(900), Some(Some("main".into())));
        let trimmed = log.split_once('\n').unwrap().1;
        assert_eq!(head_at(Some("main".into()), trimmed, 150), None, "a trimmed log says nothing of before");
    }

    #[test]
    fn a_worktree_shares_its_repository_and_a_name_given_again_is_another_branch() {
        let dir = TempDir::new("bridge-branch");
        let git = dir.0.join("repo/.git");
        put(&git.join("HEAD"), "ref: refs/heads/main\n");
        put(&git.join("logs/HEAD"), &line(ZERO, 100, "clone: from a"));
        put(&git.join("worktrees/w/HEAD"), "ref: refs/heads/feat/one\n");
        put(&git.join("worktrees/w/commondir"), "../..\n");
        put(&git.join("worktrees/w/logs/HEAD"), &line(ZERO, 1_000, ""));
        put(&git.join("logs/refs/heads/feat/one"), &line(ZERO, 1_000, "branch: Created from main"));
        put(&dir.0.join("w/.git"), &format!("gitdir: {}\n", git.join("worktrees/w").display()));
        std::fs::create_dir_all(dir.0.join("w/src")).unwrap();

        let feat = at(&dir.0.join("w/src"), 2_000).unwrap();
        assert_eq!((feat.name.as_deref(), feat.created_s), (Some("feat/one"), Some(1_000)));
        assert_eq!(feat.revision.as_deref(), Some(A));
        assert!(Path::new(feat.worktree.as_ref().unwrap()).ends_with("w"));
        assert_eq!(at(&dir.0.join("w"), 500), None, "the worktree is newer than the job");
        let main = at(&dir.0.join("repo"), 2_000).unwrap();
        assert_eq!((main.repo == feat.repo, main.name.as_deref()), (true, Some("main")));
        assert!(!main.same(2_000, &feat, 2_000));
        assert_eq!(head_commit(&dir.0.join("w/src")).as_deref(), Some(A));
        assert_eq!(head_commit(&dir.0), None);
        assert_eq!(at(&dir.0, 2_000), None, "no repository");

        let earlier = Branch { created_s: Some(10), ..feat.clone() };
        assert!(!feat.same(2_000, &earlier, 20), "an earlier branch of the same name");
        assert!(feat.same(2_000, &Branch { created_s: None, ..feat.clone() }, 1_500));
        let detached = Branch { name: None, ..feat };
        assert!(!detached.same(1, &detached, 1));
    }

    #[test]
    fn a_worktrees_left_over_folder_is_not_on_the_main_checkouts_branch() {
        let dir = TempDir::new("bridge-branch-left");
        let repo = dir.0.join("repo");
        put(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
        put(&repo.join(".git/logs/HEAD"), &line(ZERO, 100, "clone: from a"));
        let left = repo.join(".claude/worktrees/w");
        std::fs::create_dir_all(left.join("src")).unwrap();
        for folder in [left.clone(), left.join("src")] {
            assert_eq!((at(&folder, 2_000), head_commit(&folder)), (None, None), "{}", folder.display());
        }
        // The folders above it are the main checkout's.
        for folder in [repo.join(".claude/worktrees"), repo.clone()] {
            assert_eq!(at(&folder, 2_000).unwrap().name.as_deref(), Some("main"));
        }
        // With its own `.git` it is a checkout again.
        put(&left.join(".git/HEAD"), "ref: refs/heads/feat/one\n");
        put(&left.join(".git/logs/HEAD"), &line(ZERO, 100, "clone: from a"));
        assert_eq!(at(&left.join("src"), 2_000).unwrap().name.as_deref(), Some("feat/one"));
    }
}
