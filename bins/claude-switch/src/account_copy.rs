//! A session moved to another account (owner, 2026-12-06): resumed under an account other than
//! the one that owns it, Claude Code asks "This session belongs to another account" and its "Copy
//! to <account> and continue" goes on in a new session that holds the old conversation, so the
//! list showed both. When a tab follows such a copy, Switch treats it as the same session: the
//! copy takes the original's name and pin, the original is marked as continued there and goes to
//! the Recycle Bin once the copy is verified (its transcript is there, owned by another account,
//! and holds the original's last turn) and the original is unchanged since.
use std::path::Path;

use crate::auto_handover::{Stamp, stamp};
use crate::state::AppState;

/// Only a fork that Switch requested for this exact account change may be
/// adopted. Ordinary "Open a copy" and /fork sessions stay independent.
#[derive(Clone)]
pub(crate) struct Requested {
    original: String,
    copy: String,
    from: String,
    to: String,
    before: Stamp,
    checked: Option<(u64, u64)>,
}

impl Requested {
    pub(crate) fn new(
        session: &claude_switch_core::Session,
        approval: &crate::resume_tabs::ResumeApproval,
    ) -> Option<Self> {
        Some(Self {
            original: session.id.clone(),
            copy: approval.session.clone(),
            from: approval.transcript_owner.clone()?,
            to: approval.owner.clone()?,
            before: stamp(&session.file)?,
            checked: None,
        })
    }
}

/// The largest transcript this reads; a larger one is never adopted (and so never deleted).
const READ: usize = 64 * 1024 * 1024;

/// What a transcript says of itself for the copy check.
#[derive(Debug, Default, PartialEq, Eq)]
struct Facts {
    has_copy_id: bool,
    /// The account (`session-owner.accountUuid`) last recorded.
    owner: Option<String>,
    /// Record uuids of the conversation (user and assistant records).
    turns: Vec<String>,
    /// How the session says it began (`derived-from` `via`), when it says so.
    via: Vec<String>,
}

fn facts(file: &Path, expected: Option<&Requested>) -> Option<Facts> {
    let bytes = claude_switch_core::read_bounded(file, READ).ok()?;
    let mut facts = Facts::default();
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else { continue };
        match record["type"].as_str() {
            Some("session-owner") => facts.owner = record["accountUuid"].as_str().map(str::to_owned),
            Some("derived-from") => {
                for source in record["sessions"].as_array().into_iter().flatten() {
                    if source["via"] == "fork" && expected.is_some_and(|r| source["id"] != r.original) {
                        return None;
                    }
                    facts.via.extend(source["via"].as_str().map(str::to_owned));
                }
            }
            Some("user" | "assistant") => {
                facts.has_copy_id |= expected.is_some_and(|r| record["sessionId"] == r.copy);
                facts.turns.extend(record["uuid"].as_str().map(str::to_owned));
            }
            _ => {}
        }
    }
    Some(facts)
}

/// The first `session-owner` account in the head of `file`: a cheap first look on the window's
/// thread, so a same-account change of session (a `/resume`, a `/clear`) reads nothing more.
fn head_owner(file: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut head = Vec::new();
    std::fs::File::open(file).ok()?.take(HEAD).read_to_end(&mut head).ok()?;
    head.split(|&b| b == b'\n').find_map(|line| {
        let record = serde_json::from_slice::<serde_json::Value>(line).ok()?;
        (record["type"] == "session-owner").then(|| record["accountUuid"].as_str().map(str::to_owned)).flatten()
    })
}

/// The head [`head_owner`] reads.
const HEAD: u64 = 64 * 1024;

/// Whether `copy` is the original at `original` copied to another account: owned by another
/// account than the original's last owner, not begun by `/clear`, `/compact`, `/fork` or a
/// branch, and holding the original's last conversation record. Returns the original as it was
/// read, when it did not change while being read: what a delete later checks against.
pub(crate) fn account_copy(original: &Path, copy: &Path) -> Option<crate::auto_handover::Stamp> {
    verified_copy(original, copy, None)
}

fn verified_copy(original: &Path, copy: &Path, expected: Option<&Requested>) -> Option<Stamp> {
    // The new session first: a `/clear` (the usual change of session in a tab) is told from it
    // alone, without reading the original.
    let new = facts(copy, expected)?;
    if new.owner.is_none()
        || new
            .via
            .iter()
            .any(|via| matches!(via.as_str(), "clear" | "compact" | "branch") || (via == "fork" && expected.is_none()))
    {
        return None;
    }
    let before = crate::auto_handover::stamp(original)?;
    let old = facts(original, None)?;
    if let Some(r) = expected
        && (before != r.before
            || !new.has_copy_id
            || old.owner.as_ref() != Some(&r.from)
            || new.owner.as_ref() != Some(&r.to))
    {
        return None;
    }
    let copied =
        old.owner.is_some() && old.owner != new.owner && old.turns.last().is_some_and(|last| new.turns.contains(last));
    (copied && crate::auto_handover::stamp(original) == Some(before)).then_some(before)
}

