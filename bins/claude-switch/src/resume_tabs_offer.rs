//! Keeping the offer to reopen tabs small. An offer that is not answered stays saved beside the
//! tabs opened meanwhile, so that neither is lost; left at that, every run would add its tabs to
//! the offer and one Reopen would some day start dozens of programs. Four things bound it:
//!
//! - a row is one tab: the same session, an OpenCode tab in the same folder, or a new
//!   conversation with the same draft in the same folder is not kept twice ([`key`]);
//! - a row whose session no longer exists leaves the offer ([`AppState::prune_tab_offer`]);
//! - a row that was offered in [`OFFERS_MAX`] runs and each time left unanswered while other tabs
//!   were opened leaves the ordinary offer ([`partition`]). A run in which nothing was opened does not
//!   count: nothing grows then, and a start that crashed at once must not use the tabs up;
//! - at most [`OFFER_CAP`] rows are offered. Only rows ignored before are left out for it, the
//!   oldest first: every tab that was open when a window last ended is always offered.

use claude_switch_core::sessions::folder_key;

use super::{Entry, Restore, RestoreTabs};
use crate::state::AppState;

/// A row offered and ignored in this many runs is not offered again.
pub(super) const OFFERS_MAX: u8 = 3;
/// An update-forced reopen may have failed or been interrupted while ordinary reopening was
/// disabled. Keep its rows for manual retry.
pub(super) const UPDATE_RETRY: u8 = u8::MAX - 1;
pub(super) const MANUAL: u8 = u8::MAX;
/// The most rows offered at once, counting those ignored before.
pub(super) const OFFER_CAP: usize = 20;

impl Restore {
    pub(super) fn paused_row(&self) -> Option<&Entry> {
        if let Some(super::RestorePause::Version(row, _)) = &self.pause { Some(row) } else { None }
    }

    /// The paused row is already owned by the batch. Keep other rows from a reread in order.
    pub(super) fn without_paused(&self, mut rows: Vec<Entry>) -> Vec<Entry> {
        if let Some(paused) = self.paused_row() {
            let key = paused.answer_key();
            if let Some(index) = rows.iter().position(|row| row.id == paused.id && row.answer_key() == key) {
                rows.remove(index);
            }
        }
        rows
    }

    pub(super) fn retry_count(&self) -> usize {
        if self.deferred.is_empty() { self.kept.len() } else { self.deferred.len() }.min(OFFER_CAP)
    }

    pub(super) fn take_retry_rows(&mut self) -> std::collections::VecDeque<Entry> {
        let count = self.retry_count();
        if self.deferred.is_empty() {
            self.kept.drain(..count).collect()
        } else {
            self.deferred.drain(..count).collect()
        }
    }
}

/// What makes two rows the same tab.
pub(super) fn key(row: &Entry) -> String {
    if let Some(native) = &row.native {
        format!("native\n{}", native.session)
    } else if row.opencode && row.has_saved_draft() {
        // A session can have independent drafts in different windows.
        // Only an identical copy (apart from focus and offer age) can replace it.
        row.answer_key()
    } else if let Some(oc) = &row.opencode_chat {
        match (&oc.session, &oc.planned_session) {
            (Some(sid), _) => format!("opencode-chat\nsession\n{sid}"),
            (None, Some(psid)) => format!("opencode-chat\nplanned\n{psid}"),
            (None, None) => {
                let draft = oc.draft.as_deref().unwrap_or("");
                let unsent: Vec<(&str, &str)> =
                    oc.unsent.iter().map(|u| (u.id.as_str(), u.text.full.as_str())).collect();
                format!("opencode-chat\nblank\n{}\n{draft}\n{unsent:?}", folder_key(&row.cwd))
            }
        }
    } else if let Some(sid) = &row.opencode_companion {
        format!("opencode-terminal\nsession\n{sid}")
    } else if row.opencode {
        format!("opencode\n{}", folder_key(&row.cwd))
    } else if row.id.is_empty() {
        let draft = row.draft.as_ref();
        let (text, files) = (draft.map_or("", |d| d.text.as_str()), draft.map(|d| &d.files));
        format!("new\n{}\n{}\n{}\n{files:?}\n{text}", folder_key(&row.cwd), row.account, draft.is_some_and(|d| d.shell))
    } else {
        row.id.to_ascii_lowercase()
    }
}

