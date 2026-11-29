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
//! and a running tab whose live record is missing for the moment keeps the id it was opened with
//! or last verified as (`rows`).
//!
//! The write itself (a temporary file, a flush to disk and a rename) runs on a thread of its own,
//! one at a time, so a busy disk never stalls a frame; the UI thread only compares text. The next
//! check waits until the write before it has ended and its result is applied (the written text is
//! the next baseline). Every synchronous write (the exit, dismissing the offer) first waits for a
//! write still under way ([`AppState::autosave_drain`]), so the order of writes and the conflict
//! check stay those of a single thread.

use std::path::PathBuf;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use claude_switch_core::Refusal;
use mdshared_ui::infobar::{InfoBar, Severity};

use super::{Entry, RestoreTabs, decode, encode, path, rows};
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
pub(crate) const BLOCKED_TITLE: &str = "Terminal tabs are not being saved";

/// One file's write as planned on the UI thread and done on the writer's.
struct Planned {
    file: PathBuf,
    text: String,
    /// The saved tabs: replaced only if the file still holds this (`None`: no file).
    baseline: Option<String>,
}

type Outcome = Option<(String, Result<(), Refusal>)>;

#[derive(Default)]
struct Done {
    tabs: Outcome,
    window: Outcome,
}

/// Retries of one file after a failed write.
#[derive(Default)]
struct Retry {
    reported: bool,
    failures: u32,
    at: Option<Instant>,
}

impl Retry {
    fn waiting(&self, now: Instant) -> bool {
        self.at.is_some_and(|at| at > now)
    }

    /// True when this failure is to be reported (the first since the last success).
    fn failed(&mut self, now: Instant) -> bool {
        let wait = BACKOFF.saturating_mul(1 << self.failures.min(5)).min(BACKOFF_MAX);
        self.failures += 1;
        self.at = Some(now + wait);
        !std::mem::replace(&mut self.reported, true)
    }

    fn succeeded(&mut self) {
        *self = Self::default();
    }
}

#[derive(Default)]
pub struct Autosave {
    /// When the next check is due.
    pub due: Option<Instant>,
    /// window.ini as this window last read or wrote it.
    window: Option<String>,
    tabs_retry: Retry,
    window_retry: Retry,
    /// The write under way on the writer thread.
    writing: Option<JoinHandle<Done>>,
    /// Another window replaced the saved tabs: this one writes none until the user takes over.
    pub(crate) blocked: bool,
    /// Saved rows this window keeps beside its own tabs: those of a first window that ended
    /// without closing, once this second window took its place.
    carried: Vec<Entry>,
    /// When a second window next tries to claim the handover channel.
    next_claim: Option<Instant>,
    /// Writes run on the calling thread (tests).
    #[cfg(test)]
    pub(crate) inline: bool,
}

