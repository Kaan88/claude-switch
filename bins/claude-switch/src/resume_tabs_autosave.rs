//! Crash safety: the saved tabs (`terminal-tabs.json`) and `window.ini` follow the window while
//! it runs, not only at a clean close, so a frozen PC or a killed process reopens the tabs of
//! that run rather than those of the run before.
//!
//! Nothing is written on a timer by itself: an event that may have changed what is saved (input,
//! a finished job such as the poll that learns a tab's session, a window move) asks for a check
//! [`SETTLE`] later, and a slow check every [`SAFETY`] catches whatever came another way. This is
//! a throttle, not a debounce: a check already due is not pushed back by later events, so during
//! continuous activity there is at most one check every [`SETTLE`]. A check encodes what would be
//! saved and writes only when that differs from what this window last wrote. It never scans
//! processes: the running poll (every five seconds) already keeps each tab's session id current,
//! and a tab whose live record is missing for the moment, or whose program has just ended, keeps
//! the id it was opened with or last verified as (`rows`).
//!
//! The write itself (a lock, a read of the file to compare, a temporary file flushed to disk and a
//! rename) runs on the writer thread (`save_queue`), one at a time, so a busy disk never stalls a
//! frame, a key or a click; the UI thread only compares text. The next check waits until the write
//! before it has ended and its result is applied (the written text is the next baseline): a check
//! asked for meanwhile, also the one after input that opened or closed a tab
//! ([`AppState::checkpoint_input`]), runs at the wake that write's end sends, with the tabs as they
//! are then, so a burst of input is one write. Every synchronous write (the exit, dismissing the
//! offer) first waits for a write still under way ([`AppState::autosave_drain`]), so the order of
//! writes and the conflict check stay those of a single thread.
//!
//! A second window writes neither file while it runs. Its tabs go to a file of its own instead
//! (`side`), which the next first window takes in when this window ended without closing.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use claude_switch_core::Refusal;
use mdshared_ui::infobar::{InfoBar, Severity};

#[cfg(test)]
use super::encode;
#[cfg(test)]
use super::rows;
use super::side::{Left, Side};
use super::{Entry, RestoreTabs, UNREAD_TITLE, encode_with, path, pictures::Files, saved_id};
use crate::save_queue::{self, Poll, Ticket};
use crate::state::AppState;

/// How long after a change the check runs: a burst of changes (a drag, a restore) is one write.
pub const SETTLE: Duration = Duration::from_millis(1500);
/// The slow check, for changes no event announced; also how often a second window tries to
/// claim the handover channel (its first window may have ended without closing).
pub const SAFETY: Duration = Duration::from_secs(10);
/// A write that failed is tried again after this, doubled after each failure up to
/// [`BACKOFF_MAX`].
const BACKOFF: Duration = Duration::from_secs(10);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// The info bar's action that makes this window's tabs the saved ones after a conflict.
pub const TAKE_OVER: u32 = 0x4700_0000;
/// The info bar's action that reads the saved tabs again after they could not be read.
pub const REREAD: u32 = 0x4700_0001;
pub(crate) const BLOCKED_TITLE: &str = "Terminal tabs are not being saved";

/// One file's write as planned on the UI thread and done on the writer's.
struct Planned {
    pictures: Files,
    file: PathBuf,
    text: String,
    /// The saved tabs: replaced only if the file still holds this (`None`: no file).
    baseline: Option<String>,
}

type Outcome = Option<(String, Result<(), Refusal>)>;

#[derive(Default)]
pub(crate) struct Done {
    pictures: Files,
    tabs: Outcome,
    window: Outcome,
    /// A second window's own file.
    side: Outcome,
}

/// Retries of one file after a failed write.
#[derive(Default)]
pub(super) struct Retry {
    reported: bool,
    failures: u32,
    at: Option<Instant>,
}

impl Retry {
    pub(super) fn waiting(&self, now: Instant) -> bool {
        self.at.is_some_and(|at| at > now)
    }

    /// True when this failure is to be reported (the first since the last success).
    pub(super) fn failed(&mut self, now: Instant) -> bool {
        let wait = BACKOFF.saturating_mul(1 << self.failures.min(5)).min(BACKOFF_MAX);
        self.failures += 1;
        self.at = Some(now + wait);
        !std::mem::replace(&mut self.reported, true)
    }

    pub(super) fn succeeded(&mut self) {
        *self = Self::default();
    }
}