/// A copy check running off the window's thread: (original, copy, the check).
pub(crate) type CopyCheck = (String, String, mdshared_app::job::Job<Option<Stamp>>);

impl AppState {
    /// Each tab that followed a copy of its session to another account: the copy is adopted as
    /// the same session ([`account_copy`]), once per (original, copy). The owners are compared
    /// from the files' heads here; the full read runs as a job. True when the list changed.
    pub(crate) fn adopt_account_copies(&mut self) -> bool {
        if self.source.is_demo() {
            return false;
        }
        let found: Vec<(u64, String, String)> = self
            .tabs
            .list
            .iter()
            .filter(|t| t.in_place.is_none())
            .filter_map(|t| {
                let (old, new) = (t.last_verified.clone()?, t.resume_id.clone()?);
                (!old.eq_ignore_ascii_case(&new) && t.copy_checked.as_deref() != Some(new.as_str()))
                    .then_some((t.id, old, new))
            })
            .collect();
        for (tab, old, new) in found {
            // Looked at once both are listed (the copy appears at the next scan).
            let (Some(&o), Some(&n)) = (self.by_id.get(&old), self.by_id.get(&new)) else { continue };
            if let Some(t) = self.tabs.get_mut(tab) {
                t.copy_checked = Some(new.clone());
            }
            // A handover's own `/clear` is linked by its job; a session already continued is not
            // adopted again.
            if self.marks.handed_over_to(&old).is_some() || self.marks.parent(&new).is_some() {
                continue;
            }
            let (original, copy) = (self.sessions[o].file.clone(), self.sessions[n].file.clone());
            let new_owner = head_owner(&copy);
            if new_owner.is_none() || head_owner(&original).is_none_or(|owner| Some(owner) == new_owner) {
                continue;
            }
            if let Ok(job) = mdshared_app::job::Job::start(self.wake_fn(), move |_, _| account_copy(&original, &copy)) {
                self.compact.copy_checks.push((old, new, job));
            }
        }
        // A requested fork starts directly on the new id (also in JSON mode or
        // an external terminal). Wait for the scan to see the new owner's record.
        self.check_account_forks();
        let mut changed = false;
        for (old, new, job) in std::mem::take(&mut self.compact.copy_checks) {
            if job.running() {
                self.compact.copy_checks.push((old, new, job));
                continue;
            }
            let Some(Some(stamp)) = job.take() else { continue };
            let (Some(&o), Some(&n)) = (self.by_id.get(&old), self.by_id.get(&new)) else { continue };
            if self.marks.handed_over_to(&old).is_some() || self.marks.parent(&new).is_some() {
                continue;
            }
            let (original, copy) = (self.sessions[o].clone(), self.sessions[n].clone());
            self.adopt_copy(&original, &copy, stamp);
            changed = true;
        }
        changed
    }

    fn check_account_forks(&mut self) {
        let mut forks = std::mem::take(&mut self.compact.account_forks);
        forks.retain_mut(|request| {
            let (old, new) = (&request.original, &request.copy);
            if self.indexed_owner(old) != Some(&request.from)
                || self.marks.handed_over_to(old).is_some()
                || self.marks.parent(new).is_some()
            {
                return false;
            }
            if self.indexed_owner(new) != Some(&request.to) {
                return true;
            }
            let session = &self.sessions[self.by_id[new]];
            // A scan can see the owner before Claude Code finishes writing
            // the turns. Check again only when the copy changes.
            let version = (session.transcript_ms, session.bytes);
            if request.checked == Some(version) || self.compact.copy_checks.iter().any(|(_, id, _)| id == new) {
                return true;
            }
            let original = self.sessions[self.by_id[old]].file.clone();
            let copy = session.file.clone();
            let expected = request.clone();
            if let Ok(job) = mdshared_app::job::Job::start(self.wake_fn(), move |_, _| {
                verified_copy(&original, &copy, Some(&expected))
            }) {
                self.compact.copy_checks.push((old.clone(), new.clone(), job));
                request.checked = Some(version);
            }
            true
        });
        self.compact.account_forks = forks;
    }

    /// The copy `copy` (at `file`) is the session `original` under another account: it takes
    /// the original's name and pin, and the original is marked as continued there. Saved.
    pub(crate) fn carry_to_copy(&mut self, original: &str, title: &str, copy: &str, file: &Path) {
        self.marks.rename(copy, file, title);
        self.marks.set_parent(copy, original);
        self.marks.set_handed_over_to(original, copy);
        self.move_pin(original, copy, file);
        self.marks_retries = crate::session_marks::MARKS_RETRIES + 1;
        self.save_marks();
    }

