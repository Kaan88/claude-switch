//! Deleting a session from the list, and the original after "Open a copy" or a handover: the
//! transcript and its own folder go to the Recycle Bin (`claude_switch_core::delete`), its own
//! marks and kept summary are removed. Refused while it runs, is open in a tab or is pinned,
//! checked again at the moment of deletion. See DESIGN.md, "Deleting a session".

use crate::text_hint::TextHint;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use claude_switch_core::Session;
use claude_switch_core::delete::{Bin, ManualError, Outcome};
use claude_switch_core::sessions::Stamp as FileStamp;
use mdshared_app::job::Job;
use mdshared_ui::menu::{Item, MarkedItem};

use crate::dialogs::{Dialog, Pending};
use crate::source::Source;
use crate::state::{AppState, PollJob, poll_job};

/// How many Recycle Bin deletes may wait at once behind a wedged Explorer.
const MAX_DELETE_IN_FLIGHT: usize = 4;

/// Confirmed identity of a session chosen for manual Delete, carried from confirmation to the
/// delete worker so a UUID collision or concurrent edit cannot redirect deletion to another file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedDelete {
    pub id: String,
    pub title: String,
    pub folder: String,
    pub file: PathBuf,
    pub canonical: Option<PathBuf>,
    pub stamp: Option<FileStamp>,
}

/// Marks to transfer to a verified copy under the delete lock, only after all safety checks pass.
#[derive(Clone, Debug)]
pub struct CarryCopy {
    pub title: String,
    /// The user gave the original its title.
    pub given: bool,
    pub copy: String,
    pub copy_file: PathBuf,
}

/// Proof of handover delivery and original transcript coverage, re-verified under the writer/delete
/// lock right before recycling the original session.
#[derive(Clone, Debug)]
pub struct HandoverDeleteProof {
    pub coverage: claude_switch_core::handed_over::Coverage,
    pub successor_id: String,
    pub successor_file: PathBuf,
    pub expected_prompt_digest: String,
}

/// Identity and coverage invariants re-verified under the delete lock right before moving anything.
#[derive(Clone, Debug, Default)]
pub struct DeleteGuard {
    pub canonical: Option<PathBuf>,
    pub stamp: Option<FileStamp>,
    pub coverage: Option<crate::auto_handover::Stamp>,
    /// The account copy's transcript and its stamp at verification. Sibling
    /// files can change without either transcript changing.
    pub account_copy: Option<AccountCopyProof>,
    pub carry_copy: Option<CarryCopy>,
    /// An account copy that Undo removes: it must hold no message this original lacks.
    pub nothing_new_since: Option<PathBuf>,
    /// Verified handover coverage and successor delivery proof (rechecked under lock).
    pub handover_proof: Option<HandoverDeleteProof>,
}

#[derive(Clone, Debug)]
pub struct AccountCopyProof {
    pub original: crate::auto_handover::Stamp,
    pub copy: PathBuf,
    pub verified: crate::auto_handover::Stamp,
}

enum WorkerOutcome {
    Done(Outcome),
    NeedsPermanent { why: String },
    Changed,
    Refused(String),
}

/// A session deletion running off the window thread.
pub struct PendingDelete {
    pub id: String,
    title: String,
    file: PathBuf,
    after: Option<&'static str>,
    manual_target: Option<ConfirmedDelete>,
    carried_copy: bool,
    job: Job<WorkerOutcome>,
}

pub const DELETE_ROW: u32 = 67;
/// The row menu's "Open a copy, then delete the original…".
pub const COPY_DELETE: u32 = 68;

/// The real Recycle Bin; in tests a bin that refuses everything, so that a test that forgets
/// to give its own folder can never touch the real Recycle Bin.
pub fn default_bin() -> Arc<dyn Bin> {
    #[cfg(not(test))]
    return Arc::new(claude_switch_core::delete::RecycleBin);
    #[cfg(test)]
    return Arc::new(NoBin);
}

#[cfg(test)]
struct NoBin;

#[cfg(test)]
impl Bin for NoBin {
    fn recycle(&self, _: &std::path::Path) -> std::io::Result<()> {
        Err(std::io::Error::other("tests have no Recycle Bin"))
    }

    fn remove_permanently(&self, _: &std::path::Path) -> std::io::Result<()> {
        Err(std::io::Error::other("tests have no Recycle Bin"))
    }
}

/// A copy whose original is deleted once the copy's transcript has been verified.
pub struct AfterCopy {
    pub original: String,
    pub title: String,
    /// The user gave the original its title.
    pub given: bool,
    pub copy: String,
    /// Where the copy's transcript appears.
    pub copy_file: PathBuf,
    /// The tab the copy runs in, when it runs in one: closed before the copy was verified, the
    /// original is kept.
    pub tab: Option<u64>,
    /// Original transcript canonical path, handle stamp, and last conversation turn uuid
    /// captured before copying.
    pub original_canonical: Option<PathBuf>,
    pub original_stamp: Option<FileStamp>,
    pub last_turn_uuid: Option<String>,
}

