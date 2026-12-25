//! Handovers written in the background. **Hand over…** closes its dialog when the model
//! starts writing; the dialog itself, with every choice made in it, waits here while its worker
//! runs, and opens again as the Review handover window by itself when the handover is written, as
//! soon as nothing modal is open. The Sessions column's strip shows the ones being written, the
//! failed ones and the ones whose review was closed without acting on it.
use crate::compact_dialog::Compact;
use crate::dialogs::Dialog;
use crate::state::{AppState, Target};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::infobar::{InfoBar, Severity};
use std::time::{Duration, Instant};

/// A review that opened by itself ignores keys, and clicks on what acts, for this long, so a key
/// typed into the composer or a terminal just before it opened cannot press one of its buttons.
pub const SETTLE: Duration = Duration::from_millis(300);
/// A written handover's review waits to open by itself while the keyboard was used anywhere in
/// the app this recently: someone typing a sentence into the composer or a terminal goes on
/// typing there.
pub const TYPING_HOLD: Duration = Duration::from_millis(1500);
/// [`Target::Info`] ids at and above this retry the background handover `id - INFO_RETRY`.
pub const INFO_RETRY: u32 = 0x4800_0000;
/// One line of the strip.
pub const ROW_H: f32 = 30.0;
/// A failed handover's line has the reason under it.
pub const FAILED_H: f32 = 46.0;
/// More handovers than this fold into one line that opens the list.
const FOLD_ABOVE: usize = 2;

pub struct Background {
    pub id: u64,
    pub(crate) dialog: Box<Compact>,
    pub started: Instant,
    pub state: State,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Writing,
    /// Written: its review opens by itself when nothing modal is open.
    Finished,
    /// Its review was closed without acting on it: Review opens it again.
    Ready,
    Failed(String),
}

/// What the strip's buttons do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Review,
    Cancel,
    Dismiss,
    Retry,
    /// "Do it with Claude instead": offered only on a handover OpenCode failed to write.
    WithClaude,
    /// Opens or closes the folded list (the id is unused).
    Fold,
    /// Stops the summaries for search by meaning made in the background (the id is unused).
    CancelMeaning,
}

#[derive(Default)]
pub struct Jobs {
    pub list: Vec<Background>,
    next: u64,
    /// The folded line is open.
    pub open: bool,
    /// What finished since the window last flashed for it.
    pub(crate) flash: Option<String>,
    /// The session's name and id the flash is about: the notice's title and the tab a click shows
    /// (review of 2026-12-01, F57: the app's name alone says nothing).
    pub(crate) flash_session: Option<(String, String)>,
    /// When a key was last pressed or text typed anywhere in the app.
    pub(crate) typed: Option<Instant>,
}

impl Background {
    pub fn title(&self) -> &str {
        self.dialog.title()
    }

    pub fn session_id(&self) -> &str {
        self.dialog.session_id()
    }
}

