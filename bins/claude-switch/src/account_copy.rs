//! A session moved to another account (owner, 2026-12-06): resumed under an account other than
//! the one that owns it, Claude Code asks "This session belongs to another account" and its "Copy
//! to <account> and continue" goes on in a new session that holds the old conversation, so the
//! list showed both. When a tab follows such a copy, Switch treats it as the same session: the
//! copy takes the original's name and pin, the original is marked as continued there and goes to
//! the Recycle Bin once the copy is verified (its transcript is there, owned by another account,
//! and holds the original's last turn) and the original is unchanged since.
use std::path::Path;

use crate::state::AppState;

/// The largest transcript this reads; a larger one is never adopted (and so never deleted).
const READ: usize = 64 * 1024 * 1024;

/// What a transcript says of itself for the copy check.
#[derive(Debug, Default, PartialEq, Eq)]
struct Facts {
    /// The account (`session-owner.accountUuid`) last recorded.
    owner: Option<String>,
    /// Record uuids of the conversation (user and assistant records).
    turns: Vec<String>,
    /// How the session says it began (`derived-from` `via`), when it says so.
    via: Vec<String>,
}

fn facts(file: &Path) -> Option<Facts> {
    let bytes = claude_switch_core::read_bounded(file, READ).ok()?;
    let mut facts = Facts::default();
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else { continue };
        match record["type"].as_str() {
            Some("session-owner") => facts.owner = owner(&record),
            Some("derived-from") => facts.via.extend(
                record["sessions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s["via"].as_str())
                    .map(str::to_owned),
            ),
            Some("user" | "assistant") => facts.turns.extend(record["uuid"].as_str().map(str::to_owned)),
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
        (record["type"] == "session-owner").then(|| owner(&record)).flatten()
    })
}

/// The account a `session-owner` record names.
fn owner(record: &serde_json::Value) -> Option<String> {
    record["accountUuid"].as_str().map(str::to_owned)
}

/// The account (`session-owner.accountUuid`) last recorded in `file`, as [`Facts::owner`] reads it,
/// looked for from the end and parsing only the lines that can be one: what Open and Open a copy
/// resume a session as (owner, 2026-12-11).
pub(crate) fn last_owner(file: &Path) -> Option<String> {
    const TYPE: &[u8] = b"session-owner";
    let bytes = claude_switch_core::read_bounded(file, READ).ok()?;
    bytes.rsplit(|&b| b == b'\n').filter(|line| line.windows(TYPE.len()).any(|w| w == TYPE)).find_map(|line| {
        let record = serde_json::from_slice::<serde_json::Value>(line).ok()?;
        (record["type"] == "session-owner").then(|| owner(&record))
    })?
}

/// The head [`head_owner`] reads.
const HEAD: u64 = 64 * 1024;

/// Whether `copy` is the original at `original` copied to another account: owned by another
/// account than the original's last owner, not begun by `/clear`, `/compact`, `/fork` or a
/// branch, and holding the original's last conversation record. Returns the original as it was
/// read, when it did not change while being read: what a delete later checks against.
pub(crate) fn account_copy(original: &Path, copy: &Path) -> Option<crate::auto_handover::Stamp> {
    // The new session first: a `/clear` (the usual change of session in a tab) is told from it
    // alone, without reading the original.
    let new = facts(copy)?;
    if new.owner.is_none() || new.via.iter().any(|via| matches!(via.as_str(), "clear" | "compact" | "fork" | "branch"))
    {
        return None;
    }
    let before = crate::auto_handover::stamp(original)?;
    let old = facts(original)?;
    let copied =
        old.owner.is_some() && old.owner != new.owner && old.turns.last().is_some_and(|last| new.turns.contains(last));
    (copied && crate::auto_handover::stamp(original) == Some(before)).then_some(before)
}

/// A copy check running off the window's thread: (tab, original, copy, the check).
pub(crate) type CopyCheck = (u64, String, String, mdshared_app::job::Job<Option<crate::auto_handover::Stamp>>);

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
                self.compact.copy_checks.push((tab, old, new, job));
            }
        }
        let mut changed = false;
        for (tab, old, new, job) in std::mem::take(&mut self.compact.copy_checks) {
            if job.running() {
                self.compact.copy_checks.push((tab, old, new, job));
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
        let result = if self.original_unchanged(&original.id, stamp) {
            self.delete_session(&original.id)
        } else {
            crate::delete::Deleted::Kept("it has turns the copy was not checked against.".into())
        };
        self.report_delete(std::time::Instant::now(), &title, result, Some("It continues under the new account."));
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

    #[test]
    fn the_last_owner_is_the_newest_session_owner_record_as_the_copy_check_reads_it() {
        let dir = crate::testing::Scratch::created("last-owner");
        let file = dir.join("s.jsonl");
        // A turn that quotes the record's name is not one.
        let quoted = serde_json::json!({"type": "user", "uuid": "q", "message": {"content": "session-owner b"}});
        write(&file, &[owner("a"), turn("user", "u1"), owner("b"), turn("assistant", "a1"), quoted]);
        assert_eq!(last_owner(&file).as_deref(), Some("b"));
        assert_eq!(last_owner(&file), facts(&file).unwrap().owner);
        write(&file, &[turn("user", "u1"), turn("assistant", "a1")]);
        assert_eq!(last_owner(&file), None, "no owner record");
        assert_eq!(last_owner(&dir.join("missing.jsonl")), None);
    }
}