#[derive(Default)]
pub struct Autosave {
    /// When the next check is due.
    pub due: Option<Instant>,
    /// window.ini as this window last read or wrote it.
    window: Option<String>,
    pub(super) tabs_retry: Retry,
    window_retry: Retry,
    /// The write under way on the writer thread.
    pub(crate) writing: Option<Ticket<Done>>,
    /// Another window replaced the saved tabs: this one writes none until the user takes over.
    pub(crate) blocked: bool,
    /// Saved rows this window keeps beside its own tabs: those of a first window that ended
    /// without closing, once this second window took its place.
    carried: Vec<Entry>,
    /// When a second window next tries to claim the handover channel.
    next_claim: Option<Instant>,
    /// The saved tabs could not be read at the start: nothing is written over them until a
    /// read succeeds (tried again at every slow check, and from the info bar).
    pub(crate) unread: bool,
    /// Leave the private file for a later window on explicit close.
    leave_private: bool,
    /// This window took a first window's place (`inherit_tab_restore`) while it could not read
    /// the saved tabs: once it can, they are carried beside its own.
    pub(super) carry_when_read: bool,
    next_reread: Option<Instant>,
    /// This window's own tabs file while it is a second window (`side`).
    side: Option<Side>,
    /// Files of windows that ended without closing whose rows this window took in: removed once
    /// the saved tabs hold them (or the user dismissed them).
    adopted: Vec<Left>,
    /// Older side files already superseded by the files we are adopting.
    pub(super) absorbed: std::collections::BTreeSet<String>,
    /// Monotonic counter bumped whenever an OpenCode tab stages a Send / TakeBack checkpoint.
    opencode_gen: u64,
    /// `opencode_gen` captured by the currently running `self.writing` write (0 when none).
    writing_opencode_gen: u64,
    /// OpenCode tabs `(tab_id, required_gen)` waiting for a completed disk write before
    /// dispatching their staged Send / TakeBack commands.
    pending_opencode: Vec<(u64, u64)>,
}

impl Autosave {
    pub(super) fn retire_own_side(&mut self) {
        if let Some(side) = self.side.take() {
            self.adopt(side.left());
        }
    }

    pub(super) fn stamp(&self, text: String, file: &std::path::Path, baseline: Option<&str>) -> String {
        let mut names = baseline.map(super::disk::receipts).unwrap_or_default();
        names.extend(self.absorbed.iter().cloned());
        names.retain(|name| !matches!(file.with_file_name(name).try_exists(), Ok(false)));
        names.extend(self.adopted.iter().map(|left| left.name().to_owned()));
        super::disk::with_receipts(text, &names)
    }
    pub fn window_written(&mut self, text: String) {
        self.window = Some(text);
    }

    /// The saved tabs of a first window that ended without closing, kept beside this window's.
    pub(super) fn carried(&self) -> &[Entry] {
        &self.carried
    }

    pub(super) fn forget_carried(&mut self) {
        self.carried.clear();
    }

    /// `rows`, which the first window left, are kept beside this window's tabs from here on.
    pub(super) fn carry(&mut self, rows: Vec<Entry>) {
        self.carried = rows;
    }

    /// Rows of `left` are among those this window offers to reopen.
    pub(super) fn adopt(&mut self, left: Left) {
        self.adopted.push(left);
    }

    /// The saved tabs now hold everything this window took in from other windows' files (or the
    /// user dismissed it): those files go.
    pub(super) fn saved_adopted(&mut self) {
        self.adopted.drain(..).for_each(Left::remove);
        self.absorbed.clear();
    }
}

/// The handover channel, when this window could claim it: `Some` with its listener (`None` in
/// tests, which never touch the real channel), `None` while another window holds it.
#[cfg(not(test))]
fn claim_channel() -> Option<Option<crate::handover_pipe::Listener>> {
    match crate::handover_pipe::claim() {
        crate::handover_pipe::Claim::Mine(listener) => Some(Some(listener)),
        _ => None,
    }
}