/// "0:42", "12:05", "1:02:03".
pub fn elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl AppState {
    /// A handover dialog was closed (its button returned false). A handover now being written
    /// goes on in the background; a written one closed without acting on it waits in the strip;
    /// anything else is dropped, its worker cancelled.
    pub(crate) fn compact_closed(&mut self, mut dialog: Box<Compact>, now: Instant) {
        if let Some(opening_id) = dialog.take_opening_codex() {
            self.attach_codex_review(opening_id, dialog);
            return;
        }
        if dialog.generating() {
            self.clear_stopped_summary(dialog.session_id());
            let id = self.compact.jobs.next_id();
            self.compact.jobs.list.push(Background { id, dialog, started: now, state: State::Writing });
            return;
        }
        if let Some(job) = dialog.take_work() {
            self.compact.retire(job);
        }
        if dialog.parkable() {
            dialog.withdraw_launch();
            let id = self.compact.jobs.next_id();
            self.compact.jobs.list.push(Background { id, dialog, started: now, state: State::Ready });
        } else {
            // Only an acted-on or empty setup dialog reaches here; written reviews are parked.
            dialog.discard_arrival(self);
        }
    }

    /// Once, after the first scan: handovers an earlier run wrote and never opened (it crashed,
    /// or its window closed with them waiting) wait in the strip again, as reviews closed without
    /// acting on them. Nothing is opened or sent by itself. A second window leaves them to the
    /// first, and one that another window still has (waiting in its strip, or continuing in
    /// place in one of its tabs) is that window's. True when any was offered.
    pub fn offer_unopened_handovers(&mut self, now: Instant) -> bool {
        if self.compact.unopened_offered || !self.scanned || self.restore.second_window {
            return false;
        }
        self.compact.unopened_offered = true;
        let crate::source::Source::Real(roots) = &self.source else { return false };
        let Ok(found) = claude_switch_core::compact::unopened_left(roots) else { return false };
        // One per session, and of a session's several (oldest first) the newest: the strip holds
        // one handover per session, and the newest summary is the one that covers the most.
        let newest: Vec<_> = found
            .iter()
            .enumerate()
            .filter(|(i, (id, _))| !found[i + 1..].iter().any(|(later, _)| later == id))
            .map(|(_, entry)| entry.clone())
            .collect();
        let mut offered = 0;
        for (session_id, file) in newest {
            if self.compact.jobs.of(&session_id).is_some() {
                continue;
            }
            // A session no longer indexed keeps its file under Handovers… only.
            let Some(session) = self.by_id.get(&session_id).and_then(|&i| self.sessions.get(i)).cloned() else {
                continue;
            };
            let Ok(text) = claude_switch_core::read_bounded(&file, claude_switch_core::APP_FILE_LIMIT)
                .map_err(drop)
                .and_then(|bytes| String::from_utf8(bytes).map_err(drop))
            else {
                continue;
            };
            let dialog = Box::new(Compact::unopened(self, session, text, file));
            let id = self.compact.jobs.next_id();
            self.compact.jobs.list.push(Background { id, dialog, started: now, state: State::Ready });
            offered += 1;
        }
        if offered > 0 {
            self.ensure_codex_offers();
        }
        let text = match offered {
            0 => return false,
            1 => "A handover written before Switch last closed was not opened. Review it in the Sessions column."
                .to_owned(),
            n => format!(
                "{n} handovers written before Switch last closed were not opened. Review them in the Sessions column."
            ),
        };
        self.toast(text, now);
        true
    }

    /// Moves an open review into the strip (before something replaces the dialog).
    pub(crate) fn park_open_review(&mut self, now: Instant) {
        if let Some(Dialog::Compact(dialog)) = self.dialog.take_if(|d| matches!(d, Dialog::Compact(c) if c.parkable()))
        {
            self.compact_closed(dialog, now);
        }
    }

    /// Takes what background workers finished. True when something changed.
    pub fn take_background_handovers(&mut self) -> bool {
        let mut list = std::mem::take(&mut self.compact.jobs.list);
        let mut changed = false;
        for job in &mut list {
            if job.state != State::Writing {
                continue;
            }
            match job.dialog.poll_generation(self) {
                None => {}
                Some(Ok(())) => {
                    job.state = State::Finished;
                    self.compact.jobs.flash = Some("Handover ready".into());
                    self.compact.jobs.flash_session = Some((job.title().to_owned(), job.session_id().to_owned()));
                    changed = true;
                }
                Some(Err(reason)) => {
                    self.stopped_attempt(
                        job.session_id(),
                        crate::handover_progress::Phase::Summary,
                        job.started,
                        &reason,
                    );
                    if self.terminal_shown() {
                        let text = format!("“{}”: {reason}", job.title());
                        self.info = Some(
                            InfoBar::new(Severity::Error, "Handover failed", text)
                                .closable(true)
                                .action(INFO_RETRY + job.id as u32, "Retry"),
                        );
                    }
                    self.compact.jobs.flash = Some("Handover failed".into());
                    self.compact.jobs.flash_session = Some((job.title().to_owned(), job.session_id().to_owned()));
                    job.state = State::Failed(reason);
                    changed = true;
                }
            }
        }
        list.append(&mut self.compact.jobs.list);
        self.compact.jobs.list = list;
        changed
    }

    /// Opens the review of the first written handover when nothing modal is open (a dialog,
    /// Settings, a menu, the palette, the accounts list or the usage pop-up) and the keyboard has
    /// rested for [`TYPING_HOLD`]. True when it did.
    pub fn open_finished_handover(&mut self, now: Instant) -> bool {
        if !self.nothing_over() || self.usage.popup.open || self.quit || self.handover_held(now).is_some() {
            return false;
        }
        // Else the next imported session's Hand over dialog (`import_dialog`).
        let Some(i) = self.compact.jobs.list.iter().position(|j| j.state == State::Finished) else {
            return self.open_next_import();
        };
        let mut job = self.compact.jobs.list.remove(i);
        job.dialog.back_to_review();
        self.show_review(job.dialog, Some(now));
        true
    }

    /// Until when a written handover waits for the keyboard to rest, while it does.
    pub(crate) fn handover_held(&self, now: Instant) -> Option<Instant> {
        let until = self.compact.jobs.typed? + TYPING_HOLD;
        let waiting = self.compact.jobs.list.iter().any(|j| j.state == State::Finished);
        (waiting && until > now).then_some(until)
    }

    fn show_review(&mut self, mut dialog: Box<Compact>, settle_from: Option<Instant>) {
        // Show the cached offers at once (in `reopened`) and kick off a fresh background probe so
        // reopening a parked review picks up installs or removals without blocking the window.
        dialog.reopened(self, settle_from);
        self.ensure_codex_offers();
        self.dialog = Some(Dialog::Compact(dialog));
    }

    /// Parks a handover review back in the Sessions strip without marking it opened (e.g. when a
    /// Codex opening was stopped by a quit that may later be cancelled).
    pub(crate) fn park_codex_review(&mut self, mut dialog: Box<Compact>, now: Instant) {
        dialog.codex_open_cancelled();
        let id = self.compact.jobs.next_id();
        self.compact.jobs.list.push(Background { id, dialog, started: now, state: State::Ready });
    }

    /// Returns a handover review whose background "In Codex CLI" opening failed, with the error
    /// shown in the review: queues it as `State::Finished` so [`Self::open_finished_handover`]
    /// applies its modal and keyboard-idle (`TYPING_HOLD`) checks before reopening.
    pub(crate) fn return_failed_codex_review(&mut self, mut dialog: Box<Compact>, why: String, now: Instant) {
        dialog.codex_open_failed(why.clone());
        let id = self.compact.jobs.next_id();
        self.compact.jobs.list.push(Background { id, dialog, started: now, state: State::Finished });
        if !self.quit && (!self.nothing_over() || self.usage.popup.open || self.handover_held(now).is_some()) {
            self.error("Could not open Codex", why);
        }
    }

    /// The background handover of `session`, when one is being written, is written or failed:
    /// true when it was dealt with (its review shown, or a notice that it is being written).
    pub(crate) fn background_handover_of(&mut self, session: &str, now: Instant) -> bool {
        let Some(i) = self.compact.jobs.list.iter().position(|j| j.session_id() == session) else { return false };
        if self.compact.jobs.list[i].state == State::Writing {
            let title = self.compact.jobs.list[i].title().to_owned();
            self.toast(format!("A handover of “{title}” is being written. It opens when it is ready."), now);
            return true;
        }
        let mut job = self.compact.jobs.list.remove(i);
        if let State::Failed(reason) = job.state {
            job.dialog.failed(reason);
        } else {
            job.dialog.back_to_review();
        }
        self.show_review(job.dialog, None);
        true
    }

    pub fn handover_act(&mut self, id: u64, act: Act, now: Instant) {
        if act == Act::Fold {
            self.compact.jobs.open = !self.compact.jobs.open;
            return;
        }
        if act == Act::CancelMeaning {
            self.meaning.cancel();
            return;
        }
        let Some(i) = self.compact.jobs.list.iter().position(|j| j.id == id) else { return };
        match act {
            Act::Review if self.dialog.is_none() => {
                let mut job = self.compact.jobs.list.remove(i);
                job.dialog.back_to_review();
                self.show_review(job.dialog, None);
            }
            Act::Cancel | Act::Dismiss => {
                let mut job = self.compact.jobs.list.remove(i);
                if let Some(work) = job.dialog.take_work() {
                    self.compact.retire(work);
                }
                // Only the new summary is given up: the review it was to replace waits again.
                let earlier = matches!(job.state, State::Writing | State::Failed(_)) && job.dialog.parkable();
                if !earlier {
                    // A written one dismissed unopened: its copy saved on arrival is deleted.
                    job.dialog.discard_arrival(self);
                }
                if act == Act::Cancel {
                    let kept = if earlier { " The earlier one is kept." } else { "" };
                    let text = format!("Handover of “{}” canceled.{kept}", job.title());
                    self.stopped_attempt(
                        job.session_id(),
                        crate::handover_progress::Phase::Summary,
                        job.started,
                        &text,
                    );
                    self.toast(text, now);
                }
                if earlier {
                    let failed = if let State::Failed(why) = &job.state { Some(why.as_str()) } else { None };
                    job.dialog.drop_summary_message(failed);
                    job.dialog.back_to_review();
                    job.state = State::Ready;
                    self.compact.jobs.list.insert(i, job);
                }
            }
            Act::Retry | Act::WithClaude => {
                let mut job = self.compact.jobs.list.remove(i);
                self.clear_stopped_summary(job.session_id());
                let started =
                    if act == Act::WithClaude { job.dialog.retry_with_claude(self) } else { job.dialog.retry(self) };
                if started {
                    job.state = State::Writing;
                    job.started = now;
                    self.compact.jobs.list.insert(i, job);
                } else if self.dialog.is_none() {
                    // It needs an answer first (consent again, or the reason it cannot start).
                    self.show_review(job.dialog, None);
                } else {
                    self.compact.jobs.list.insert(i, job);
                }
            }
            _ => {}
        }
    }

    /// What closing the window does to handovers, for its confirmation; None when nothing.
    pub fn handover_close_note(&self) -> Option<String> {
        let jobs = &self.compact.jobs.list;
        let writing = jobs.iter().filter(|j| j.state == State::Writing).count();
        let unread = jobs.iter().filter(|j| matches!(j.state, State::Finished | State::Ready)).count()
            + usize::from(matches!(&self.dialog, Some(Dialog::Compact(c)) if c.parkable()));
        let mut parts = Vec::new();
        match writing {
            0 => {}
            1 => parts.push("A handover is still being written. It is canceled.".to_owned()),
            n => parts.push(format!("{n} handovers are still being written. They are canceled.")),
        }
        match unread {
            0 => {}
            1 => {
                parts.push("A written handover has not been opened. It is kept and offered again next time.".to_owned())
            }
            n => parts.push(format!(
                "{n} written handovers have not been opened. They are kept and offered again next time."
            )),
        }
        parts.extend(self.in_place_close_notes(None));
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// What a handover wants done before a restart, in a sentence; None when nothing.
    pub(crate) fn handover_restart_blocker(&self) -> Option<&'static str> {
        let jobs = &self.compact.jobs.list;
        if jobs.iter().any(|j| j.state == State::Writing) {
            Some("A handover is still being written.")
        } else if jobs.iter().any(|j| matches!(j.state, State::Finished | State::Ready))
            || matches!(&self.dialog, Some(Dialog::Compact(c)) if c.parkable())
        {
            Some("A written handover has not been opened; open or dismiss it first.")
        } else if !self.in_place_close_notes(None).is_empty() {
            Some("A handover in a tab is not finished; finish or close it first.")
        } else {
            None
        }
    }

    /// Cancels every background worker for the window's exit. True while any still runs.
    pub(crate) fn cancel_background_handovers(&mut self) {
        for job in &mut self.compact.jobs.list {
            if let Some(work) = job.dialog.take_work() {
                work.cancel();
                self.compact.retiring.push(work);
            }
        }
    }
}