/// How a deletion went.
#[derive(Debug, PartialEq, Eq)]
pub enum Deleted {
    /// The transcript (and its folder, if it had one) are in the Recycle Bin.
    Done,
    /// The transcript (and its folder, if it had one) were deleted permanently.
    Permanent,
    /// The transcript is in the Recycle Bin; something else was not done (the reason).
    Partly(String),
    /// The transcript was deleted permanently; something else was not done (the reason).
    PartlyPermanent(String),
    /// Nothing was deleted (the reason).
    Kept(String),
    /// `--demo`: nothing was deleted.
    Demo,
}

/// The row menu's item, disabled with the reason as its hint.
pub fn row_item(block: Option<&'static str>) -> Item<u32> {
    Item::new(DELETE_ROW, "Delete session…").enabled(block.is_none()).text_hint(block.unwrap_or(""))
}

/// The row menu's copy-then-delete item, disabled with the reason the original could not be
/// deleted (a running original can still be copied, but not deleted: so this item waits).
pub fn copy_item(block: Option<&'static str>) -> Item<u32> {
    Item::new(COPY_DELETE, "Open a copy, then delete the original…")
        .enabled(block.is_none())
        .text_hint(block.unwrap_or(""))
}

/// The row menu's items with the destructive pair in the error ink (2026-12-01: toolkit
/// `Item::danger`); every other item is an ordinary one. The ids are not changed.
pub fn marked(items: Vec<Item<u32>>) -> Vec<MarkedItem<u32>> {
    items.into_iter().map(|i| if matches!(i.id, DELETE_ROW | COPY_DELETE) { i.danger() } else { i.into() }).collect()
}