#[cfg(test)]
thread_local! {
    /// The test's stand-in for a channel no other window holds.
    pub(crate) static CHANNEL_FREE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn claim_channel() -> Option<Option<crate::handover_pipe::Listener>> {
    CHANNEL_FREE.with(std::cell::Cell::get).then_some(None)
}

fn run(tabs: Option<Planned>, window: Option<Planned>, side: Option<Planned>) -> Done {
    Done {
        pictures: tabs.as_ref().map(|p| p.pictures.clone()).unwrap_or_default(),
        side: side.map(|p| {
            let result = super::disk::write(&p.file, &p.text, None, &p.pictures);
            (p.text, result)
        }),
        tabs: tabs.map(|p| {
            let result = super::disk::write(&p.file, &p.text, Some(p.baseline.as_deref()), &p.pictures);
            (p.text, result)
        }),
        window: window.map(|p| {
            let result = crate::winfile::save_text(Some(&p.file), &p.text);
            (p.text, result)
        }),
    }
}

impl AppState {
    /// A user action that can change the tabs or the text in a message box has finished: the
    /// tabs are handed to the writer thread now, not at the next check. This never waits for the
    /// disk. While a write is under way the check is due at once instead, and runs at the wake
    /// that write's end sends (`autosave_collect`, then the timer), with the tabs as they are then:
    /// the latest state is what is written, after the write before it.
    pub(crate) fn checkpoint_input(&mut self, now: Instant) {
        if self.source.window_file().is_none() || self.quit {
            return;
        }
        self.autosave_collect(now);
        if self.autosave.writing.is_some() {
            self.autosave.due = Some(now);
            return;
        }
        let side = self.side_plan(now);
        let tabs = self.tabs_plan(now);
        self.autosave_write(tabs, None, side, now);
        // A compare refused above (written here, in tests): keep this edit in our private file
        // now. On the writer thread the refusal makes the check due at once (`autosave_apply`).
        if self.autosave.blocked && self.autosave.writing.is_none() {
            let side = self.side_plan(now);
            self.autosave_write(None, None, side, now);
        }
    }

    /// A setting kept in window.ini changed (`save_window`): window.ini is handed to the writer
    /// thread now, or due at once while a write is under way. A wait after a failed write is
    /// cut short, as this was asked for.
    pub(crate) fn autosave_window_now(&mut self, now: Instant) {
        if self.source.window_file().is_none() || self.quit {
            return;
        }
        self.autosave.window_retry.at = None;
        self.autosave_collect(now);
        if self.autosave.writing.is_some() {
            self.autosave.due = Some(now);
            return;
        }
        let window = self.window_plan(now);
        self.autosave_write(None, window, None, now);
    }

    /// Stages an OpenCode Send/TakeBack checkpoint for `tab_id` and guarantees the staged command
    /// is never dispatched until a disk write carrying that record has completed (or immediately
    /// when saved-tab persistence is disabled). If another write is in flight, queues behind it.
    pub(crate) fn checkpoint_opencode(&mut self, tab_id: u64, now: Instant) {
        if self.quit {
            return;
        }
        self.autosave.opencode_gen += 1;
        let seq = self.autosave.opencode_gen;
        if let Some(pane) = self.tabs.get_mut(tab_id).and_then(|t| t.opencode_chat.as_mut()) {
            pane.tag_staged_ops(seq);
        } else {
            return;
        }
        self.autosave.pending_opencode.push((tab_id, seq));
        self.autosave_collect(now);
        let _ = self.drive_opencode_checkpoints(now);
    }

    fn drive_opencode_checkpoints(&mut self, now: Instant) -> bool {
        if self.autosave.pending_opencode.is_empty() || self.quit {
            return false;
        }
        if self.autosave.writing.is_some() {
            self.autosave.due = Some(now);
            return false;
        }
        let target_gen = self.autosave.opencode_gen;
        let persistence_disabled = self.source.window_file().is_none()
            || (self.win_file.restore_tabs == RestoreTabs::Never && !self.restore.after_update);
        if persistence_disabled {
            return self.dispatch_opencode_checkpoints(target_gen, now);
        }
        // Cut short any backoff after a prior write failure: this save was explicitly requested.
        self.autosave.tabs_retry.at = None;
        let side = self.side_plan(now);
        let tabs = self.tabs_plan(now);
        if side.is_none() && tabs.is_none() {
            return self.rollback_opencode_checkpoints(
                target_gen,
                "Could not save before sending — the message is still in the box.",
                now,
            );
        }
        self.autosave_write(tabs, None, side, now)
    }

    fn dispatch_opencode_checkpoints(&mut self, up_to_gen: u64, now: Instant) -> bool {
        let mut ready_tabs = Vec::new();
        self.autosave.pending_opencode.retain(|&(tab_id, req_gen)| {
            if req_gen <= up_to_gen {
                if !ready_tabs.contains(&tab_id) {
                    ready_tabs.push(tab_id);
                }
                false
            } else {
                true
            }
        });
        if ready_tabs.is_empty() {
            return false;
        }
        for tab_id in ready_tabs {
            if let Some(pane) = self.tabs.get_mut(tab_id).and_then(|t| t.opencode_chat.as_mut()) {
                let _ = pane.dispatch_staged_ops(up_to_gen);
            }
        }
        self.autosave_soon(now);
        true
    }

    fn rollback_opencode_checkpoints(&mut self, up_to_gen: u64, notice: &str, now: Instant) -> bool {
        let mut failed_tabs = Vec::new();
        self.autosave.pending_opencode.retain(|&(tab_id, req_gen)| {
            if req_gen <= up_to_gen {
                if !failed_tabs.contains(&tab_id) {
                    failed_tabs.push(tab_id);
                }
                false
            } else {
                true
            }
        });
        if failed_tabs.is_empty() {
            return false;
        }
        let mut changed = false;
        for tab_id in failed_tabs {
            if let Some(pane) = self.tabs.get_mut(tab_id).and_then(|t| t.opencode_chat.as_mut()) {
                changed |= pane.rollback_staged_ops(up_to_gen, notice);
            }
        }
        if changed {
            self.autosave_soon(now);
            self.opencode_chat_wake()();
        }
        changed
    }

    /// Hands the planned writes to the writer thread (in tests: writes them here and applies the
    /// result). True when something was shown.
    fn autosave_write(
        &mut self,
        tabs: Option<Planned>,
        window: Option<Planned>,
        side: Option<Planned>,
        now: Instant,
    ) -> bool {
        if tabs.is_none() && window.is_none() && side.is_none() {
            return false;
        }
        let captured_gen = if (tabs.is_some() || side.is_some()) && !self.autosave.pending_opencode.is_empty() {
            self.autosave.opencode_gen
        } else {
            0
        };
        if save_queue::inline() {
            return self.finish_autosave_write(run(tabs, window, side), false, captured_gen, now);
        }
        self.autosave.writing_opencode_gen = captured_gen;
        self.autosave.writing = Some(save_queue::submit(self.wake_fn(), move || run(tabs, window, side)));
        false
    }

    /// After the window opened: window.ini as read is the baseline, and the slow check starts.
    pub fn autosave_start(&mut self, now: Instant) {
        if self.source.window_file().is_none() {
            return;
        }
        self.autosave.window = Some(self.window_text());
        self.autosave.due = Some(now + SAFETY);
        // Temporary files a crash left between a write and its rename: only Switch's own names
        // in its own folder, and only stale ones, so another window's write under way is spared.
        if let crate::source::Source::Real(roots) = &self.source {
            let roots = roots.clone();
            let _ = std::thread::Builder::new().name("temp-sweep".into()).spawn(move || {
                claude_switch_core::sweep_app_temp(&roots, claude_switch_core::STALE_TEMP);
                // A folder made by an earlier version took the umask's mode: the owner's alone.
                claude_switch_core::private_app_folder(&roots);
                // Old `.claude.json` backups were kept whole (review F38): scrub them once.
                claude_switch_core::cc_config::scrub_old_backups(&roots);
            });
        }
    }

    /// Something that is saved may have changed: check soon. Only a time is set here.
    pub fn autosave_soon(&mut self, now: Instant) {
        if self.source.window_file().is_none() {
            return;
        }
        let at = now + SETTLE;
        if self.autosave.due.is_none_or(|due| due > at) {
            self.autosave.due = Some(at);
        }
    }

    /// Runs the check when it is due. True when something was shown (the window redraws).
    pub fn autosave_tick(&mut self, now: Instant) -> bool {
        if self.autosave.due.is_none_or(|due| due > now) {
            return false;
        }
        self.autosave.due = Some(now + SAFETY);
        // The exit writes both itself, with its own checks and messages.
        if self.quit {
            return false;
        }
        let mut shown = self.autosave_collect(now);
        if self.autosave.writing.is_some() {
            // The write before has not ended: check again soon.
            self.autosave.due = Some(now + SETTLE);
            return shown;
        }
        self.autosave_claim(now);
        if self.autosave.unread && self.autosave.next_reread.is_none_or(|at| at <= now) {
            self.autosave_reread(now, false);
        }
        let side = self.side_plan(now);
        let tabs = self.tabs_plan(now);
        let window = self.window_plan(now);
        shown |= self.autosave_write(tabs, window, side, now);
        shown | self.autosave_hint()
    }

    /// Applies a write that has ended. True when something was shown.
    pub fn autosave_collect(&mut self, now: Instant) -> bool {
        let Some(ticket) = &self.autosave.writing else { return false };
        let (done, lost) = match ticket.poll() {
            Poll::Pending => return false,
            Poll::Done(done) => (done, false),
            // Nothing is known of it: the baseline stays, so the next check plans it again.
            Poll::Lost => (Done::default(), true),
        };
        self.autosave.writing = None;
        let written_gen = std::mem::take(&mut self.autosave.writing_opencode_gen);
        self.finish_autosave_write(done, lost, written_gen, now)
    }

    /// Waits for a write still under way and applies it, before a synchronous write (the exit,
    /// and rare explicit actions: dismissing the offer, taking over, reading the file again).
    pub fn autosave_drain(&mut self) {
        if let Some(ticket) = self.autosave.writing.take() {
            let written_gen = std::mem::take(&mut self.autosave.writing_opencode_gen);
            let (done, lost) = match ticket.wait() {
                Some(done) => (done, false),
                None => (Done::default(), true),
            };
            let _ = self.finish_autosave_write(done, lost, written_gen, Instant::now());
        }
    }

    fn finish_autosave_write(&mut self, done: Done, lost: bool, written_gen: u64, now: Instant) -> bool {
        let conflict = matches!(&done.tabs, Some((_, Err(Refusal::Invalid(_)))));
        let tab_ok = matches!(&done.tabs, Some((_, Ok(())))) || matches!(&done.side, Some((_, Ok(()))));
        let tab_err = matches!(&done.tabs, Some((_, Err(e))) if !matches!(e, Refusal::Invalid(_)))
            || matches!(&done.side, Some((_, Err(_))));
        let mut shown = self.autosave_apply(done, now) | self.autosave_hint();
        if !self.autosave.pending_opencode.is_empty() && !self.quit {
            if written_gen > 0 {
                if tab_ok {
                    shown |= self.dispatch_opencode_checkpoints(written_gen, now);
                } else if !conflict && (tab_err || lost) {
                    shown |= self.rollback_opencode_checkpoints(
                        written_gen,
                        "Could not save before sending — the message is still in the box.",
                        now,
                    );
                }
            }
            if !self.autosave.pending_opencode.is_empty() {
                shown |= self.drive_opencode_checkpoints(now);
            }
        }
        shown
    }

    fn autosave_apply(&mut self, done: Done, now: Instant) -> bool {
        let mut shown = false;
        match done.tabs {
            Some((text, Ok(()))) => {
                self.restore.set_baseline(text);
                self.restore.pictures = done.pictures;
                self.autosave.tabs_retry.succeeded();
                // What was taken in from other windows' files is in that text (`tabs_to_save`).
                self.autosave.saved_adopted();
            }
            // The file holds what another window wrote: refused, never overwritten. This window's
            // tabs go to its private file at the check that is now due.
            Some((_, Err(Refusal::Invalid(_)))) => {
                self.autosave.blocked = true;
                self.autosave.due = Some(now);
            }
            // Reported once until a write succeeds again.
            Some((_, Err(error))) if self.autosave.tabs_retry.failed(now) => {
                self.error("Could not save terminal tabs", format!("{error} Trying again while Switch runs."));
                shown = true;
            }
            Some((_, Err(_))) | None => {}
        }
        match done.window {
            Some((text, Ok(()))) => {
                self.autosave.window = Some(text);
                self.autosave.window_retry.succeeded();
            }
            Some((_, Err(error))) if self.autosave.window_retry.failed(now) => {
                self.error("Could not save window settings", format!("{error} Trying again while Switch runs."));
                shown = true;
            }
            Some((_, Err(_))) | None => {}
        }
        match done.side {
            Some((text, Ok(()))) => {
                if let Some(side) = &mut self.autosave.side {
                    side.written = Some(text);
                }
                self.autosave.tabs_retry.succeeded();
            }
            Some((_, Err(error))) if self.autosave.tabs_retry.failed(now) => {
                self.error("Could not save terminal tabs", format!("{error} Trying again while Switch runs."));
                shown = true;
            }
            Some((_, Err(_))) | None => {}
        }
        shown
    }

    /// While the saved tabs are not being written (another window replaced them, or they could
    /// not be read), the info bar says so; it comes back whenever the bar is free, until that is
    /// over or the window closes. True when it was shown.
    fn autosave_hint(&mut self) -> bool {
        if self.info.is_some() || self.restore.second_window {
            return false;
        }
        let (text, action, label) = if self.autosave.blocked {
            (
                "Another Switch window replaced the saved tabs. This window keeps its tabs in a private file.",
                TAKE_OVER,
                "Save this window's tabs",
            )
        } else if self.autosave.unread && self.win_file.restore_tabs != RestoreTabs::Never {
            (
                "The saved tabs could not be read, so Switch does not write over them. It keeps this window's tabs \
                 aside meanwhile and tries again by itself while it runs.",
                REREAD,
                "Try again",
            )
        } else {
            return false;
        };
        self.info = Some(InfoBar::new(Severity::Warning, BLOCKED_TITLE, text).action(action, label));
        true
    }

    /// Reads the saved tabs again after they could not be read at the start. Once they can be,
    /// they are offered (or reopened) as at the start and this window saves its tabs from then
    /// on. `asked`: from the info bar, so a failure is said again.
    pub fn autosave_reread(&mut self, now: Instant, asked: bool) {
        if !self.autosave.unread {
            return;
        }
        self.autosave_drain();
        self.autosave.next_reread = Some(now + SAFETY);
        let Some(file) = path(&self.source) else { return };
        match self.restore.load_snapshot(&file) {
            Ok(()) => {
                self.autosave.unread = false;
                self.restore.save_failed = false;
                if self.info.as_ref().is_some_and(|bar| [BLOCKED_TITLE, UNREAD_TITLE].contains(&bar.title())) {
                    self.info = None;
                }
                if std::mem::take(&mut self.autosave.carry_when_read) {
                    // A window that took a first window's place: its rows are kept, not offered.
                    self.carry_baseline();
                } else {
                    // Beside what `offer_loaded` took in meanwhile (files other windows left).
                    self.offer_loaded();
                }
                self.autosave.due = Some(now);
            }
            Err(error) if asked => {
                let text = format!(
                    "{error} The saved file was left unchanged. If this stays, move {} away: Switch then starts a \
                     new one.",
                    file.display()
                );
                self.error(UNREAD_TITLE, text);
            }
            Err(_) => {}
        }
    }

    /// The hint's action: the file as it is now becomes the baseline, and this window's tabs are
    /// written over it at the next check.
    pub fn autosave_take_over(&mut self, now: Instant) {
        self.autosave_drain();
        self.info = None;
        if let Some(file) = path(&self.source)
            && let Err(error) = self.restore.load_snapshot(&file)
        {
            self.error("Could not read saved terminal tabs", error.to_string());
            return;
        }
        self.autosave.blocked = false;
        self.autosave.tabs_retry.succeeded();
        self.autosave.due = Some(now);
    }

    /// A second window whose first window ended without closing (a crash) takes its place: it
    /// claims the handover channel, at most every [`SAFETY`], and then saves as a first window,
    /// keeping the first window's saved tabs beside its own.
    fn autosave_claim(&mut self, now: Instant) {
        if !self.restore.second_window || self.source.is_demo() || self.autosave.next_claim.is_some_and(|at| at > now) {
            return;
        }
        self.autosave.next_claim = Some(now + SAFETY);
        self.claim_first_window();
    }

    /// Claims the handover channel when no other window holds it, and takes the first window's
    /// place (`inherit_tab_restore`). The exit does the same for a second window that is closed
    /// after the first one has gone. True when the channel was claimed.
    pub(crate) fn claim_first_window(&mut self) -> bool {
        // An update restart is pending: its new process takes the place, and its rows stay as the
        // old one left them (neither carried here nor, with reopen Never, emptied).
        if self.restart_pending_elsewhere() {
            return false;
        }
        let Some(listener) = claim_channel() else { return false };
        if let Some(listener) = listener {
            self.compact.listener = Some(listener);
            self.serve_handovers();
        }
        self.inherit_tab_restore();
        true
    }

    /// At the quit, past the saves: whether this is the last Switch window. A second window that
    /// could not take the first window's place, a pending update restart of another process, and
    /// a second window still running all say no; their server must not go with this window.
    pub(crate) fn last_switch_window(&self) -> bool {
        let Some(file) = path(&self.source) else { return false };
        !self.source.is_demo()
            && !self.restore.second_window
            && !self.restart_pending_elsewhere()
            && !super::side::others_running(&file, self.autosave.side.as_ref().map(|s| s.file.as_path()))
    }

    /// The saved tabs as they would be written now; `None` when this window must not write them.
    fn tabs_to_save(&self, pictures: &mut Files) -> Option<String> {
        // A second window never replaces the first window's tabs; an unreadable file is kept. A
        // close that stopped at a failed save (`save_failed` alone) does not end these saves: the
        // window may go on being used.
        if self.restore.second_window || self.autosave.unread || self.autosave.blocked {
            return None;
        }
        if self.win_file.restore_tabs == RestoreTabs::Never && !self.restore.after_update {
            return Some(encode_with(self.update_retry_rows(), pictures));
        }
        // Offered and not yet answered, or being reopened: what is still to come stays saved
        // beside the tabs open now, so neither the offer nor a new tab is lost.
        Some(encode_with(self.rows_to_save(self.own_tab_rows(true)), pictures))
    }

    fn tabs_plan(&mut self, now: Instant) -> Option<Planned> {
        // A session of the window that ended, once open in this one, is this window's tab: closing
        // it here must take it out of the file like any other.
        if !self.autosave.carried.is_empty() {
            let open: std::collections::HashSet<String> =
                self.tabs.list.iter().filter_map(|t| saved_id(t, true)).map(|id| id.to_ascii_lowercase()).collect();
            let open_oc: std::collections::HashSet<String> =
                self.tabs.list.iter().filter_map(crate::tabs::Tab::opencode_chat_session).collect();
            self.autosave.carried.retain(|row| {
                if let Some(oc) = &row.opencode_chat {
                    return row.has_saved_draft() || oc.session.as_deref().is_none_or(|sid| !open_oc.contains(sid));
                }
                row.draft.is_some() || row.id.is_empty() || !open.contains(&row.id.to_ascii_lowercase())
            });
        }
        if self.autosave.tabs_retry.waiting(now) {
            return None;
        }
        let file = path(&self.source)?;
        let mut pictures = Files::new();
        let text = self.autosave.stamp(self.tabs_to_save(&mut pictures)?, &file, self.restore.baseline.as_deref());
        let baseline = self.restore.baseline.clone();
        let unchanged = match &baseline {
            Some(baseline) => *baseline == text,
            // No file yet and nothing to save: nothing to write either.
            None => text == "[]",
        };
        let needs_checkpoint = !self.autosave.pending_opencode.is_empty();
        if unchanged && !needs_checkpoint {
            // The file holds all there is to save, so also whatever was taken in from other
            // windows' files and is still to reopen.
            self.autosave.saved_adopted();
        }
        (!unchanged || needs_checkpoint).then_some(Planned { file, text, baseline, pictures })
    }

    /// The tabs of a window that does not write the saved tabs (a second window, or one whose
    /// saves are blocked or that could not read them), for its own file (`side`): written when
    /// they changed, so that a crash keeps them all the same.
    fn side_plan(&mut self, now: Instant) -> Option<Planned> {
        let tabs_file = path(&self.source)?;
        if self.win_file.restore_tabs == RestoreTabs::Never {
            if let Some(side) = self.autosave.side.take() {
                side.remove();
            }
            return None;
        }
        if !(self.restore.second_window || self.autosave.blocked || self.autosave.unread) {
            // It writes the saved tabs itself (again): its own file goes once they hold its rows.
            self.autosave.retire_own_side();
            return None;
        }
        if self.autosave.tabs_retry.waiting(now) {
            return None;
        }
        let mut pictures = Files::new();
        let text = self.side_text(&tabs_file, &mut pictures);
        if self.autosave.side.is_none() {
            // No tabs yet: no file either.
            if text == "[]" {
                return None;
            }
            self.autosave.side = Side::claim(&tabs_file);
            if self.autosave.side.is_none() && self.autosave.tabs_retry.failed(now) {
                self.error(
                    "Could not save terminal tabs",
                    "Could not claim a private tabs file. Switch will retry.".into(),
                );
            }
        }
        let side = self.autosave.side.as_ref()?;
        (side.written.as_deref() != Some(text.as_str()) || !self.autosave.pending_opencode.is_empty())
            .then(|| Planned { file: side.file.clone(), text, baseline: None, pictures })
    }

    /// Include everything a receipt claims this private file has replaced.
    fn side_text(&self, file: &std::path::Path, pictures: &mut Files) -> String {
        // A conflict leaves the shared snapshot to its new owner; the local tabs are ours.
        let own = self.own_tab_rows(true);
        let rows = if self.autosave.unread || self.autosave.blocked { self.rows_to_save(own) } else { own };
        self.autosave.stamp(encode_with(rows, pictures), file, None)
    }

    pub(crate) fn flush_private_tabs(&mut self) -> Result<(), Refusal> {
        self.autosave_drain();
        let Some(file) = path(&self.source) else { return Ok(()) };
        let mut pictures = Files::new();
        let text = if self.restore.second_window {
            encode_with(self.own_tab_rows(true).into_iter().filter(Entry::has_saved_draft), &mut pictures)
        } else {
            self.side_text(&file, &mut pictures)
        };
        self.autosave.leave_private = text != "[]";
        if self.restore.second_window && !self.autosave.leave_private {
            return Ok(());
        }
        if self.autosave.side.is_none() {
            if text == "[]" {
                return Ok(());
            }
            self.autosave.side = Side::claim(&file);
        }
        let side =
            self.autosave.side.as_mut().ok_or_else(|| Refusal::Io("Could not claim a private tabs file.".into()))?;
        super::disk::write(&side.file, &text, None, &pictures)?;
        side.written = Some(text);
        Ok(())
    }

    pub fn autosave_closed(&mut self) {
        self.autosave_drain();
        if (self.autosave.leave_private
            || !self.restore.second_window
                && (self.autosave.unread || self.autosave.blocked || self.restore.save_failed))
            && self.win_file.restore_tabs != RestoreTabs::Never
        {
            // The fallible save ran before the close was allowed to proceed.
            drop(self.autosave.side.take());
        } else if let Some(side) = self.autosave.side.take() {
            side.remove();
        }
    }

    fn window_plan(&mut self, now: Instant) -> Option<Planned> {
        // A second window writes no window.ini: the settings in it are the first window's. A close
        // that stopped at a failed write does not end these writes.
        if self.restore.second_window || self.autosave.window_retry.waiting(now) {
            return None;
        }
        let file = self.source.window_file()?;
        let text = self.window_text();
        (self.autosave.window.as_ref() != Some(&text)).then_some(Planned {
            file,
            text,
            baseline: None,
            pictures: Files::new(),
        })
    }

    /// Plans and writes the saved tabs now, on this thread. True when written.
    #[cfg(test)]
    pub(crate) fn autosave_tabs(&mut self) -> Result<bool, Refusal> {
        let now = Instant::now();
        let planned = self.tabs_plan(now);
        let done = run(planned, None, None);
        let out = outcome(&done.tabs);
        self.autosave_apply(done, now);
        out
    }

    #[cfg(test)]
    pub(super) fn private_side_path(&self) -> Option<std::path::PathBuf> {
        self.autosave.side.as_ref().map(|s| s.file.clone())
    }

    /// Plans and writes window.ini now, on this thread. True when written.
    #[cfg(test)]
    pub(crate) fn autosave_window(&mut self) -> Result<bool, Refusal> {
        let now = Instant::now();
        let planned = self.window_plan(now);
        let done = run(None, planned, None);
        let out = outcome(&done.window);
        self.autosave_apply(done, now);
        out
    }
}

#[cfg(test)]
fn outcome(done: &Outcome) -> Result<bool, Refusal> {
    match done {
        None => Ok(false),
        Some((_, Ok(()))) => Ok(true),
        Some((_, Err(e))) => Err(Refusal::Invalid(e.to_string())),
    }
}

/// The open tabs' rows, then each further row that is not the same tab as one before it
/// (`offer::key`: the same session, an OpenCode tab in the same folder, a new conversation with
/// the same draft in the same folder). Open tabs are never left out, also not two alike. At most
/// one row stays active: an open tab's, when one is.
pub(super) fn union(rows: Vec<Entry>, extra: impl IntoIterator<Item = Entry>) -> Vec<Entry> {
    use std::collections::HashMap;
    let mut native = HashMap::<_, usize>::new();
    let mut combined: Vec<Entry> = Vec::with_capacity(rows.len());
    for mut row in rows {
        if let Some(tab) = &row.native {
            let key = &tab.session;
            if let Some(&at) = native.get(key) {
                super::merge_native_work(&mut combined[at], &mut row);
                continue;
            }
            native.insert(key.clone(), combined.len());
        }
        combined.push(row);
    }
    let mut rows = combined;
    // Match occurrences across sources, not within a source. Two actual OpenCode
    // tabs in the same folder in one snapshot must survive the next save.
    let mut copies = HashMap::<String, usize>::new();
    let mut sessions = HashMap::new();
    for row in &rows {
        *copies.entry(super::offer::key(row)).or_default() += 1;
        if !row.id.is_empty() {
            sessions.insert(row.id.to_ascii_lowercase(), row.draft.clone());
        }
    }
    let mut active = rows.iter().any(|r| r.active);
    for mut row in extra {
        if let Some(tab) = &row.native {
            if let Some(&at) = native.get(&tab.session) {
                row.active &= !active;
                active |= row.active;
                super::merge_native_work(&mut rows[at], &mut row);
            } else {
                native.insert(tab.session.clone(), rows.len());
                row.active &= !active;
                active |= row.active;
                rows.push(row);
            }
            continue;
        }
        if !row.id.is_empty() {
            match sessions.entry(row.id.to_ascii_lowercase()) {
                std::collections::hash_map::Entry::Occupied(seen) => {
                    if row.draft.is_none() || row.draft == *seen.get() {
                        continue;
                    }
                    row.detach_session();
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(row.draft.clone());
                }
            }
        }
        if row.id.is_empty()
            && let Some(n) = copies.get_mut(&super::offer::key(&row))
            && *n > 0
        {
            *n -= 1;
            continue;
        }
        row.active &= !active;
        active |= row.active;
        rows.push(row);
    }
    rows
}

impl super::Restore {
    fn set_baseline(&mut self, text: String) {
        self.baseline = Some(text);
    }
}

#[cfg(test)]
#[path = "resume_tabs_autosave_tests.rs"]
mod tests;