impl Jobs {
    fn next_id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    pub fn of(&self, session: &str) -> Option<&Background> {
        self.list.iter().find(|j| j.session_id() == session)
    }

    /// The strip's height: nothing without handovers, one line when they are folded.
    pub fn height(&self) -> f32 {
        let rows = || self.list.iter().map(|j| row_height(&j.state)).sum::<f32>();
        match self.list.len() {
            0 => 0.0,
            n if n > FOLD_ABOVE && !self.open => ROW_H + 8.0,
            n if n > FOLD_ABOVE => ROW_H + rows() + 8.0,
            _ => rows() + 8.0,
        }
    }
}

impl AppState {
    /// A handover another process asked for (`/switch-compact`, `compact --open`, the automatic
    /// handover's agent) or its notice. It never raises the window, which took the keyboard from
    /// whatever the user was doing, other apps included (owner, 2026-12-02): a window in front
    /// shows it in its info bar; one behind or minimized flashes its taskbar button, or says it in
    /// a tray notice where that cannot flash (Wayland); one hidden in the tray also says it in a
    /// tray notice. Where that notice cannot be shown (no notification server) and the taskbar
    /// cannot flash, an in-app toast says it once the window comes in front
    /// ([`Self::signal_attention`]). Only a handover started in this window may bring it forward.
    pub fn external_handover_attention(&mut self, cx: &mut mdshared_ui::host::Cx<'_, crate::state::Msg>, text: &str) {
        let Some(notice) = self.handover_signal(cx) else { return };
        self.signal_attention(cx, "Handover", text, None, notice);
    }