/// The rows of a saved file that are offered: in their order (the tabs of the last run first),
/// without those ignored often enough, and at most [`OFFER_CAP`] where rows ignored before can be
/// left out for it.
pub(super) fn partition(rows: Vec<Entry>, deferred: &mut std::collections::VecDeque<Entry>) -> Vec<Entry> {
    let mut room = OFFER_CAP.saturating_sub(rows.iter().filter(|r| r.offered == 0).count());
    rows.into_iter()
        .filter_map(|mut row| {
            if row.offered == 0 {
                Some(row)
            } else if row.offered < OFFERS_MAX && room > 0 {
                room -= 1;
                Some(row)
            } else {
                if row.has_saved_draft() || matches!(row.offered, MANUAL | UPDATE_RETRY) {
                    if row.offered != UPDATE_RETRY {
                        row.offered = MANUAL;
                    }
                    deferred.push_back(row);
                }
                None
            }
        })
        .collect()
}

impl AppState {
    pub(super) fn update_retry_rows(&self) -> Vec<Entry> {
        // Both an unresolved terminal and an unconfirmed picker still own the offer.
        let pending = self.tabs.list.iter().filter_map(|tab| tab.pending_terminal_row()).collect();
        let keeps = |row: &Entry| row.offered == UPDATE_RETRY || row.retired();
        self.rows_to_save(pending).into_iter().filter(keeps).collect()
    }

    /// The offer is on screen and waits for an answer.
    fn offer_waits(&self) -> bool {
        self.scanned
            && !self.restore.started
            && !self.restore.pending.is_empty()
            && self.win_file.restore_tabs == RestoreTabs::Ask
    }

    /// Rows owned by this window's live tabs, with native-opening placeholders supplied by their
    /// `NativeOpenJob` (with live draft, pictures, and active state) plus any waiting native
    /// endpoint pickers owned by this window (review-6 point 1).
    pub(super) fn own_tab_rows(&self, launched: bool) -> Vec<Entry> {
        let extra = self
            .native_open_jobs
            .iter()
            .filter_map(|j| self.native_open_job_save_entry(j))
            .chain(self.pending_native_endpoints.iter().filter_map(|p| p.save_entry()));
        super::autosave::union(super::rows(&self.tabs, launched), extra)
    }

    /// The rows to write: the open tabs (`own`), then what is kept beside them (the offer not
    /// yet answered, a tab waiting for its question, a crashed first window's tabs). An offer
    /// that waits while this window has tabs of its own is being ignored in this run: its rows
    /// are written as ignored once more than they were read.
    pub(super) fn rows_to_save(&self, own: Vec<Entry>) -> Vec<Entry> {
        let ignored = u8::from(self.offer_waits() && !own.is_empty());
        let offer = self.restore.paused_row().into_iter().chain(&self.restore.pending).map(|row| {
            let mut row = row.clone();
            row.offered = row.offered.saturating_add(ignored);
            // A fresh draft's approval is valid for retries in this batch, not a later startup.
            if row.fresh() {
                row.approval = None;
            }
            row
        });
        let rest = self
            .restore
            .waiting
            .iter()
            .chain(&self.restore.kept)
            .chain(&self.restore.deferred)
            .chain(&self.restore.retired)
            .chain(self.autosave.carried())
            .cloned()
            .chain(self.pending_native_endpoints.iter().filter_map(|p| p.save_entry()))
            .chain(self.native_open_jobs.iter().filter_map(|j| self.native_open_job_save_entry(j)));
        super::autosave::union(own, offer.chain(rest))
    }

    /// After a scan: rows of the offer whose session no longer exists leave it, as Reopen would
    /// only report them. A scan that found no session at all proves nothing (it may have
    /// failed), and a row with a draft stays for its text.
    pub fn prune_tab_offer(&mut self) {
        if !self.scanned || self.sessions.is_empty() || self.restore.started || self.restore.pending.is_empty() {
            return;
        }
        let before = self.restore.pending.len();
        let by_id = &self.by_id;
        self.restore.pending.retain(|row| row.id.is_empty() || row.draft.is_some() || by_id.contains_key(&row.id));
        if self.restore.pending.len() != before {
            self.autosave_soon(std::time::Instant::now());
        }
    }
}