    /// Adopts `copy` as `original`; `stamp`: the original as the copy check read it. The original
    /// goes to the Recycle Bin only if it holds nothing past that (bookkeeping aside), never while
    /// open or running elsewhere (`delete_session` refuses those).
    pub(crate) fn adopt_copy(
        &mut self,
        original: &claude_switch_core::Session,
        copy: &claude_switch_core::Session,
        stamp: crate::auto_handover::Stamp,
    ) {
        if let Err(e) = self.refresh_marks() {
            self.error("Could not read session marks", e);
            return;
        }
        let title = self.title_of(original).to_owned();
        self.carry_to_copy(&original.id, &title, &copy.id, &copy.file);
        if self.original_unchanged(&original.id, stamp) {
            let canonical = std::fs::canonicalize(&original.file).ok();
            let guard = crate::delete::DeleteGuard { canonical, stamp: None, coverage: Some(stamp), carry_copy: None };
            self.start_delete_guarded(
                std::time::Instant::now(),
                &original.id,
                title,
                true,
                Some("It continues under the new account."),
                guard,
            );
        } else {
            self.report_delete(
                std::time::Instant::now(),
                &title,
                crate::delete::Deleted::Kept("it has turns the copy was not checked against.".into()),
                Some("It continues under the new account."),
            );
        }
        self.rebuild_view();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, lines: &[serde_json::Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(path, text).unwrap();
    }

    fn owner(account: &str) -> serde_json::Value {
        serde_json::json!({"type": "session-owner", "accountUuid": account, "via": "login"})
    }

    fn turn(kind: &str, uuid: &str) -> serde_json::Value {
        serde_json::json!({"type": kind, "uuid": uuid, "message": {"role": kind, "content": "x"}})
    }

    #[test]
    fn only_the_requested_fork_with_the_right_history_and_owners_can_be_adopted() {
        let dir = crate::testing::Scratch::created("account-fork");
        let original = dir.join("old.jsonl");
        let copy = dir.join("new.jsonl");
        write(&original, &[owner("a"), turn("user", "last")]);
        let request = Requested {
            original: "old".into(),
            copy: "new".into(),
            from: "a".into(),
            to: "b".into(),
            before: stamp(&original).unwrap(),
            checked: None,
        };
        let fork = |parent: &str| serde_json::json!({"type":"derived-from","sessions":[{"id":parent,"via":"fork"}]});
        let copied = |id: &str, uuid: &str| serde_json::json!({"type":"user","sessionId":id,"uuid":uuid});
        for (login, parent, id, uuid) in [
            ("c", "old", "new", "last"),
            ("b", "other", "new", "last"),
            ("b", "old", "other", "last"),
            ("b", "old", "new", "earlier"),
        ] {
            write(&copy, &[owner(login), fork(parent), copied(id, uuid)]);
            assert!(verified_copy(&original, &copy, Some(&request)).is_none());
        }
        write(&copy, &[owner("b"), fork("old"), copied("new", "last")]);
        assert!(account_copy(&original, &copy).is_none());
        assert!(verified_copy(&original, &copy, Some(&request)).is_some());
        write(&original, &[owner("a"), turn("user", "last"), owner("a")]);
        assert!(verified_copy(&original, &copy, Some(&request)).is_none());
    }

    #[test]
    fn a_copy_to_another_account_is_told_from_a_clear_a_fork_and_a_new_session() {
        let dir = crate::testing::Scratch::created("account-copy");
        let original = dir.join("old.jsonl");
        write(&original, &[owner("a"), turn("user", "u1"), turn("assistant", "a1"), owner("a")]);
        let copy = dir.join("copy.jsonl");
        write(&copy, &[owner("b"), turn("user", "u1"), turn("assistant", "a1"), turn("user", "u2")]);
        assert!(account_copy(&original, &copy).is_some());
        let same = dir.join("same.jsonl");
        write(&same, &[owner("a"), turn("user", "u1"), turn("assistant", "a1")]);
        assert!(account_copy(&original, &same).is_none(), "the same account: a fork or a resume, not a move");
        let cleared = dir.join("cleared.jsonl");
        let clear = serde_json::json!({"type": "derived-from", "sessions": [{"id": "old", "via": "clear"}]});
        write(&cleared, &[owner("b"), clear, turn("user", "u1"), turn("assistant", "a1")]);
        assert!(account_copy(&original, &cleared).is_none(), "a /clear is never adopted");
        let fresh = dir.join("fresh.jsonl");
        write(&fresh, &[owner("b"), turn("user", "n1")]);
        assert!(account_copy(&original, &fresh).is_none(), "does not hold the original's last turn");
        assert!(account_copy(&dir.join("missing.jsonl"), &copy).is_none());
        // The first look reads only the head's owner.
        assert_eq!(head_owner(&original).as_deref(), Some("a"));
        assert_eq!(head_owner(&copy).as_deref(), Some("b"));
        assert_eq!(head_owner(&dir.join("missing.jsonl")), None);
    }
}