    /// A handover finished (written or failed) while the window was not in front: said as
    /// [`Self::external_handover_attention`] says it, a toast on the window's return included
    /// where neither a notice nor the flash can say it. It never takes the focus from another
    /// program.
    pub fn handover_attention(&mut self, cx: &mut mdshared_ui::host::Cx<'_, crate::state::Msg>) {
        let Some(text) = self.compact.jobs.flash.take() else { return };
        let session = self.compact.jobs.flash_session.take();
        let Some(notice) = self.handover_signal(cx) else { return };
        // The session's name is the title (the app's own name labels the notice already), and a
        // click shows its tab when one is open.
        let (title, tab) = match &session {
            Some((title, id)) if !title.trim().is_empty() => (title.clone(), self.tab_of_session(id)),
            _ => ("Handover".to_owned(), None),
        };
        self.signal_attention(cx, &title, &text, tab, notice);
    }

    fn handover_signal(&self, cx: &mut mdshared_ui::host::Cx<'_, crate::state::Msg>) -> Option<bool> {
        let window = cx.window();
        let minimized = window.is_minimized() == Some(true);
        tray_notice_wanted(cx.focused(), self.notifications.hidden, minimized, crate::tray::flash_signals(window))
    }
}

/// How a handover is said: None when the window is in front (its info bar says it); otherwise
/// whether a tray notice says it too, besides the taskbar flash. It does when the window is hidden
/// in the tray, or when its taskbar entry cannot flash (Wayland, where the flash would be an
/// activation that focuses the window) and the notice is the only signal.
fn tray_notice_wanted(focused: bool, hidden: bool, minimized: bool, can_flash: bool) -> Option<bool> {
    let in_front = focused && !hidden && !minimized;
    (!in_front).then_some(hidden || !can_flash)
}

