//! A session moved to another account (owner, 2026-12-06): resumed under an account other than
//! the one that owns it, Claude Code asks "This session belongs to another account" and its "Copy
//! to <account> and continue" goes on in a new session that holds the old conversation, so the
//! list showed both. When a tab follows such a copy, Switch treats it as the same session: the
//! copy takes the original's name and pin, the original is marked as continued there and goes to
//! the Recycle Bin once the copy is verified (its transcript is there, owned by another account,
//! and holds the active conversation) and the original is unchanged since.
use std::path::Path;

use crate::auto_handover::{Stamp, stamp};
use crate::state::AppState;

/// Only a fork that Switch requested for this exact account change may be
/// adopted. Ordinary "Open a copy" and /fork sessions stay independent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Requested {
    original: String,
    copy: String,
    from: String,
    to: String,
    before: Stamp,
    checked: Option<(u64, u64)>,
}

impl crate::resume_tabs::ResumeApproval {
    pub(crate) fn for_account_copy(mut self, session: &claude_switch_core::Session, copy: &str) -> Self {
        if let claude_switch_core::accounts::LiveUuid::Known(Some(login)) = &self.login {
            self.owner = Some(login.clone());
        }
        let mut approval = self.for_copy(copy);
        approval.account_copy = Requested::new(session, &approval).map(Box::new);
        approval
    }
}

impl Requested {
    fn new(session: &claude_switch_core::Session, approval: &crate::resume_tabs::ResumeApproval) -> Option<Self> {
        Some(Self {
            original: session.id.clone(),
            copy: approval.session.clone(),
            from: approval.transcript_owner.clone()?,
            to: approval.owner.clone()?,
            before: stamp(&session.file)?,
            checked: None,
        })
    }

    pub(crate) fn saved(&self) -> serde_json::Value {
        serde_json::json!({"original":self.original,"copy":self.copy,"from":self.from,"to":self.to,"before":self.before.saved()})
    }

    pub(crate) fn read(value: &serde_json::Value, approval: &crate::resume_tabs::ResumeApproval) -> Option<Self> {
        let original = value["original"].as_str()?;
        let from = value["from"].as_str()?;
        let to = value["to"].as_str()?;
        if claude_switch_core::launch::validate_session_id(original).is_err()
            || original.eq_ignore_ascii_case(&approval.session)
            || value["copy"] != approval.session
            || from.is_empty()
            || from == to
            || approval.owner.as_deref() != Some(to)
            || approval.login != claude_switch_core::accounts::LiveUuid::Known(Some(to.into()))
            || approval
                .source
                .as_deref()
                .is_some_and(|id| id != original || approval.transcript_owner.as_deref() != Some(from))
        {
            return None;
        }
        Some(Self {
            original: original.into(),
            copy: approval.session.clone(),
            from: from.into(),
            to: to.into(),
            before: Stamp::read_saved(&value["before"])?,
            checked: None,
        })
    }
}

/// The largest transcript this reads; a larger one is never adopted (and so never deleted).
const READ: usize = 64 * 1024 * 1024;

/// The active leaf follows parentUuid across messages and intervening records,
/// logicalParentUuid across compaction, and an explicit rewind until the next link.
#[derive(Default)]
struct Facts {
    owner: Option<String>,
    via: Vec<String>,
    turns: std::collections::HashSet<String>,
    last_turn: Option<String>,
    links: std::collections::HashMap<String, Option<String>>,
    leaf: Option<String>,
    uncertain: bool,
    has_copy_id: bool,
}

impl Facts {
    fn active(&self) -> Option<Vec<&str>> {
        if self.uncertain {
            return None;
        }
        let mut at = self.leaf.as_deref();
        let mut chain = Vec::new();
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = at {
            if !seen.insert(id) {
                return None;
            }
            if self.turns.contains(id) {
                chain.push(id);
            }
            at = self.links.get(id)?.as_deref();
        }
        (!chain.is_empty()).then_some(chain)
    }