impl AppState {
    /// Why session `id` cannot be deleted now, as a short hint; `None` when it can.
    pub fn delete_block(&self, id: &str) -> Option<&'static str> {
        if self.delete_jobs.iter().any(|job| job.id == id) {
            Some("Deleting")
        } else if self.running_ids.contains(id) || self.native_locked_elsewhere(id).is_some() {
            Some("Running")
        } else if self.tab_holds(id) {
            Some("Open in a tab")
        } else if self.marks.pinned(id) {
            Some("Pinned")
        } else {
            None
        }
    }

    /// A tab of this window holds `id` (running, sleeping, native, or a deferred stream tab waiting to resume).
    fn tab_holds(&self, id: &str) -> bool {
        self.tabs.list.iter().any(|t| {
            if t.native_session_id() == Some(id) {
                return true;
            }
            let matches = t.session.as_deref() == Some(id)
                || t.resume_id.as_deref() == Some(id)
                || t.stream.as_ref().and_then(|s| s.waiting_resume_id()) == Some(id);
            matches && (t.any_running() || t.waiting_to_resume() || (self.source.is_demo() && t.term.ended.is_none()))
        })
    }

    fn capture_confirmed_delete(&self, s: &Session) -> Result<ConfirmedDelete, String> {
        let title = self.title_of(s).to_owned();
        let folder =
            if s.cwd.as_os_str().is_empty() { "no folder recorded".to_owned() } else { s.cwd.display().to_string() };
        let (canonical, stamp) = if self.source.is_demo() {
            (None, None)
        } else {
            let meta = std::fs::symlink_metadata(&s.file)
                .map_err(|e| format!("Could not read {}: {e}. Nothing was deleted.", s.file.display()))?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(format!("{} is not a plain file. Nothing was deleted.", s.file.display()));
            }
            let canonical = std::fs::canonicalize(&s.file)
                .map_err(|e| format!("Could not resolve {}: {e}. Nothing was deleted.", s.file.display()))?;
            let f = std::fs::File::open(&s.file)
                .map_err(|e| format!("Could not open {}: {e}. Nothing was deleted.", s.file.display()))?;
            let stamp = FileStamp::of_file(&f)
                .ok_or_else(|| format!("Could not inspect {}. Nothing was deleted.", s.file.display()))?;
            (Some(canonical), Some(stamp))
        };
        Ok(ConfirmedDelete { id: s.id.clone(), title, folder, file: s.file.clone(), canonical, stamp })
    }

    pub fn delete_action(&mut self, action: u32) {
        let Some(s) = self.selected_session().cloned() else { return };
        if s.is_native() && action == COPY_DELETE {
            self.warn(
                "Not available for native sessions",
                "Use Open a copy or Delete session for native sessions.".into(),
            );
            return;
        }
        if let Some(block) = self.delete_block(&s.id) {
            self.warn("Not deleted", block_text(block));
            return;
        }
        if self.ambiguous_ids.contains(&s.id.to_ascii_lowercase()) {
            self.warn(
                "Not deleted",
                "Another account holds a transcript with the same session id. Nothing was deleted.".into(),
            );
            return;
        }
        let account = self.current().slug.clone();
        if action == COPY_DELETE {
            let (session, slug) = (s.id.clone(), account.clone());
            if self.defer_for_profiles(Some(&account), move |st, _| {
                if st.selected.as_deref() == Some(&session) && st.current().slug == slug {
                    st.delete_action(action);
                }
            }) {
                return;
            }
        }
        let mut text = self.delete_text(&s, action == COPY_DELETE);
        let (title, ok, then) = match action {
            DELETE_ROW => {
                let target = match self.capture_confirmed_delete(&s) {
                    Ok(t) => t,
                    Err(why) => {
                        self.error("Not deleted", why);
                        return;
                    }
                };
                ("Delete session?", "Delete", Pending::Delete { target, permanent: false })
            }
            COPY_DELETE => {
                // The carry warning that "Open a copy" would show is part of this one confirmation.
                if let Some(carry) = self.source.carry_warning(&self.config, &s, &account) {
                    text = format!(
                        "{carry}

{text}"
                    );
                }
                (
                    "Open a copy, then delete the original?",
                    "Open copy",
                    Pending::Copy {
                        id: s.id.clone(),
                        approval: Some(self.resume_approval(&s.id, &account, None)),
                        account,
                        delete: true,
                        automatic: false,
                        folder: None,
                    },
                )
            }
            _ => return,
        };
        self.confirm_scroll = 0.0;
        self.dialog = Some(Dialog::Confirm { title: title.into(), text, ok: ok.into(), then });
    }

    /// The confirmation's text: which session, where, what happens to it.
    pub fn delete_text(&self, s: &Session, after_copy: bool) -> String {
        let folder =
            if s.cwd.as_os_str().is_empty() { "no folder recorded".to_owned() } else { s.cwd.display().to_string() };
        let mut text = format!("\u{201c}{}\u{201d}\nFolder: {folder}\n\n", self.title_of(s));
        if after_copy {
            text.push_str(
                "A copy opens in the CLI. Once Claude Code has written the copy's transcript, the original's \
                 transcript and its own folder are moved to the Recycle Bin. If the original still runs or is \
                 open in a tab then, it is kept.",
            );
        } else if s.is_native() {
            text.push_str("Its transcript, undo data, and subagent records are moved to the Recycle Bin.");
        } else {
            text.push_str("Its transcript and its own folder (subagents, tool results) are moved to the Recycle Bin.");
        }
        text.push_str(
            " You can restore them from there. Its Claude Switch name, topic, marks and summary are removed.",
        );
        if s.desktop_id.is_some() {
            text.push_str("\n\nThe desktop app keeps its own record of this session and may still list it.");
        }
        if self.source.is_demo() {
            text.push_str("\n\nDemo: nothing is deleted.");
        }
        text
    }

    /// The list's Delete button: checks again, starts the Recycle Bin (or confirmed permanent)
    /// delete off the window thread, and reports the outcome when it finishes.
    pub fn delete_confirmed(&mut self, now: Instant, target: ConfirmedDelete, permanent: bool) {
        let title = target.title.clone();
        if let Some(immediate) = self.queue_manual_delete(target, permanent) {
            self.report_delete(now, &title, immediate, None);
        }
    }

    /// Says how a deletion went. `after` names what came first (the copy, the handover), which
    /// went well either way.
    pub fn report_delete(&mut self, now: Instant, title: &str, result: Deleted, after: Option<&str>) {
        let lead = after.map_or_else(String::new, |a| format!("{a} "));
        match result {
            Deleted::Done => self.toast(format!("Moved \u{201c}{title}\u{201d} to the Recycle Bin"), now),
            Deleted::Permanent => self.toast(format!("Deleted \u{201c}{title}\u{201d} permanently"), now),
            Deleted::Demo => self.toast(format!("Demo: \u{201c}{title}\u{201d} was not deleted"), now),
            Deleted::Partly(why) => self.warn(
                "Session partly deleted",
                format!("{lead}The transcript of \u{201c}{title}\u{201d} is in the Recycle Bin, but {why}"),
            ),
            Deleted::PartlyPermanent(why) => self.warn(
                "Session partly deleted",
                format!("{lead}The transcript of \u{201c}{title}\u{201d} was deleted permanently, but {why}"),
            ),
            Deleted::Kept(why) if after.is_some() => self
                .warn("The original session was kept", format!("{lead}\u{201c}{title}\u{201d} was not deleted: {why}")),
            Deleted::Kept(why) => self.error("Not deleted", why),
        }
    }

    /// Starts moving session `id` to the Recycle Bin on a worker thread, after fast checks on the
    /// window thread, carrying identity/coverage guards rechecked under the delete lock.
    pub fn start_delete_guarded(
        &mut self,
        now: Instant,
        id: &str,
        title: String,
        unattended: bool,
        after: Option<&'static str>,
        guard: DeleteGuard,
    ) {
        if let Some(immediate) = self.queue_delete(id, title.clone(), unattended, after, guard) {
            self.report_delete(now, &title, immediate, after);
        }
    }

    fn queue_manual_delete(&mut self, target: ConfirmedDelete, permanent: bool) -> Option<Deleted> {
        if let Some(block) = self.delete_block(&target.id) {
            return Some(Deleted::Kept(block_text(block)));
        }
        if self.ambiguous_ids.contains(&target.id.to_ascii_lowercase()) {
            return Some(Deleted::Kept(
                "Another account holds a transcript with the same session id. Nothing was deleted.".into(),
            ));
        }
        let Source::Real(roots) = &self.source else { return Some(Deleted::Demo) };
        if self.delete_jobs.len() >= MAX_DELETE_IN_FLIGHT {
            return Some(Deleted::Kept(
                "All the slots for moving sessions to the Recycle Bin are taken: Explorer is not answering.".into(),
            ));
        }
        let roots = roots.clone();
        let config = self.config.clone();
        let owned_id = target.id.clone();
        let file = target.file.clone();
        let title = target.title.clone();
        let recycle = Arc::clone(&self.recycle);
        let moved_to = self.marks.handed_over_to(&owned_id).filter(|to| self.marks.pinned(to)).map(str::to_owned);
        let worker_id = owned_id.clone();
        let worker_file = file.clone();
        let expected_canonical = target.canonical.clone();
        let expected_stamp = target.stamp;
        if self.details_reader.as_ref().is_some_and(|r| r.id == owned_id) {
            self.details_reader = None;
        }
        let job = match Job::start(self.wake_fn(), move |_, _| {
            let changed = std::cell::Cell::new(false);
            let also = || -> Result<(), String> {
                let meta = std::fs::symlink_metadata(&worker_file).map_err(|_| {
                    changed.set(true);
                    "changed".to_owned()
                })?;
                if !meta.is_file() || meta.file_type().is_symlink() {
                    changed.set(true);
                    return Err("changed".into());
                }
                if let Some(expected) = &expected_canonical {
                    let real = std::fs::canonicalize(&worker_file).map_err(|_| {
                        changed.set(true);
                        "changed".to_owned()
                    })?;
                    if &real != expected {
                        changed.set(true);
                        return Err("changed".into());
                    }
                }
                if let Some(expected) = expected_stamp {
                    let f = std::fs::File::open(&worker_file).map_err(|_| {
                        changed.set(true);
                        "changed".to_owned()
                    })?;
                    if FileStamp::of_file(&f) != Some(expected) {
                        changed.set(true);
                        return Err("changed".into());
                    }
                }
                let saved = claude_switch_core::marks::Marks::load(&roots).map_err(|e| e.to_string())?;
                if !saved.pinned(&worker_id) {
                    return Ok(());
                }
                match moved_to.as_deref() {
                    Some(to) if !saved.pinned(to) => Err(PIN_NOT_SAVED.into()),
                    _ => Err(block_text("Pinned")),
                }
            };
            if permanent {
                match claude_switch_core::delete::delete_permanently(
                    &roots,
                    &config,
                    &worker_id,
                    &worker_file,
                    recycle.as_ref(),
                    also,
                ) {
                    Ok(outcome) => WorkerOutcome::Done(outcome),
                    Err(_) if changed.get() => WorkerOutcome::Changed,
                    Err(e) => WorkerOutcome::Refused(e.to_string()),
                }
            } else {
                match claude_switch_core::delete::delete_manual(
                    &roots,
                    &config,
                    &worker_id,
                    &worker_file,
                    recycle.as_ref(),
                    also,
                ) {
                    Ok(outcome) => WorkerOutcome::Done(outcome),
                    Err(ManualError::NeedsPermanent { why, .. }) => WorkerOutcome::NeedsPermanent { why },
                    Err(_) if changed.get() => WorkerOutcome::Changed,
                    Err(ManualError::Refused(e)) => WorkerOutcome::Refused(e.to_string()),
                }
            }
        }) {
            Ok(job) => job,
            Err(e) => return Some(Deleted::Kept(e.to_string())),
        };
        self.delete_jobs.push(PendingDelete {
            id: owned_id,
            title,
            file,
            after: None,
            manual_target: Some(target),
            carried_copy: false,
            job,
        });
        None
    }

    /// Validates and queues a delete worker; returns `Some(result)` if finished immediately
    /// without spawning (demo or refusal), or `None` once the worker is running.
    fn queue_delete(
        &mut self,
        id: &str,
        title: String,
        unattended: bool,
        after: Option<&'static str>,
        guard: DeleteGuard,
    ) -> Option<Deleted> {
        let Some(s) = self.by_id.get(id).map(|&i| self.sessions[i].clone()) else {
            return Some(Deleted::Kept("It is no longer in the list. Refresh and try again.".into()));
        };
        if let Some(block) = self.delete_block(id) {
            return Some(Deleted::Kept(block_text(block)));
        }
        if self.ambiguous_ids.contains(&id.to_ascii_lowercase()) {
            return Some(Deleted::Kept(
                "Another account holds a transcript with the same session id. Nothing was deleted.".into(),
            ));
        }
        let Source::Real(roots) = &self.source else { return Some(Deleted::Demo) };
        if self.delete_jobs.len() >= MAX_DELETE_IN_FLIGHT {
            return Some(Deleted::Kept(
                "All the slots for moving sessions to the Recycle Bin are taken: Explorer is not answering.".into(),
            ));
        }
        let roots = roots.clone();
        let config = self.config.clone();
        let owned_id = id.to_owned();
        let file = s.file.clone();
        let recycle = Arc::clone(&self.recycle);
        // This window moved the pin to the session `id` was handed over to, but that save has not
        // gone through yet: as saved, `id` is still pinned. "Unpin it first" would be wrong
        // here (it shows unpinned), so the notice says what is really waiting (the 0.1.9 review).
        let moved_to = self.marks.handed_over_to(id).filter(|to| self.marks.pinned(to)).map(str::to_owned);
        let worker_id = owned_id.clone();
        let worker_file = file.clone();
        let carried_copy = guard.carry_copy.is_some();
        if self.details_reader.as_ref().is_some_and(|r| r.id == id) {
            self.details_reader = None;
        }
        let job = match Job::start(self.wake_fn(), move |_, _| {
            let also = || -> Result<(), String> {
                let meta = std::fs::symlink_metadata(&worker_file)
                    .map_err(|e| format!("Could not read transcript: {e}. Nothing was deleted."))?;
                if !meta.is_file() || meta.file_type().is_symlink() {
                    return Err("The transcript is no longer a plain file. Nothing was deleted.".into());
                }
                if let Some(expected) = &guard.canonical {
                    let real = std::fs::canonicalize(&worker_file)
                        .map_err(|e| format!("Could not resolve transcript: {e}. Nothing was deleted."))?;
                    if &real != expected {
                        return Err("This session now points to a different file. Nothing was deleted.".into());
                    }
                }
                if let Some(expected) = guard.stamp {
                    let f = std::fs::File::open(&worker_file)
                        .map_err(|e| format!("Could not open transcript: {e}. Nothing was deleted."))?;
                    if FileStamp::of_file(&f) != Some(expected) {
                        return Err("The original transcript changed before deletion. Nothing was deleted.".into());
                    }
                }
                if let Some(original) = &guard.nothing_new_since
                    && !crate::copy_undo::nothing_new(original, &worker_file)
                {
                    return Err(crate::copy_undo::KEPT_USED.into());
                }
                if let Some(proof) = &guard.account_copy {
                    if !claude_switch_core::duplicates::sibling_folder_covered(&worker_file, &proof.copy) {
                        return Err(crate::account_copy::FILES_UNVERIFIED.into());
                    }
                    if crate::auto_handover::stamp(&worker_file) != Some(proof.original) {
                        return Err("The original changed after Switch verified the copy.".into());
                    }
                    if crate::auto_handover::stamp(&proof.copy) != Some(proof.verified) {
                        return Err("The copy changed after Switch verified its history.".into());
                    }
                }
                if let Some(cov_stamp) = guard.coverage {
                    let ok = if cov_stamp.allows_skill_tail() {
                        crate::auto_handover::covers_skill_tail(&worker_file, cov_stamp)
                    } else {
                        crate::auto_handover::covers(&worker_file, cov_stamp)
                    };
                    if !ok {
                        return Err("The original has turns the handover does not cover. Nothing was deleted.".into());
                    }
                }
                if let Some(proof) = &guard.handover_proof {
                    if !proof.coverage.successor.eq_ignore_ascii_case(&proof.successor_id)
                        || proof
                            .successor_file
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .is_none_or(|stem| !stem.eq_ignore_ascii_case(&proof.successor_id))
                    {
                        return Err(
                            "The handover successor identity does not match its recorded transcript. Nothing was deleted."
                                .into(),
                        );
                    }
                    proof.coverage.verify(&worker_file).map_err(|_| {
                        "The original transcript changed since the handover was prepared. Nothing was deleted."
                            .to_owned()
                    })?;
                    let succ_meta = std::fs::symlink_metadata(&proof.successor_file).map_err(|_| {
                        "The handover successor transcript is no longer on disk. Nothing was deleted.".to_owned()
                    })?;
                    if !succ_meta.is_file() || succ_meta.file_type().is_symlink() {
                        return Err(
                            "The handover successor transcript is no longer a plain file. Nothing was deleted.".into(),
                        );
                    }
                    if !claude_switch_core::handed_over::prompt_delivered(
                        &proof.successor_file,
                        &proof.expected_prompt_digest,
                    ) {
                        return Err(
                            "The exact handover text could not be verified in the successor transcript. Nothing was deleted."
                                .into(),
                        );
                    }
                }
                if let Some(carry) = &guard.carry_copy {
                    // Its last message alone does not tell that what came before it is there too.
                    crate::account_copy::whole_copy(&worker_file, &carry.copy_file, &carry.copy)?;
                    // Check every delete precondition and Recycle Bin acceptance BEFORE moving
                    // marks/pins to the copy so a refusal leaves marks untouched.
                    let plan = claude_switch_core::delete::plan(&worker_file, &worker_id).map_err(|e| e.to_string())?;
                    let projects_roots = claude_switch_core::delete::account_projects_roots(&config);
                    if !claude_switch_core::delete::in_account_projects(&plan.transcript, &projects_roots) {
                        return Err(format!(
                            "{} is outside configured account folders. Nothing was deleted.",
                            plan.transcript.display()
                        ));
                    }
                    let (ambiguous, partial) = claude_switch_core::sessions::ambiguous_transcript_ids(&config);
                    if partial {
                        return Err(
                            "Could not check all account folders for duplicate session ids. Nothing was deleted."
                                .into(),
                        );
                    }
                    if ambiguous.contains(&worker_id.to_ascii_lowercase()) {
                        return Err(
                            "Another account holds a transcript with the same session id. Nothing was deleted.".into(),
                        );
                    }
                    let items: Vec<&std::path::Path> =
                        std::iter::once(plan.transcript.as_path()).chain(plan.folder.as_deref()).collect();
                    recycle.check(&items).map_err(|e| {
                        format!(
                            "It was kept: {e}, so it cannot go to the Recycle Bin. Delete it from the list to be asked about deleting it permanently. Nothing was deleted."
                        )
                    })?;
                    claude_switch_core::delete::check_room(recycle.as_ref(), &items)
                        .map_err(|e| format!("It was kept: {e}. Nothing was deleted."))?;
                    let mut saved = claude_switch_core::marks::Marks::load(&roots).map_err(|e| e.to_string())?;
                    saved.carry_name(&carry.copy, &carry.copy_file, &carry.title, carry.given);
                    saved.set_parent(&carry.copy, &worker_id);
                    saved.set_handed_over_to(&worker_id, &carry.copy);
                    if saved.pinned(&worker_id) {
                        saved.pin(&carry.copy, &carry.copy_file, true);
                        saved.pin(&worker_id, &worker_file, false);
                    }
                    saved.save(&roots).map_err(|e| e.to_string())?;
                    return Ok(());
                }
                let saved = claude_switch_core::marks::Marks::load(&roots).map_err(|e| e.to_string())?;
                if !saved.pinned(&worker_id) {
                    return Ok(());
                }
                match moved_to.as_deref() {
                    Some(to) if !saved.pinned(to) => Err(PIN_NOT_SAVED.into()),
                    _ => Err(block_text("Pinned")),
                }
            };
            let delete = if unattended {
                claude_switch_core::delete::delete_unattended
            } else {
                claude_switch_core::delete::delete
            };
            match delete(&roots, &config, &worker_id, &worker_file, recycle.as_ref(), also) {
                Ok(outcome) => WorkerOutcome::Done(outcome),
                Err(e) => WorkerOutcome::Refused(e.to_string()),
            }
        }) {
            Ok(job) => job,
            Err(e) => return Some(Deleted::Kept(e.to_string())),
        };
        self.delete_jobs.push(PendingDelete {
            id: owned_id,
            title,
            file,
            after,
            manual_target: None,
            carried_copy,
            job,
        });
        None
    }

    /// Applies the post-delete cleanup on the window thread once the worker succeeded.
    fn finish_delete(&mut self, id: &str, file: &std::path::Path, outcome: Outcome, carried_copy: bool) -> Deleted {
        let Source::Real(roots) = &self.source else { return Deleted::Demo };
        let roots = roots.clone();
        let permanent = outcome.permanent;
        let mut problems = Vec::new();
        if let Some(e) = &outcome.folder_error {
            let folder = outcome.plan.folder.as_deref().unwrap_or(file).display();
            let verb = if permanent { "was not deleted permanently" } else { "was not moved" };
            problems.push(format!("its folder {folder} {verb} ({e})."));
        }
        if let Some(link) = &outcome.plan.linked_folder {
            problems.push(format!("{} is a link and was left in place.", link.display()));
        }
        self.drain_marks();
        if carried_copy {
            let _ = self.refresh_marks();
        }
        if self.marks_read_only {
            if self.marks.forget_or_keep_parent(id) {
                problems.push("its marks were not removed: marks.json is read-only in this window.".into());
            }
        } else if let Err(e) = self.marks.forget_recycled(&roots, id) {
            problems.push(format!("its marks were not removed yet ({e})."));
        }
        if let Err(e) = self.forget_meaning_of(id) {
            problems.push(format!("its kept summary was not removed ({e})."));
        }
        // Its "request declined because the tab was closed" notice goes with it, once the rest did.
        if problems.is_empty() {
            self.forget_closed_request(id);
        }
        self.drop_session(id);
        if problems.is_empty() {
            if permanent { Deleted::Permanent } else { Deleted::Done }
        } else if permanent {
            Deleted::PartlyPermanent(problems.join(" "))
        } else {
            Deleted::Partly(problems.join(" "))
        }
    }

    fn ask_permanent_delete(&mut self, target: ConfirmedDelete, why: &str) {
        let text = format!(
            "\u{201c}{}\u{201d}\nFolder: {}\n\nThis session cannot be moved to the Recycle Bin ({why}).\n\n\
             If you continue, its transcript and its own folder will be deleted permanently and will NOT go to the \
             Recycle Bin. This cannot be undone.",
            target.title, target.folder
        );
        // Asked when a worker ends, whatever is open by then: a review keeps its edits in the strip.
        self.park_open_review(Instant::now());
        self.confirm_scroll = 0.0;
        self.dialog = Some(Dialog::Confirm {
            title: "Delete permanently?".into(),
            text,
            ok: "Delete permanently".into(),
            then: Pending::Delete { target, permanent: true },
        });
    }

    fn ask_delete_again_after_change(&mut self, now: Instant, id: &str, title: &str) {
        if self.ambiguous_ids.contains(&id.to_ascii_lowercase()) {
            self.report_delete(
                now,
                title,
                Deleted::Kept(
                    "Another account holds a transcript with the same session id. Nothing was deleted.".into(),
                ),
                None,
            );
            return;
        }
        let Some(s) = self.by_id.get(id).map(|&i| self.sessions[i].clone()) else {
            self.report_delete(
                now,
                title,
                Deleted::Kept("The session changed and is no longer in the list. Nothing was deleted.".into()),
                None,
            );
            return;
        };
        let target = match self.capture_confirmed_delete(&s) {
            Ok(t) => t,
            Err(why) => {
                self.report_delete(now, title, Deleted::Kept(why), None);
                return;
            }
        };
        let body = self.delete_text(&s, false);
        let text = format!(
            "This session's transcript changed since you were last asked. Confirm again to delete the updated session.\n\n{body}"
        );
        self.park_open_review(now);
        self.confirm_scroll = 0.0;
        self.dialog = Some(Dialog::Confirm {
            title: "Delete session?".into(),
            text,
            ok: "Delete".into(),
            then: Pending::Delete { target, permanent: false },
        });
    }

    /// Drains finished Recycle Bin delete workers, updating the list only on success.
    pub fn take_delete_jobs(&mut self, now: Instant) -> bool {
        if self.delete_jobs.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut still = Vec::new();
        for pending in std::mem::take(&mut self.delete_jobs) {
            match poll_job(&pending.job) {
                PollJob::Pending => still.push(pending),
                PollJob::Done(WorkerOutcome::Done(outcome)) => {
                    let result = self.finish_delete(&pending.id, &pending.file, outcome, pending.carried_copy);
                    self.report_delete(now, &pending.title, result, pending.after);
                    changed = true;
                }
                PollJob::Done(WorkerOutcome::NeedsPermanent { why }) => {
                    if let Some(target) = pending.manual_target {
                        self.ask_permanent_delete(target, &why);
                    } else {
                        self.report_delete(now, &pending.title, Deleted::Kept(why), pending.after);
                    }
                    changed = true;
                }
                PollJob::Done(WorkerOutcome::Changed) => {
                    if pending.manual_target.is_some() {
                        self.ask_delete_again_after_change(now, &pending.id, &pending.title);
                    } else {
                        self.report_delete(
                            now,
                            &pending.title,
                            Deleted::Kept("The transcript changed before deletion. Nothing was deleted.".into()),
                            pending.after,
                        );
                    }
                    changed = true;
                }
                PollJob::Done(WorkerOutcome::Refused(why)) => {
                    self.report_delete(now, &pending.title, Deleted::Kept(why), pending.after);
                    if self.selected.as_deref() == Some(pending.id.as_str()) {
                        self.load_details(&pending.id, false);
                    }
                    changed = true;
                }
                PollJob::Panicked => {
                    let why = "The Recycle Bin worker stopped unexpectedly.".to_owned();
                    self.report_delete(now, &pending.title, Deleted::Kept(why), pending.after);
                    if self.selected.as_deref() == Some(pending.id.as_str()) {
                        self.load_details(&pending.id, false);
                    }
                    changed = true;
                }
            }
        }
        self.delete_jobs = still;
        changed
    }

    /// Runs an unattended delete through the worker and waits for it (tests only).
    #[cfg(test)]
    pub fn delete_session(&mut self, id: &str) -> Deleted {
        self.delete_session_as(id, true)
    }

    /// Runs a delete through the worker and waits for it (tests only).
    #[cfg(test)]
    pub fn delete_session_as(&mut self, id: &str, unattended: bool) -> Deleted {
        let title = self.by_id.get(id).map(|&i| self.title_of(&self.sessions[i]).to_owned()).unwrap_or_default();
        if let Some(immediate) = self.queue_delete(id, title, unattended, None, DeleteGuard::default()) {
            return immediate;
        }
        let pending = self.delete_jobs.pop().expect("queued delete job");
        let deadline = Instant::now() + std::time::Duration::from_secs(8);
        loop {
            match poll_job(&pending.job) {
                PollJob::Pending => {
                    assert!(Instant::now() < deadline, "the delete worker did not finish");
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                PollJob::Done(WorkerOutcome::Done(outcome)) => {
                    return self.finish_delete(&pending.id, &pending.file, outcome, pending.carried_copy);
                }
                PollJob::Done(WorkerOutcome::NeedsPermanent { why }) => return Deleted::Kept(why),
                PollJob::Done(WorkerOutcome::Changed) => {
                    return Deleted::Kept("The transcript changed before deletion. Nothing was deleted.".into());
                }
                PollJob::Done(WorkerOutcome::Refused(why)) => return Deleted::Kept(why),
                PollJob::Panicked => return Deleted::Kept("The Recycle Bin worker stopped unexpectedly.".into()),
            }
        }
    }

    /// Waits for all in-flight delete workers to finish (tests only).
    #[cfg(test)]
    pub fn settle_delete_jobs(&mut self, now: Instant) {
        let deadline = Instant::now() + std::time::Duration::from_secs(8);
        loop {
            self.take_delete_jobs(now);
            if self.delete_jobs.is_empty() {
                return;
            }
            assert!(Instant::now() < deadline, "the delete worker did not finish");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Removes a deleted session's kept summary, in memory and in `meaning.json`.
    fn forget_meaning_of(&mut self, id: &str) -> Result<(), String> {
        self.meaning.cache.digests.remove(id);
        // A run in the background saves its own copy of the cache: it leaves this one out too.
        self.meaning.forgotten.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_owned());
        let Source::Real(roots) = &self.source else { return Ok(()) };
        let path = claude_switch_core::meaning::Cache::path(roots);
        let mut cache = claude_switch_core::meaning::Cache::load(&path);
        if cache.digests.remove(id).is_some() {
            cache.save(&path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Takes a deleted session out of the list now; the rescan that follows confirms it.
    fn drop_session(&mut self, id: &str) {
        self.sessions.retain(|s| s.id != id);
        self.by_id = self.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        self.all_groups = claude_switch_core::sessions::group_by_folder(&self.sessions);
        self.archive_picks.remove(id);
        if self.selected.as_deref() == Some(id) {
            self.selected = None;
            self.details_reader = None;
        }
        self.rebuild_threads();
        self.rebuild_view();
        if self.selected.is_none() {
            self.select_first();
        }
        self.refresh(Instant::now());
    }

    /// After "Open a copy" with the option: captures the source's identity and last conversation
    /// message uuid, then waits for the copy's transcript to contain that history before deleting.
    pub fn delete_after_copy(&mut self, original: &Session, copy: &str, account: &str, tab: Option<u64>) {
        let Ok(a) = claude_switch_core::account(&self.config, account) else { return };
        let copy_file = crate::view::handover_transcript(&a.cli_dir, &original.cwd, copy);
        let original_canonical = std::fs::canonicalize(&original.file).ok();
        let original_stamp = std::fs::File::open(&original.file).ok().and_then(|f| FileStamp::of_file(&f));
        let last_turn_uuid = last_conversation_uuid(&original.file);
        let title = self.title_of(original).to_owned();
        self.copy_deletes.push(AfterCopy {
            original: original.id.clone(),
            given: self.is_given_name(&original.id, &title),
            title,
            copy: copy.to_owned(),
            copy_file,
            tab,
            original_canonical,
            original_stamp,
            last_turn_uuid,
        });
    }

    /// Deletes the originals whose copies have been verified (tab alive and copy holds the
    /// source's last conversation message); keeps those whose copy's tab closed first or whose
    /// source history could not be verified. True when something was shown.
    pub fn check_copy_deletes(&mut self, now: Instant) -> bool {
        let mut shown = false;
        for job in std::mem::take(&mut self.copy_deletes) {
            // Check tab liveness FIRST so a dead tab that only wrote a partial copy never deletes
            // the original.
            if job.tab.is_some_and(|t| self.tabs.get(t).is_none_or(|t| !t.any_running())) {
                let why = "its copy's tab closed before Claude Code finished writing the copy.".to_owned();
                self.report_delete(now, &job.title, Deleted::Kept(why), Some("The copy was not verified."));
                shown = true;
                continue;
            }
            let (Some(last_uuid), Some(canonical), Some(stamp)) =
                (job.last_turn_uuid.as_deref(), job.original_canonical.clone(), job.original_stamp)
            else {
                let why = "the original's history could not be verified before copying.".to_owned();
                self.report_delete(now, &job.title, Deleted::Kept(why), Some("The copy was not verified."));
                shown = true;
                continue;
            };
            if copy_written(&job.copy_file, &job.copy, last_uuid) {
                let guard = DeleteGuard {
                    canonical: Some(canonical),
                    stamp: Some(stamp),
                    carry_copy: Some(CarryCopy {
                        title: job.title.clone(),
                        given: job.given,
                        copy: job.copy.clone(),
                        copy_file: job.copy_file.clone(),
                    }),
                    ..Default::default()
                };
                self.start_delete_guarded(now, &job.original, job.title, true, Some("The copy is open."), guard);
                shown = true;
            } else {
                self.copy_deletes.push(job);
            }
        }
        shown
    }
}

/// Largest transcript read when checking copy completeness.
const COPY_CHECK_READ: usize = 64 * 1024 * 1024;

/// Returns the last `user` or `assistant` record's `uuid` in `file` (refusing symlinks and
/// oversized files).
fn last_conversation_uuid(file: &std::path::Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(file).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let bytes = claude_switch_core::read_bounded(file, COPY_CHECK_READ).ok()?;
    let mut last = None;
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else { continue };
        if matches!(v["type"].as_str(), Some("user" | "assistant"))
            && let Some(uuid) = v["uuid"].as_str().filter(|u| !u.is_empty())
        {
            last = Some(uuid.to_owned());
        }
    }
    last
}

/// The copy's transcript holds both a record with `sessionId == copy` and the source's last
/// conversation message (`last_uuid`): it is written, and the worker can compare the two.
fn copy_written(file: &std::path::Path, copy: &str, last_uuid: &str) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(file) else { return false };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return false;
    }
    let Ok(bytes) = claude_switch_core::read_bounded(file, COPY_CHECK_READ) else { return false };
    let mut has_copy_id = false;
    let mut has_last_turn = false;
    for line in bytes.split(|&b| b == b'\n') {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else { continue };
        if v["sessionId"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(copy)) {
            has_copy_id = true;
        }
        if matches!(v["type"].as_str(), Some("user" | "assistant")) && v["uuid"].as_str() == Some(last_uuid) {
            has_last_turn = true;
        }
        if has_copy_id && has_last_turn {
            return true;
        }
    }
    false
}

/// Why an original whose pin moved in this window, but not yet in marks.json, is kept.
const PIN_NOT_SAVED: &str = "its pin moved to the new session, but marks.json could not be saved yet (another window was writing it), so as saved it is still pinned. Switch saves it again; delete the original by hand after that.";

fn block_text(block: &str) -> String {
    match block {
        "Deleting" => "It is already being moved to the Recycle Bin.".into(),
        "Running" => "It is running. Close it first.".into(),
        "Open in a tab" => "It is open in a tab. Close the tab first.".into(),
        "Pinned" => "It is pinned. Unpin it first.".into(),
        other => other.into(),
    }
}

#[cfg(test)]
mod tests;