/// The strip's height: the handovers' rows ([`Jobs::height`]) and the line of summaries for
/// search by meaning made in the background, if any.
pub fn strip_height(st: &AppState) -> f32 {
    let jobs = st.compact.jobs.height();
    if st.meaning.indexing.is_none() {
        jobs
    } else if jobs == 0.0 {
        ROW_H + 8.0
    } else {
        jobs + ROW_H
    }
}

/// The strip under the Sessions column's filter chips, `r.w` wide from `r`'s top; nothing (and
/// no room: [`strip_height`] is 0) when there is nothing to show. `anim` turns the spinners.
/// Returns the rows to keep redrawn while a handover is being written.
pub fn draw_strip(
    st: &mut AppState,
    p: &mut Painter,
    r: Rect,
    now: Instant,
    mut anim: Option<&mut mdshared_ui::anim::Animator>,
) -> Option<Rect> {
    let height = strip_height(st);
    if height == 0.0 {
        return None;
    }
    let pal = *st.pal();
    let strip = Rect::new(r.x, r.y, r.w, height);
    p.fill(strip, pal.bar);
    p.fill(Rect::new(strip.x, strip.bottom() - p.px(), strip.w, p.px()), pal.line);
    let mut y = strip.y + 4.0;
    let mut moving: Option<Rect> = None;
    if let Some(line) = st.meaning.indexing.as_ref().map(|i| (i.line(), now.saturating_duration_since(i.started))) {
        let row = Rect::new(strip.x + 12.0, y, strip.w - 24.0, ROW_H);
        let left = small_button(st, p, row, &[("Cancel", Target::HandoverJob(0, Act::CancelMeaning))]);
        icon(p, &pal, row, Icon::Spin, anim.as_deref_mut(), u64::MAX);
        let text = format!("{} · {}", line.0, elapsed(line.1));
        p.text(Face::Ui, 12.0, row.x + 22.0, row.cy(), &text, pal.text, (left - row.x - 30.0).max(0.0));
        moving = Some(row);
        y += ROW_H;
    }
    let jobs = &st.compact.jobs;
    let count = jobs.list.len();
    if count > FOLD_ABOVE {
        let row = Rect::new(strip.x + 12.0, y, strip.w - 24.0, ROW_H);
        let writing = jobs.list.iter().filter(|j| j.state == State::Writing).count();
        let ready = jobs.list.iter().filter(|j| matches!(j.state, State::Finished | State::Ready)).count();
        let failed = count - writing - ready;
        let mut text = format!("{count} handovers");
        for (n, what) in [(writing, "being written"), (ready, "ready"), (failed, "failed")] {
            if n > 0 {
                text.push_str(&format!(" · {n} {what}"));
            }
        }
        let open = jobs.open;
        let button =
            small_button(st, p, row, &[(if open { "Hide" } else { "Show" }, Target::HandoverJob(0, Act::Fold))]);
        icon(
            p,
            &pal,
            row,
            if writing > 0 {
                Icon::Spin
            } else if failed > 0 {
                Icon::Failed
            } else {
                Icon::Ready
            },
            anim.as_deref_mut(),
            0,
        );
        p.text(Face::Semibold, 12.0, row.x + 22.0, row.cy(), &text, pal.text, button - row.x - 30.0);
        if writing > 0 {
            moving = Some(row);
        }
        y += ROW_H;
        if !open {
            return moving;
        }
    }
    let rows: Vec<_> = st
        .compact
        .jobs
        .list
        .iter()
        .map(|j| {
            (
                j.id,
                j.state.clone(),
                j.title().to_owned(),
                now.saturating_duration_since(j.started),
                j.dialog.tried_opencode,
            )
        })
        .collect();
    for (id, state, title, took, opencode) in rows {
        // Buttons and the first line keep to the top ROW_H; a failure's reason goes below.
        let row = Rect::new(strip.x + 12.0, y, strip.w - 24.0, ROW_H);
        let (kind, head, rest, buttons): (Icon, &str, String, Vec<(&str, Target)>) = match &state {
            State::Writing => (
                Icon::Spin,
                "Writing handover",
                // The time first, so a long title cannot push it out of sight.
                format!(" · {} · {title}", elapsed(took)),
                vec![("Cancel", Target::HandoverJob(id, Act::Cancel))],
            ),
            State::Finished | State::Ready => (
                Icon::Ready,
                "Handover ready",
                format!(" · {title}"),
                vec![("Review", Target::HandoverJob(id, Act::Review)), ("✕", Target::HandoverJob(id, Act::Dismiss))],
            ),
            State::Failed(_) => (
                Icon::Failed,
                "Handover failed",
                format!(" · {title}"),
                [("Retry", Target::HandoverJob(id, Act::Retry))]
                    .into_iter()
                    .chain(opencode.then_some(("Do it with Claude instead", Target::HandoverJob(id, Act::WithClaude))))
                    .chain([("✕", Target::HandoverJob(id, Act::Dismiss))])
                    .collect(),
            ),
        };
        let left = small_button(st, p, row, &buttons);
        icon(p, &pal, row, kind, anim.as_deref_mut(), id);
        let room = (left - row.x - 30.0).max(0.0);
        let x = row.x + 22.0;
        let head_w = p.measure(Face::Semibold, 12.0, head).min(room);
        let colour = if matches!(state, State::Failed(_)) { pal.danger } else { pal.text };
        p.text(Face::Semibold, 12.0, x, row.cy(), head, colour, room);
        p.text(Face::Ui, 12.0, x + head_w, row.cy(), &rest, pal.muted, (room - head_w).max(0.0));
        if let State::Failed(reason) = &state {
            let width = (strip.right() - 12.0 - x).max(0.0);
            p.text(Face::Ui, 11.5, x, row.bottom() + 3.0, reason, pal.muted, width);
        }
        if state == State::Writing {
            moving = Some(moving.map_or(row, |m| Rect::new(m.x, m.y, m.w, row.bottom() - m.y)));
        }
        y += row_height(&state);
    }
    moving
}