    fn link(&mut self, record: &serde_json::Value, expected: Option<&Requested>) {
        if record["isSidechain"] == true {
            return;
        }
        let turn = matches!(record["type"].as_str(), Some("user" | "assistant"));
        let Some(id) = record["uuid"].as_str().filter(|id| !id.is_empty()) else {
            self.uncertain |= turn;
            return;
        };
        if turn {
            self.turns.insert(id.into());
            self.last_turn = Some(id.into());
            if let Some(r) = expected {
                let matches = record["sessionId"] == r.copy;
                self.has_copy_id |= matches;
                self.uncertain |= !matches;
            }
        }
        let parent = if record["parentUuid"].is_null() { &record["logicalParentUuid"] } else { &record["parentUuid"] };
        let parent_id = parent.as_str().filter(|id| !id.is_empty());
        self.uncertain |= (!parent.is_null() && parent_id.is_none())
            || (turn && record.get("parentUuid").is_none())
            || (parent_id.is_none() && self.last_turn.is_some() && !self.links.is_empty());
        self.uncertain |= self.links.insert(id.into(), parent_id.map(str::to_owned)).is_some();
        self.leaf = Some(id.into());
    }
}

fn facts(file: &Path, expected: Option<&Requested>) -> Option<Facts> {
    let bytes = claude_switch_core::read_bounded(file, READ).ok()?;
    let mut facts = Facts::default();
    for line in bytes.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else {
            facts.uncertain = true;
            continue;
        };
        match record["type"].as_str() {
            Some("session-owner") => facts.owner = record["accountUuid"].as_str().map(str::to_owned),
            Some("derived-from") => {
                if expected.is_some_and(|r| record.get("sessionId").is_some_and(|id| *id != r.copy)) {
                    return None;
                }
                facts.uncertain |= expected.is_some() && record.get("sessionId").is_none();
                let Some(sources) = record["sessions"].as_array() else {
                    facts.uncertain = true;
                    continue;
                };
                for source in sources {
                    if source["via"] == "fork" && expected.is_some_and(|r| source["id"] != r.original) {
                        return None;
                    }
                    facts.uncertain |= source.get("type").is_some_and(|kind| *kind != "claude_code_session");
                    facts.via.push(source["via"].as_str().unwrap_or_default().to_owned());
                }
            }
            Some("last-prompt") if record["rewound"] == true => {
                facts.leaf = record["leafUuid"].as_str().map(str::to_owned);
                facts.uncertain |= facts.leaf.is_none();
            }
            _ => facts.link(&record, expected),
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

/// A recognized copy can take the name and pin even when it cannot safely
/// replace the original. In that case never mark the original for cleanup.
#[derive(Debug, PartialEq, Eq)]
enum Verification {
    Complete(Stamp),
    Keep,
}

fn account_copy(original: &Path, copy: &Path) -> Option<Verification> {
    verified_copy(original, copy, None)
}

fn verified_copy(original: &Path, copy: &Path, expected: Option<&Requested>) -> Option<Verification> {
    let new = facts(copy, expected)?;
    if new.owner.is_none()
        || new
            .via
            .iter()
            .any(|via| matches!(via.as_str(), "clear" | "compact" | "branch") || (via == "fork" && expected.is_none()))
    {
        return None;
    }
    let before = stamp(original)?;
    let old = facts(original, None)?;
    if old.owner.is_none() || old.owner == new.owner || stamp(original) != Some(before) {
        return None;
    }
    if let Some(r) = expected
        && (before != r.before
            || !new.has_copy_id
            || old.owner.as_ref() != Some(&r.from)
            || new.owner.as_ref() != Some(&r.to))
    {
        return None;
    }

    let active = old.active();
    // Without a linked leaf, only recognize a copy if the original's last
    // conversation record is present. Never recycle on that evidence alone.
    let last = active.as_ref().and_then(|chain| chain.first().copied()).or(old.last_turn.as_deref())?;
    if !new.turns.contains(last) {
        // A partial fork can be identified by its origin and earlier turns,
        // but never use those alone to retire the original.
        return (expected.is_some() && new.via == ["fork"] && !old.turns.is_disjoint(&new.turns))
            .then_some(Verification::Keep);
    }
    if expected.is_some() && new.via != ["fork"] {
        return Some(Verification::Keep);
    }
    let (Some(chain), Some(copied)) = (active, new.active()) else {
        return Some(Verification::Keep);
    };
    let mut copied = copied.into_iter();
    let covered = chain.into_iter().all(|id| copied.any(|other| other == id));
    Some(if covered { Verification::Complete(before) } else { Verification::Keep })
}

pub(crate) struct CopyCheck {
    tab: u64,
    original: String,
    copy: String,
    requested: bool,
    job: mdshared_app::job::Job<Option<(Verification, Stamp)>>,
}

impl AppState {
    /// The launching tab owns a requested adoption. A different tab, even
    /// another resume of the same copy, cannot finish a cancelled job.
    pub(crate) fn adopt_account_copies(&mut self) -> bool {
        if self.source.is_demo() {
            return false;
        }
        let mut start = Vec::new();
        for tab in &mut self.tabs.list {
            if tab.in_place.is_some() {
                continue;
            }
            let pending = tab.resume_approval.as_mut().and_then(|a| a.account_copy.as_deref_mut());
            if pending.is_none() && tab.last_verified.is_none() {
                continue;
            }
            if !tab.term.running() {
                if pending.is_some() && !tab.waiting_to_resume() {
                    tab.resume_approval.as_mut().unwrap().account_copy = None;
                }
                continue;
            }
            if let Some(request) = pending {
                let (old, new) = (&request.original, &request.copy);
                if tab.resume_withdrawn
                    || tab.session.as_ref().is_some_and(|id| id != new)
                    || self.marks.handed_over_to(old).is_some()
                    || self.marks.parent(new).is_some()
                {
                    tab.resume_approval.as_mut().unwrap().account_copy = None;
                    continue;
                }
                let (Some(&o), Some(&n)) = (self.by_id.get(old), self.by_id.get(new)) else { continue };
                let session = &self.sessions[n];
                if self.sessions[o].owner_uuid.as_ref() != Some(&request.from)
                    || session.owner_uuid.as_ref() != Some(&request.to)
                {
                    continue;
                }
                let version = (session.transcript_ms, session.bytes);
                if request.checked == Some(version) || self.compact.copy_checks.iter().any(|c| c.copy == *new) {
                    continue;
                }
                request.checked = Some(version);
                start.push((tab.id, o, n, Some(request.clone())));
                continue;
            }
            let (Some(old), Some(new)) = (&tab.last_verified, &tab.resume_id) else { continue };
            if old.eq_ignore_ascii_case(new) || tab.copy_checked.as_ref() == Some(new) {
                continue;
            }
            let (Some(&o), Some(&n)) = (self.by_id.get(old), self.by_id.get(new)) else { continue };
            tab.copy_checked = Some(new.clone());
            if self.marks.handed_over_to(old).is_some() || self.marks.parent(new).is_some() {
                continue;
            }
            let new_owner = head_owner(&self.sessions[n].file);
            if new_owner.is_none() || head_owner(&self.sessions[o].file).is_none_or(|owner| Some(owner) == new_owner) {
                continue;
            }
            start.push((tab.id, o, n, None));
        }
        let mut changed = false;
        for check in std::mem::take(&mut self.compact.copy_checks) {
            let Some(tab) = self.tabs.get(check.tab).filter(|t| t.term.running()) else { continue };
            if check.requested {
                let Some(request) = tab.resume_approval.as_ref().and_then(|a| a.account_copy.as_ref()) else {
                    continue;
                };
                if request.original != check.original || request.copy != check.copy || tab.resume_withdrawn {
                    continue;
                }
            } else if tab.resume_id.as_ref() != Some(&check.copy) {
                continue;
            }
            if check.job.running() {
                self.compact.copy_checks.push(check);
                continue;
            }
            let Some(Some((result, verified))) = check.job.take() else { continue };
            let (Some(&o), Some(&n)) = (self.by_id.get(&check.original), self.by_id.get(&check.copy)) else { continue };
            if self.marks.handed_over_to(&check.original).is_some() || self.marks.parent(&check.copy).is_some() {
                continue;
            }
            let (original, copy) = (self.sessions[o].clone(), self.sessions[n].clone());
            if stamp(&copy.file) != Some(verified) {
                continue;
            }
            if check.requested {
                self.tabs.get_mut(check.tab).unwrap().resume_approval.as_mut().unwrap().account_copy = None;
                self.autosave_soon(std::time::Instant::now());
            }
            match result {
                Verification::Complete(stamp) => self.adopt_copy(&original, &copy, stamp),
                Verification::Keep => self.adopt_name_only(&original, &copy),
            }
            changed = true;
        }
        for (tab, o, n, request) in start {
            let (old, new) = (&self.sessions[o], &self.sessions[n]);
            let (original, copy) = (old.file.clone(), new.file.clone());
            let requested = request.is_some();
            if let Ok(job) = mdshared_app::job::Job::start(self.wake_fn(), move |_, _| {
                let before = stamp(&copy)?;
                let result = match request {
                    Some(r) => verified_copy(&original, &copy, Some(&r)),
                    None => account_copy(&original, &copy),
                }?;
                Some((result, before))
            }) {
                self.compact.copy_checks.push(CopyCheck {
                    tab,
                    original: old.id.clone(),
                    copy: new.id.clone(),
                    requested,
                    job,
                });
            }
        }
        changed
    }

    fn adopt_name_only(&mut self, original: &claude_switch_core::Session, copy: &claude_switch_core::Session) {
        if let Err(e) = self.refresh_marks() {
            self.error("Could not read session marks", e);
            return;
        }
        let title = self.title_of(original).to_owned();
        self.marks.rename(&copy.id, &copy.file, &title);
        self.marks.set_parent(&copy.id, &original.id);
        self.move_pin(&original.id, &copy.id, &copy.file);
        self.save_marks();
        self.rebuild_view();
        self.report_delete(
            std::time::Instant::now(),
            &title,
            crate::delete::Deleted::Kept(
                "Switch could not verify the fork’s origin and full conversation history.".into(),
            ),
            Some("The copy has the session’s name and pin."),
        );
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
    fn a_fork_must_cover_assistants_across_compaction_and_respect_rewinds() {
        use serde_json::json;
        let dir = crate::testing::Scratch::created("account-chain");
        let original = dir.join("old.jsonl");
        let copy = dir.join("new.jsonl");
        let user = json!({"type":"user","uuid":"u","parentUuid":null,"sessionId":"new"});
        let reply = json!({"type":"assistant","uuid":"a","parentUuid":"u","sessionId":"new"});
        let last = json!({"type":"user","uuid":"last","parentUuid":"boundary","sessionId":"new"});
        let boundary = json!({"type":"system","uuid":"boundary","parentUuid":null,"logicalParentUuid":"a"});
        let mut source = vec![
            owner("a"),
            user.clone(),
            reply.clone(),
            boundary.clone(),
            last.clone(),
            json!({"type":"user","uuid":"removed","parentUuid":"last"}),
            json!({"type":"last-prompt","rewound":true,"leafUuid":"last"}),
        ];
        for record in &mut source {
            record["sessionId"] = json!("old");
        }
        write(&original, &source);
        let request = Requested {
            original: "old".into(),
            copy: "new".into(),
            from: "a".into(),
            to: "b".into(),
            before: stamp(&original).unwrap(),
            checked: None,
        };
        let fork = json!({"type":"derived-from","sessionId":"new","sessions":[{"type":"claude_code_session","id":"old","via":"fork"}]});
        let verify = |lines: &[serde_json::Value]| {
            write(&copy, lines);
            verified_copy(&original, &copy, Some(&request))
        };
        let mut records = vec![owner("b"), fork, user, reply, boundary, last];
        assert_eq!(verify(&records), Some(Verification::Complete(request.before)));
        assert_eq!(verify(&records[..4]), Some(Verification::Keep));
        records[4]["logicalParentUuid"] = json!("last");
        assert_eq!(verify(&records), Some(Verification::Keep), "cycle");
        records[4]["logicalParentUuid"] = json!("u");
        assert_eq!(verify(&records), Some(Verification::Keep), "assistant off the copied chain");
        records.remove(3);
        assert_eq!(verify(&records), Some(Verification::Keep), "missing assistant");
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