impl Autosave {
    pub fn window_written(&mut self, text: String) {
        self.window = Some(text);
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

fn run(tabs: Option<Planned>, window: Option<Planned>) -> Done {
    Done {
        tabs: tabs.map(|p| {
            let baseline = p.baseline.as_deref().map(str::as_bytes);
            let result = claude_switch_core::replace_if_unchanged(&p.file, baseline, p.text.as_bytes());
            (p.text, result)
        }),
        window: window.map(|p| {
            let result = crate::winfile::save_text(Some(&p.file), &p.text);
            (p.text, result)
        }),
    }
}

impl AppState {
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
            let _ = std::thread::Builder::new()
                .name("temp-sweep".into())
                .spawn(move || claude_switch_core::sweep_app_temp(&roots, claude_switch_core::STALE_TEMP));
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
        let tabs = self.tabs_plan(now);
        let window = self.window_plan(now);
        if tabs.is_some() || window.is_some() {
            #[cfg(test)]
            let inline = self.autosave.inline;
            #[cfg(not(test))]
            let inline = false;
            if inline {
                shown |= self.autosave_apply(run(tabs, window), now);
            } else {
                let wake = self.wake_fn();
                let spawned = std::thread::Builder::new().name("autosave".into()).spawn(move || {
                    let done = run(tabs, window);
                    wake();
                    done
                });
                match spawned {
                    Ok(handle) => self.autosave.writing = Some(handle),
                    // No thread: the next check tries again.
                    Err(_) => self.autosave.due = Some(now + SETTLE),
                }
            }
        }
        shown | self.autosave_hint()
    }

    /// Applies a write that has ended. True when something was shown.
    pub fn autosave_collect(&mut self, now: Instant) -> bool {
        if !self.autosave.writing.as_ref().is_some_and(JoinHandle::is_finished) {
            return false;
        }
        let done = self.autosave.writing.take().map(|h| h.join().unwrap_or_default()).unwrap_or_default();
        self.autosave_apply(done, now) | self.autosave_hint()
    }

    /// Waits for a write still under way and applies it, before a synchronous write.
    pub fn autosave_drain(&mut self) {
        if let Some(handle) = self.autosave.writing.take() {
            let done = handle.join().unwrap_or_default();
            self.autosave_apply(done, Instant::now());
        }
    }

    fn autosave_apply(&mut self, done: Done, now: Instant) -> bool {
        let mut shown = false;
        match done.tabs {
            Some((text, Ok(()))) => {
                self.restore.set_baseline(text);
                self.autosave.tabs_retry.succeeded();
            }
            // The file holds what another window wrote: refused, never overwritten.
            Some((_, Err(Refusal::Invalid(_)))) => self.autosave.blocked = true,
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
        shown
    }

    /// While the saved tabs are blocked, the info bar says so; it comes back whenever the bar is
    /// free, until this window takes over or closes. True when it was shown.
    fn autosave_hint(&mut self) -> bool {
        if !self.autosave.blocked || self.info.is_some() {
            return false;
        }
        self.info = Some(
            InfoBar::new(
                Severity::Warning,
                BLOCKED_TITLE,
                String::from(
                    "Another Switch window replaced the saved tabs, so this window no longer saves its own while \
                     it runs.",
                ),
            )
            .action(TAKE_OVER, "Save this window's tabs"),
        );
        true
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
        let Some(listener) = claim_channel() else { return };
        if let Some(listener) = listener {
            self.compact.listener = Some(listener);
            self.serve_handovers();
        }
        self.inherit_tab_restore();
        if !self.restore.second_window {
            self.autosave.carried = self.restore.baseline.as_deref().map(decode).map(Vec::from).unwrap_or_default();
        }
    }

    /// The saved tabs as they would be written now; `None` when this window must not write them.
    fn tabs_to_save(&self) -> Option<String> {
        // A second window never replaces the first window's tabs; an unreadable file is kept.
        if self.restore.second_window || self.restore.save_failed || self.autosave.blocked {
            return None;
        }
        if self.win_file.restore_tabs == RestoreTabs::Never {
            return Some("[]".into());
        }
        // Offered and not yet answered, or being reopened: what is still to come stays saved
        // beside the tabs open now, so neither the offer nor a new tab is lost.
        let extra = self.restore.pending.iter().chain(&self.restore.waiting).chain(&self.autosave.carried);
        Some(encode(union(rows(&self.tabs, true), extra)))
    }

    fn tabs_plan(&mut self, now: Instant) -> Option<Planned> {
        if self.autosave.tabs_retry.waiting(now) {
            return None;
        }
        let file = path(&self.source)?;
        let text = self.tabs_to_save()?;
        let baseline = self.restore.baseline.clone();
        let unchanged = match &baseline {
            Some(baseline) => *baseline == text,
            // No file yet and nothing to save: nothing to write either.
            None => text == "[]",
        };
        (!unchanged).then_some(Planned { file, text, baseline })
    }

    fn window_plan(&mut self, now: Instant) -> Option<Planned> {
        // A second window writes no window.ini while it runs: the settings in it are the first
        // window's, and this one's would replace them (its exit still writes, as before).
        if self.restore.second_window || self.restore.window_save_failed || self.autosave.window_retry.waiting(now) {
            return None;
        }
        let file = self.source.window_file()?;
        let text = self.window_text();
        (self.autosave.window.as_ref() != Some(&text)).then_some(Planned { file, text, baseline: None })
    }

    /// Plans and writes the saved tabs now, on this thread. True when written.
    #[cfg(test)]
    pub(crate) fn autosave_tabs(&mut self) -> Result<bool, Refusal> {
        let now = Instant::now();
        let planned = self.tabs_plan(now);
        let done = run(planned, None);
        let out = outcome(&done.tabs);
        self.autosave_apply(done, now);
        out
    }

    /// Plans and writes window.ini now, on this thread. True when written.
    #[cfg(test)]
    pub(crate) fn autosave_window(&mut self) -> Result<bool, Refusal> {
        let now = Instant::now();
        let planned = self.window_plan(now);
        let done = run(None, planned);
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

/// The open tabs' rows, then each further row whose session is not among them (an OpenCode row
/// always). At most one row stays active: an open tab's, when one is.
fn union<'a>(mut rows: Vec<Entry>, extra: impl Iterator<Item = &'a Entry>) -> Vec<Entry> {
    let mut ids: std::collections::HashSet<String> =
        rows.iter().filter(|r| !r.opencode).map(|r| r.id.to_ascii_lowercase()).collect();
    let mut active = rows.iter().any(|r| r.active);
    for row in extra {
        if !row.opencode && !ids.insert(row.id.to_ascii_lowercase()) {
            continue;
        }
        let mut row = row.clone();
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