fn row_height(state: &State) -> f32 {
    if matches!(state, State::Failed(_)) { FAILED_H } else { ROW_H }
}

#[derive(Clone, Copy)]
enum Icon {
    Spin,
    Ready,
    Failed,
}

fn icon(
    p: &mut Painter,
    pal: &mdshared_ui::theme::Palette,
    row: Rect,
    kind: Icon,
    anim: Option<&mut mdshared_ui::anim::Animator>,
    id: u64,
) {
    let (cx, cy) = (row.x + 7.0, row.cy());
    match kind {
        Icon::Spin => match anim {
            Some(anim) => mdshared_ui::slider::draw_spinner(p, pal, anim, ("handover-job", id), cx, cy, 5.5),
            None => mdshared_ui::slider::draw_spinner_at(p, pal, cx, cy, 5.5, Some((0.1, 0.4))),
        },
        Icon::Ready => p.text_center(Face::Semibold, 13.0, Rect::new(cx - 7.0, cy - 8.0, 14.0, 16.0), "✓", pal.accent),
        Icon::Failed => p.rbox(Rect::new(cx - 4.0, cy - 4.0, 8.0, 8.0), 4.0, pal.danger),
    }
}

/// Small buttons at the right of `row`, the first leftmost. Returns where the first starts.
fn small_button(st: &mut AppState, p: &mut Painter, row: Rect, buttons: &[(&str, Target)]) -> f32 {
    let pal = *st.pal();
    let widths: Vec<f32> =
        buttons.iter().map(|(label, _)| (p.measure(Face::Ui, 11.5, label) + 18.0).max(26.0)).collect();
    let mut x = row.right() - widths.iter().sum::<f32>() - 4.0 * buttons.len().saturating_sub(1) as f32;
    let left = x;
    for ((label, target), w) in buttons.iter().zip(widths) {
        let r = Rect::new(x, row.cy() - 11.0, w, 22.0);
        let hot = st.hover == Some(*target);
        let fill = if st.pressed == Some(*target) && hot {
            pal.press
        } else if hot {
            pal.hover
        } else {
            pal.bar
        };
        p.frame(r, 5.0, fill, pal.line);
        p.text_center(Face::Ui, 11.5, r, label, pal.text);
        st.hits.push((r, *target));
        x += w + 4.0;
    }
    left
}

/// The handover's line in the details pane of its session, beside “Handovers…”, at `x`, `y`
/// (the button's middle) and at most `w` wide.
pub fn draw_details_line(st: &mut AppState, p: &mut Painter, id: &str, x: f32, y: f32, w: f32, now: Instant) {
    let Some(job) = st.compact.jobs.of(id) else { return };
    let pal = *st.pal();
    let (text, colour, button) = match &job.state {
        State::Writing => (
            format!("Writing handover · {}", elapsed(now.saturating_duration_since(job.started))),
            pal.muted,
            ("Cancel", Target::HandoverJob(job.id, Act::Cancel)),
        ),
        State::Finished | State::Ready => {
            ("Handover ready".to_owned(), pal.text, ("Review", Target::HandoverJob(job.id, Act::Review)))
        }
        State::Failed(_) => {
            ("Handover failed".to_owned(), pal.danger, ("Retry", Target::HandoverJob(job.id, Act::Retry)))
        }
    };
    let row = Rect::new(x, y - ROW_H / 2.0, w, ROW_H);
    let left = small_button(st, p, row, &[button]);
    p.text(Face::Ui, 12.0, x, y, &text, colour, (left - x - 8.0).max(0.0));
}

#[cfg(test)]
mod tests;
