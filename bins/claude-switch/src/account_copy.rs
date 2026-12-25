//! A session moved to another account (owner, 2026-12-06): resumed under an account other than
//! the one that owns it, Claude Code asks "This session belongs to another account" and its "Copy
//! to <account> and continue" goes on in a new session that holds the old conversation, so the
//! list showed both. When a tab follows such a copy, Switch treats it as the same session: the
//! copy takes the original's name and pin, the original is marked as continued there and goes to
//! the Recycle Bin once the copy is verified (its transcript is there, owned by another account,
//! and holds the active conversation and saved files) and the original is unchanged since.
use std::path::Path;

use crate::auto_handover::{Stamp, stamp};
use crate::state::AppState;

/// Only a fork that Switch requested for this exact account change may be
/// adopted. Ordinary "Open a copy" and /fork sessions stay independent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Requested {
    original: String,
    pub(crate) copy: String,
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
pub(crate) const READ: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct Facts {
    owner: Option<String>,
    via: Vec<String>,
    history: claude_switch_core::transcript::ConversationHistory,
    uncertain: bool,
    has_copy_id: bool,
}

fn facts(file: &Path, expected: Option<&Requested>, destination: Option<&str>) -> Option<Facts> {
    let bytes = claude_switch_core::read_bounded(file, READ).ok()?;
    let mut facts = Facts::default();
    for (index, line) in bytes.split(|&b| b == b'\n').filter(|line| !line.is_empty()).enumerate() {
        let Ok(record) = serde_json::from_slice::<serde_json::Value>(line) else {
            facts.uncertain = true;
            continue;
        };
        facts.history.record(index as u64, &record);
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
            Some("user" | "assistant") if record["isSidechain"] != true => {
                if let Some(copy) = destination {
                    let matches = record["sessionId"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(copy));
                    facts.has_copy_id |= matches;
                    facts.uncertain |= !matches;
                }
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

/// A recognized copy can take the name and pin even when it cannot safely
/// replace the original. In that case never mark the original for cleanup.
#[derive(Debug, PartialEq, Eq)]
enum Verification {
    Complete(Stamp),
    Keep,
    KeepFiles,
}

pub(crate) const FILES_UNVERIFIED: &str = "Switch could not verify that the copy has all the original session’s files, including saved tool outputs and subagent transcripts.";

fn account_copy(original: &Path, copy: &Path) -> Option<Verification> {
    verified_copy(original, copy, None)
}

fn verified_copy(original: &Path, copy: &Path, expected: Option<&Requested>) -> Option<Verification> {
    let mut new = facts(copy, expected, expected.map(|r| r.copy.as_str()))?;
    if new.owner.is_none()
        || new
            .via
            .iter()
            .any(|via| matches!(via.as_str(), "clear" | "compact" | "branch") || (via == "fork" && expected.is_none()))
    {
        return None;
    }
    let before = stamp(original)?;
    let mut old = facts(original, None, None)?;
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

    if !old.uncertain
        && !new.uncertain
        && (expected.is_none() || new.via == ["fork"])
        && new.history.covers(&mut old.history)
    {
        return Some(if claude_switch_core::duplicates::sibling_folder_covered(original, copy) {
            Verification::Complete(before)
        } else {
            Verification::KeepFiles
        });
    }

    // Recognize a partial fork by provenance and overlap. Without provenance
    // require the last retained conversation record before moving even the pin.
    let copied: std::collections::HashSet<_> = new.history.retained().collect();
    let mut retained = old.history.retained();
    let recognized = if expected.is_some() && new.via == ["fork"] {
        retained.any(|id| copied.contains(id))
    } else {
        retained.last().is_some_and(|id| copied.contains(id))
    };
    recognized.then_some(Verification::Keep)
}

/// Whether `copy` holds the whole of `original`: its conversation, proved as for an account copy,
/// and the files of its own folder. Looked at again for a moment, as the copy may still be
/// being written.
pub(crate) fn whole_copy(original: &Path, copy: &Path, destination: &str) -> Result<(), &'static str> {
    let covered = || {
        if !std::fs::symlink_metadata(copy).ok()?.is_file() {
            return None;
        }
        let before = stamp(copy)?;
        let mut old = facts(original, None, None)?;
        let mut new = facts(copy, None, Some(destination))?;
        (new.has_copy_id && !old.uncertain && !new.uncertain && new.history.covers(&mut old.history)).then_some(before)
    };
    for attempt in 0..4 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        if let Some(before) = covered() {
            if !claude_switch_core::duplicates::sibling_folder_covered(original, copy) {
                return Err(FILES_UNVERIFIED);
            }
            if stamp(copy) == Some(before) {
                return Ok(());
            }
        }
    }
    Err("Switch could not verify that the copy has the whole conversation.")
}

/// Wait for a recognizable partial fork to finish writing. The worker only
/// rereads changed versions, with a shared deadline and at most four retries.
fn check_written_copy(
    original: &Path,
    copy: &Path,
    request: Option<&Requested>,
    mut cancelled: impl FnMut() -> bool,
) -> Option<(Verification, Stamp)> {
    use std::time::{Duration, Instant};
    let mut deadline = None;
    for attempt in 0..=4 {
        if cancelled() {
            return None;
        }
        let before = stamp(copy)?;
        let result = match request {
            Some(r) => verified_copy(original, copy, Some(r)),
            None => account_copy(original, copy),
        };
        if attempt == 4
            || matches!(result, Some(Verification::Complete(_) | Verification::KeepFiles))
            || (result.is_none() && deadline.is_none())
        {
            return Some((result?, before));
        }
        let until = *deadline.get_or_insert_with(|| Instant::now() + Duration::from_secs(3));
        while stamp(copy)? == before {
            if cancelled() {
                return None;
            }
            if Instant::now() >= until {
                return Some((result?, before));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    None
}

#[derive(Clone, Copy)]
enum Origin {
    Followed(u64),
    Tab(u64),
    External(u32),
}

pub(crate) struct CopyCheck {
    origin: Origin,
    original: String,
    copy: String,
    finished_at: Option<std::time::Instant>,
    job: mdshared_app::job::Job<Option<(Verification, Stamp)>>,
}

impl AppState {
    /// A requested adoption belongs to its launching tab or verified external PID.
    pub(crate) fn adopt_account_copies(&mut self) -> bool {
        if self.source.is_demo() {
            return false;
        }
        let mut start = Vec::new();
        let mut requested = Vec::new();
        for tab in &mut self.tabs.list {
            if tab.in_place.is_some() {
                continue;
            }
            let pending = tab.resume_approval.as_ref().and_then(|a| a.account_copy.as_deref());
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
                if tab.resume_withdrawn
                    || tab.session.as_ref().is_some_and(|id| id != &request.copy)
                    || self.marks.handed_over_to(&request.original).is_some()
                    || self.marks.parent(&request.copy).is_some()
                {
                    tab.resume_approval.as_mut().unwrap().account_copy = None;
                    continue;
                }
                // While its note offers Undo, the original keeps its place.
                if Self::copy_undo_stands(&self.copy_undos, tab.id) {
                    continue;
                }
                let pending = tab.resume_approval.as_mut().and_then(|a| a.account_copy.as_deref_mut()).unwrap();
                requested.push((Origin::Tab(tab.id), pending));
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
            start.push((Origin::Followed(tab.id), o, n, None));
        }
        requested.extend(
            self.restore.external_owners.verified_forks(&self.running).map(|(pid, _, r)| (Origin::External(pid), r)),
        );
        for (origin, request) in requested {
            let (old, new) = (&request.original, &request.copy);
            let (Some(&o), Some(&n)) = (self.by_id.get(old), self.by_id.get(new)) else { continue };
            let session = &self.sessions[n];
            let version = (session.transcript_ms, session.bytes);
            if self.sessions[o].owner_uuid.as_ref() != Some(&request.from)
                || session.owner_uuid.as_ref() != Some(&request.to)
                || request.checked == Some(version)
                || self.compact.copy_checks.iter().any(|c| c.copy == *new)
            {
                continue;
            }
            request.checked = Some(version);
            start.push((origin, o, n, Some(request.clone())));
        }
        let mut changed = false;
        for mut check in std::mem::take(&mut self.compact.copy_checks) {
            let running = check.job.running();
            let same = |r: &Requested| r.original == check.original && r.copy == check.copy;
            match check.origin {
                Origin::Tab(id) | Origin::Followed(id) => {
                    let Some(tab) = self.tabs.get(id).filter(|t| t.term.running()) else { continue };
                    if matches!(check.origin, Origin::Tab(_)) {
                        if tab.resume_withdrawn
                            || !tab.resume_approval.as_ref().and_then(|a| a.account_copy.as_deref()).is_some_and(same)
                        {
                            continue;
                        }
                    } else if tab.resume_id.as_ref() != Some(&check.copy) {
                        continue;
                    }
                }
                Origin::External(pid) => {
                    let Some((_, checked, _)) = self
                        .restore
                        .external_owners
                        .verified_forks(&self.running)
                        .find(|(live, _, request)| *live == pid && same(request))
                    else {
                        continue;
                    };
                    // The cached running records might predate the worker. Require
                    // another live observation after it finished before adopting.
                    if !running && checked <= *check.finished_at.get_or_insert_with(std::time::Instant::now) {
                        self.compact.copy_checks.push(check);
                        continue;
                    }
                }
            }
            if running {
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
            match check.origin {
                Origin::Tab(id) => {
                    self.tabs.get_mut(id).unwrap().resume_approval.as_mut().unwrap().account_copy = None;
                    self.autosave_soon(std::time::Instant::now());
                }
                Origin::External(_) => self.restore.external_owners.finished(&check.copy),
                Origin::Followed(_) => {}
            }
            match result {
                Verification::Complete(stamp) => self.adopt_copy(&original, &copy, stamp, verified),
                Verification::KeepFiles => self.adopt_name_only(&original, &copy, FILES_UNVERIFIED),
                Verification::Keep => self.adopt_name_only(
                    &original,
                    &copy,
                    "Switch could not verify the fork’s origin and full conversation history.",
                ),
            }
            changed = true;
        }
        for (origin, o, n, request) in start {
            let (old, new) = (&self.sessions[o], &self.sessions[n]);
            let (original, copy) = (old.file.clone(), new.file.clone());
            if let Ok(job) = mdshared_app::job::Job::start(self.wake_fn(), move |cancel, _| {
                check_written_copy(&original, &copy, request.as_ref(), || cancel.cancelled())
            }) {
                self.compact.copy_checks.push(CopyCheck {
                    origin,
                    original: old.id.clone(),
                    copy: new.id.clone(),
                    finished_at: None,
                    job,
                });
            }
        }
        changed
    }

    fn adopt_name_only(
        &mut self,
        original: &claude_switch_core::Session,
        copy: &claude_switch_core::Session,
        why: &str,
    ) {
        if let Err(e) = self.refresh_marks() {
            self.error("Could not read session marks", e);
            return;
        }
        let title = self.title_of(original).to_owned();
        let given = self.given_name(&original.id).is_some_and(|name| name == title);
        self.marks.carry_name(&copy.id, &copy.file, &title, given);
        self.marks.set_parent(&copy.id, &original.id);
        self.move_pin(&original.id, &copy.id, &copy.file);
        self.save_marks();
        self.rebuild_view();
        self.report_delete(
            std::time::Instant::now(),
            &title,
            crate::delete::Deleted::Kept(why.into()),
            Some("The copy has the session’s name and pin."),
        );
    }

    /// The copy `copy` (at `file`) is the session `original` under another account: it takes
    /// the original's name and pin, and the original is marked as continued there. Saved.
    pub(crate) fn carry_to_copy(&mut self, original: &str, title: &str, copy: &str, file: &Path) {
        let given = self.given_name(original).is_some_and(|name| name == title);
        self.marks.carry_name(copy, file, title, given);
        self.marks.set_parent(copy, original);
        self.marks.set_handed_over_to(original, copy);
        self.move_pin(original, copy, file);
        self.marks_retries = crate::session_marks::MARKS_RETRIES + 1;
        self.save_marks();
    }

    /// Adopts `copy` as `original`; `stamp`: the original as the copy check read it. The original
    /// goes to the Recycle Bin only if both transcripts still match the full copy proof.
    pub(crate) fn adopt_copy(
        &mut self,
        original: &claude_switch_core::Session,
        copy: &claude_switch_core::Session,
        stamp: crate::auto_handover::Stamp,
        verified: Stamp,
    ) {
        if let Err(e) = self.refresh_marks() {
            self.error("Could not read session marks", e);
            return;
        }
        let title = self.title_of(original).to_owned();
        self.carry_to_copy(&original.id, &title, &copy.id, &copy.file);
        if crate::auto_handover::stamp(&original.file) == Some(stamp) {
            let canonical = std::fs::canonicalize(&original.file).ok();
            let guard = crate::delete::DeleteGuard {
                canonical,
                account_copy: Some(crate::delete::AccountCopyProof {
                    original: stamp,
                    copy: copy.file.clone(),
                    verified,
                }),
                ..Default::default()
            };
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
                crate::delete::Deleted::Kept("the original changed after Switch verified the copy.".into()),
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
    fn late_away_summary_does_not_hide_later_turns_from_copy_verification() {
        use serde_json::json;
        check_retained_turns(
            &[
                json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"content":"one"}}),
                json!({"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"content":"first"}}),
                json!({"type":"user","uuid":"u2","parentUuid":"a1","message":{"content":"two"}}),
                json!({"type":"assistant","uuid":"a2","parentUuid":"u2","message":{"content":"second"}}),
                json!({"type":"system","subtype":"away_summary","uuid":"n","parentUuid":"a1"}),
            ],
            2..4,
        );
    }

    #[test]
    fn parallel_tool_results_are_both_required_in_a_copy() {
        use serde_json::json;
        check_retained_turns(
            &[
                json!({"type":"user","uuid":"u","parentUuid":null,"message":{"content":"run both"}}),
                json!({"type":"assistant","uuid":"c1","parentUuid":"u","message":{"content":[{"type":"tool_use","id":"t1"}]}}),
                json!({"type":"assistant","uuid":"c2","parentUuid":"c1","message":{"content":[{"type":"tool_use","id":"t2"}]}}),
                json!({"type":"user","uuid":"r1","parentUuid":"c1","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}),
                json!({"type":"user","uuid":"r2","parentUuid":"c2","message":{"content":[{"type":"tool_result","tool_use_id":"t2"}]}}),
                json!({"type":"assistant","uuid":"a","parentUuid":"r2","message":{"content":"both ran"}}),
            ],
            3..4,
        );
    }

    fn check_retained_turns(turns: &[serde_json::Value], missing: std::ops::Range<usize>) {
        use serde_json::json;
        let dir = crate::testing::Scratch::created("retained-fork");
        let original = dir.join("old.jsonl");
        let copy = dir.join("new.jsonl");
        let mut source = vec![owner("a")];
        source.extend_from_slice(turns);
        write(&original, &source);
        let request = Requested {
            original: "old".into(),
            copy: "new".into(),
            from: "a".into(),
            to: "b".into(),
            before: stamp(&original).unwrap(),
            checked: None,
        };
        let mut copied =
            vec![owner("b"), json!({"type":"derived-from","sessionId":"new","sessions":[{"id":"old","via":"fork"}]})];
        copied.extend(turns.iter().cloned().map(|mut row| {
            row["sessionId"] = json!("new");
            row
        }));
        write(&copy, &copied);
        assert_eq!(verified_copy(&original, &copy, Some(&request)), Some(Verification::Complete(request.before)));
        copied.drain(missing.start + 2..missing.end + 2);
        write(&copy, &copied);
        assert_eq!(verified_copy(&original, &copy, Some(&request)), Some(Verification::Keep));
    }

    #[test]
    fn a_fork_must_cover_assistants_across_compaction_and_respect_rewinds() {
        use serde_json::json;
        let dir = crate::testing::Scratch::created("account-chain");
        let original = dir.join("old.jsonl");
        let copy = dir.join("new.jsonl");
        let user = json!({"type":"user","uuid":"u","parentUuid":null,"sessionId":"new","message":{"content":"hello"}});
        let reply =
            json!({"type":"assistant","uuid":"a","parentUuid":"u","sessionId":"new","message":{"content":"reply"}});
        let last =
            json!({"type":"user","uuid":"last","parentUuid":"boundary","sessionId":"new","message":{"content":"last"}});
        let boundary = json!({"type":"system","subtype":"compact_boundary","uuid":"boundary","parentUuid":null,"logicalParentUuid":"a"});
        let mut source = vec![
            owner("a"),
            user.clone(),
            reply.clone(),
            boundary.clone(),
            last.clone(),
            json!({"type":"user","uuid":"removed","parentUuid":"last","message":{"content":"removed"}}),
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
        assert_eq!(verify(&records), Some(Verification::Keep), "missing rewind record");
        records.push(json!({"type":"last-prompt","rewound":true,"leafUuid":"last","sessionId":"new"}));
        assert_eq!(verify(&records), Some(Verification::Complete(request.before)));
        assert_eq!(verify(&records[..4]), Some(Verification::Keep));
        // Finish the file at the first cancellation check inside the wait.
        // No timing dependency on scheduling the writer and the verifier.
        let mut polls = 0;
        let retried = check_written_copy(&original, &copy, Some(&request), || {
            polls += 1;
            if polls == 2 {
                write(&copy, &records);
            }
            false
        });
        assert_eq!(retried, Some((Verification::Complete(request.before), stamp(&copy).unwrap())));
        records[4]["logicalParentUuid"] = json!("last");
        assert_eq!(verify(&records), Some(Verification::Keep), "cycle");
        records[4]["logicalParentUuid"] = json!("u");
        assert_eq!(verify(&records), Some(Verification::Keep), "assistant off the copied chain");
        records.remove(3);
        assert_eq!(verify(&records), Some(Verification::Keep), "missing assistant");
    }

    #[test]
    fn a_fork_must_keep_queued_instructions_and_non_message_records() {
        use serde_json::json;
        for record in [
            json!({"type":"attachment","uuid":"q","parentUuid":"u","attachment":{"type":"queued_command","prompt":"also run tests"}}),
            json!({"type":"queue-operation","operation":"enqueue","content":"also run tests"}),
            json!({"type":"system","subtype":"local_command","uuid":"s","parentUuid":"u","content":"done"}),
            json!({"type":"agent-setting","agentSetting":"review"}),
            json!({"type":"custom-title","customTitle":"review"}),
            json!({"type":"last-prompt","lastPrompt":"review"}),
        ] {
            check_retained_turns(
                &[
                    json!({"type":"user","uuid":"u","parentUuid":null,"message":{"content":"start"}}),
                    record,
                    json!({"type":"assistant","uuid":"a","parentUuid":"u","message":{"content":"done"}}),
                ],
                1..2,
            );
        }
    }

    #[test]
    fn a_fork_need_not_hold_bookkeeping_or_the_announcement_of_a_recorded_call() {
        use serde_json::json;
        let dir = crate::testing::Scratch::created("fork-records");
        let (original, copy) = (dir.join("old.jsonl"), dir.join("new.jsonl"));
        let call = |id: &str| {
            json!({"type":"assistant","uuid":"a","parentUuid":"u","sessionId":id,"message":{"content":[
                {"type":"tool_use","id":"t","name":"Write","input":{"file_path":"a.txt"}}]}})
        };
        let user =
            |id: &str| json!({"type":"user","uuid":"u","parentUuid":null,"sessionId":id,"message":{"content":"go"}});
        let started = json!({"type":"call-started","toolUseId":"t","name":"Write","input":{"file_path":"a.txt"}});
        let unheard = json!({"type":"call-started","toolUseId":"t2","name":"Write","input":{"file_path":"b.txt"}});
        let fork = json!({"type":"derived-from","sessionId":"new","sessions":[{"id":"old","via":"fork"}]});
        let verify = |extra: &[serde_json::Value]| {
            let mut records = vec![owner("a"), user("old")];
            records.extend_from_slice(extra);
            records.push(call("old"));
            write(&original, &records);
            write(&copy, &[owner("b"), fork.clone(), user("new"), call("new")]);
            let before = stamp(&original).unwrap();
            let request = Requested {
                original: "old".into(),
                copy: "new".into(),
                from: "a".into(),
                to: "b".into(),
                before,
                checked: None,
            };
            verified_copy(&original, &copy, Some(&request)) == Some(Verification::Complete(before))
        };
        assert!(verify(&[
            json!({"type":"api-request-route","provider":"p","credential":"c"}),
            json!({"type":"repl-mode","replMode":true}),
            json!({"type":"file-history-delta","messageId":"a","backup":{}}),
            started.clone(),
        ]));
        assert!(!verify(&[started, unheard]), "a call whose own message never came");
        assert!(!verify(&[json!({"type":"something-new"})]));
    }

    #[test]
    fn a_fork_cannot_be_proved_with_an_unknown_attachment_on_both_sides() {
        use serde_json::json;
        let dir = crate::testing::Scratch::created("fork-unknown-attachment");
        let original = dir.join("old.jsonl");
        let copy = dir.join("new.jsonl");
        for (kind, complete) in [("environment", true), ("future_kind", false)] {
            let attachment = json!({"type":"attachment","uuid":"x","parentUuid":"u","attachment":{"type":kind}});
            let prompt = |session| {
                json!({"type":"user","uuid":"u","parentUuid":null,
                "sessionId":session,"message":{"content":"go"}})
            };
            let fork = json!({"type":"derived-from","sessionId":"new","sessions":[{"id":"old","via":"fork"}]});
            write(&original, &[owner("a"), prompt("old"), attachment.clone()]);
            write(&copy, &[owner("b"), fork, prompt("new"), attachment]);
            let before = stamp(&original).unwrap();
            let request = Requested {
                original: "old".into(),
                copy: "new".into(),
                from: "a".into(),
                to: "b".into(),
                before,
                checked: None,
            };
            assert_eq!(
                verified_copy(&original, &copy, Some(&request)),
                Some(if complete { Verification::Complete(before) } else { Verification::Keep }),
            );
        }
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
