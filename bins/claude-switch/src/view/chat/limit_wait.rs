//! Continue after a usage limit (DESIGN.md, "Continue after a usage limit"), behind Settings ›
//! Chat › "Continue after the usage limit" (off by default). The stop is read afresh from the
//! transcript each look: its newest turn ended in an API error notice that is the usage limit, and
//! nothing started a turn since (Claude Code's own continuation included). The tab keeps what
//! Switch did (`limit::Tracker`); the cancel and the continues are kept per session in marks.
use std::time::{Duration, Instant};

use claude_switch_core::limit::{self, State, Stop, Tracker};
use claude_switch_core::transcript::{ItemKind, NoticeKind};

use super::goal::{self, Line, Tone};
use crate::state::AppState;
use crate::tabs::Tab;

pub(super) const LABEL: &str = "Usage limit";
const HOLD_WAIT: &str = "waiting for the usage limit to reset";
const HOLD_STOPPED: &str = "stopped on the usage limit";
pub(super) const CANCEL: &str = "Cancel";
pub(super) const CONTINUE: &str = "Continue";
/// A JSON run's `rate_limit_event` counts for a notice written this close to its arrival.
const EVENT_NEAR: i64 = 300;
/// How often Claude Code's own setting is read again.
const SETTING_AGE: i64 = 30;

/// A clock (seconds) that does not run while the computer sleeps: the wall clock running ahead of
/// it between two looks is a wake from sleep.
#[cfg(all(windows, not(test)))]
fn awake(_now: Instant) -> i64 {
    let mut t = 0u64;
    // SAFETY: writes one u64 the call owns for its duration.
    unsafe { windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime(&mut t) };
    (t / 10_000_000) as i64
}

/// Elsewhere, and in tests (whose clock is their own): the monotonic clock.
#[cfg(any(not(windows), test))]
fn awake(now: Instant) -> i64 {
    thread_local! {
        static ANCHOR: Instant = Instant::now().checked_sub(Duration::from_secs(3600)).unwrap_or_else(Instant::now);
    }
    ANCHOR.with(|at| now.saturating_duration_since(*at).as_secs() as i64)
}

/// The local zone's offset (seconds) at instant `t`, with that date's rules.
pub(crate) fn offset_at(t: i64) -> i64 {
    let c = crate::local_clock::at(t);
    limit::civil_seconds(
        c.year,
        i64::from(c.month),
        i64::from(c.day),
        i64::from(c.hour),
        i64::from(c.minute),
        i64::from(c.second),
    ) - t
}

/// The session's newest turn stopped on the usage limit: the notice and its reset.
pub(crate) fn stop(tab: &Tab) -> Option<Stop> {
    let pane = tab.pane.as_ref()?;
    let model = &pane.model;
    // A subagent's conversation is open: its records are not the session's.
    if model.agent.is_some() {
        return None;
    }
    let (id, text, timestamp) = model
        .items
        .iter()
        .rev()
        .find_map(|(id, item)| match &item.kind {
            ItemKind::Notice { kind: NoticeKind::ApiError, text } => Some(Some((*id, text, item.timestamp.as_deref()))),
            // Other notices (a hook's, the reset's own "Usage limit reset") start no turn.
            ItemKind::Notice { .. } => None,
            _ => Some(None),
        })
        .flatten()?;
    if !limit::is_limit_text(text) {
        return None;
    }
    // A turn started since that left no item yet: Claude Code's own continuation, a delivery.
    let chat = &model.chat;
    if chat.delivery.max(chat.prompt).is_some_and(|at| at > id.offset) {
        return None;
    }
    // Without the notice's own time only a reset in Unix seconds is read.
    let at = timestamp.and_then(claude_switch_core::transcript::timestamp_ms).map(|ms| ms / 1000);
    let from_text = limit::reset_from_text(text, at, &offset_at);
    // A JSON run's `rate_limit_event` says the reset exactly, if it came with this notice.
    let from_stream = tab
        .stream
        .as_ref()
        .and_then(|st| st.session.limit_rejected.as_ref())
        .filter(|(r, _, arrived)| *r > 0 && at.is_some_and(|at| (arrived - at).abs() <= EVENT_NEAR))
        .map(|(r, _, _)| *r);
    Some(Stop { key: id.offset, resets: from_stream.or(from_text) })
}

/// The tab stopped on a limit of its whole account that has not reset yet.
pub(crate) fn account_stopped(tab: &Tab, wall: i64) -> bool {
    stop(tab).filter(|stop| stop.resets.is_some_and(|at| at > wall)).is_some_and(|stop| {
        tab.pane.as_ref().is_some_and(|pane| {
            pane.model.items.iter().any(|(id, item)| {
                id.offset == stop.key
                    && matches!(&item.kind, ItemKind::Notice { text, .. } if limit::is_account_limit_text(text))
            })
        })
    })
}

/// Claude answered or called a tool between two stops.
fn progressed(tab: &Tab, from: u64, to: u64) -> bool {
    tab.pane.as_ref().is_some_and(|pane| {
        pane.model.items.iter().any(|(id, item)| {
            id.offset > from
                && id.offset < to
                && matches!(item.kind, ItemKind::Assistant { thought: false, .. } | ItemKind::Tool { .. })
        })
    })
}

/// Claude Code's own continue as last read for the tab; unknown counts as on (it is Claude Code's
/// default), so Switch stands down rather than send twice.
fn claude_code_continues(tab: &Tab) -> bool {
    tab.limit.claude_code.is_none_or(|(_, on)| on)
}

/// What Switch does about the tab's stop now, if it stopped on the limit.
pub(crate) fn state(tab: &Tab, wall: i64) -> Option<(Stop, State)> {
    let stop = stop(tab)?;
    let progressed = tab.limit.sent_key().is_some_and(|from| progressed(tab, from, stop.key));
    Some((stop, tab.limit.state(stop, progressed, wall, claude_code_continues(tab))))
}

/// The tab's turn runs (a limit may stop it).
fn turn_runs(tab: &Tab) -> bool {
    tab.pane.as_ref().is_some_and(|pane| pane.model.chat.latest.is_some() && !pane.model.chat.turn_closed())
}

/// A hidden tab is read once a second while a continue is pending, or while its turn runs.
pub(crate) fn watches(tab: &Tab, on: bool) -> bool {
    on && tab.pane.is_some() && (tab.limit.watch || turn_runs(tab))
}

/// The goal's reminder Switch held for the stop went in: it was the continue. Counted for the stop
/// last due even when the reminder's prompt record was read first (the stop then no longer shows).
pub(super) fn goal_reminded(tab: &mut Tab, wall: i64) {
    let key = match state(tab, wall) {
        Some((stop, State::Due | State::Late)) => Some(stop.key),
        _ => None,
    };
    if let Some(key) = tab.limit.due.take().or(key) {
        tab.limit.sent(key, wall);
    }
}

impl AppState {
    fn limit_on(&self) -> bool {
        self.config.chat.continue_after_limit
    }

    /// Why a goal's reminder waits: it never goes into a limit that has not reset, nor after the
    /// continue was cancelled or the limit hit again. Once due, the goal's reminder is the
    /// continue.
    pub(super) fn limit_hold(&self, tab: &Tab, wall: i64) -> Option<&'static str> {
        if !self.limit_on() {
            return None;
        }
        match state(tab, wall)?.1 {
            State::Waiting { .. } | State::ClaudeCode { .. } => Some(HOLD_WAIT),
            State::Unknown | State::Cancelled | State::Again | State::GaveUp => Some(HOLD_STOPPED),
            // Reset, and nothing continued by itself: the goal's reminder may be the continue.
            State::Due | State::Sent | State::Late => None,
        }
    }

    /// The row over the toolbar while the tab is stopped on the limit (in place of the goal's).
    pub(super) fn limit_line(&self, tab: &Tab, wall: i64) -> Option<Line> {
        if !self.limit_on() {
            return None;
        }
        let (_, state) = state(tab, wall)?;
        let goal = tab.goal.as_ref().is_some_and(|g| g.active());
        let then = if goal { " · the goal's reminder goes then" } else { "" };
        let cancel = Tracker::may_cancel(state, tab.limit.tries_left()).then_some(CANCEL);
        let (detail, toggle, tone) = match state {
            State::Waiting { at } => {
                (format!("Continues by itself at {}{then}", goal::nudge_time(at, wall)), cancel, Tone::Running)
            }
            State::Due | State::Late if goal => {
                ("Reset · the goal's reminder goes next".to_owned(), cancel, Tone::Running)
            }
            State::Due => ("Reset · continues as soon as Claude Code is at rest".to_owned(), cancel, Tone::Running),
            State::Late => ("Reset".to_owned(), Some(CONTINUE), Tone::Paused),
            State::ClaudeCode { resets } => (
                format!("Claude Code continues by itself after {}", goal::nudge_time(resets, wall)),
                None,
                Tone::Paused,
            ),
            State::Sent => ("Reset · continue sent".to_owned(), cancel, Tone::Running),
            State::Unknown => ("The reset time could not be read · continue by hand".to_owned(), None, Tone::Paused),
            State::Cancelled => ("Not continued by itself (cancelled)".to_owned(), None, Tone::Paused),
            State::Again => {
                ("Hit again right after the continue · not continued by itself".to_owned(), None, Tone::Paused)
            }
            State::GaveUp => ("The continue was not taken · continue by hand".to_owned(), None, Tone::Paused),
        };
        Some(Line { label: LABEL.to_owned(), detail, toggle, tone })
    }

    /// The tab's tooltip line.
    pub(crate) fn limit_tab_tip(&self, tab: &Tab) -> Option<String> {
        self.limit_line(tab, goal::wall_now(Instant::now())).map(|l| format!("{} · {}", l.label, l.detail))
    }

    /// Claude Code's `autoContinueAtUsageLimit` for the tab (default on), read again every half
    /// minute from its settings in Claude Code's order: managed, the project's local and shared
    /// settings, the account's. A JSON tab: off, as Claude Code's continue is armed only by its
    /// interactive screen, never in a `-p` run (2.1.335's binary; docs/JSON-MODE.md).
    pub(super) fn refresh_claude_code(&mut self, id: u64, wall: i64) {
        let Some(tab) = self.tabs.get(id) else { return };
        if tab.limit.claude_code.is_some_and(|(at, _)| wall < at + SETTING_AGE) {
            return;
        }
        let on = tab.stream.is_none() && {
            let read = |path: Option<std::path::PathBuf>| {
                path.and_then(|p| claude_switch_core::cc_config::read(&p).ok().flatten())
            };
            let project = tab.cwd.as_ref().map(|cwd| cwd.join(".claude"));
            let user = tab
                .account
                .as_deref()
                .and_then(|a| claude_switch_core::account(&self.config, a).ok())
                .map(|a| a.cli_dir.join("settings.json"));
            Tracker::claude_code_continues(&[
                read(claude_switch_core::cc_status::managed_settings()),
                read(project.as_ref().map(|p| p.join("settings.local.json"))),
                read(project.map(|p| p.join("settings.json"))),
                read(user),
            ])
        };
        self.tabs.get_mut(id).unwrap().limit.claude_code = Some((wall, on));
    }

    /// The button beside the row over the toolbar, decided by the row as it was painted: a
    /// limit's button never pauses or resumes the goal.
    pub(crate) fn goal_row_click(&mut self) {
        let Some(id) = self.tabs.active else { return };
        let painted = self.tabs.get(id).and_then(|t| t.pane.as_ref()).and_then(|p| p.chat.goal_line.clone());
        match painted {
            Some(line) if line.label == LABEL => {
                if let Some(button) = line.toggle {
                    self.limit_button(id, button);
                }
            }
            _ => self.toggle_goal(id),
        }
    }

    /// A new session in the tab: what was kept for it.
    fn limit_session(&mut self, id: u64) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(session) = goal::current_session(tab) else { return };
        if tab.limit.session.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&session)) {
            return;
        }
        let saved = self.marks.limit(&session).cloned();
        self.tabs.get_mut(id).unwrap().limit.restore(&session, saved.as_ref());
    }

    /// Keeps the tab's cancel and continues for its session (as `goal_persist` keeps a goal).
    fn limit_persist(&mut self, id: u64) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(session) = tab.limit.session.clone() else { return };
        let saved = tab.limit.saved();
        if self.marks.limit(&session) != saved.as_ref()
            && self.marks.set_limit(&session, saved)
            && !self.marks_read_only
        {
            self.save_marks();
        }
    }

    /// One look at every tab's stop. Returns whether something shown changed and when to look
    /// again.
    pub(super) fn limit_tick(&mut self, now: Instant, window_allows_writes: bool) -> (bool, Option<Instant>) {
        if !self.limit_on() {
            return (false, None);
        }
        let wall = goal::wall_now(now);
        let ids: Vec<u64> = self.tabs.list.iter().filter(|t| t.pane.is_some()).map(|t| t.id).collect();
        let (mut changed, mut next) = (false, None::<Instant>);
        let mut wake = |at: Instant| next = Some(next.map_or(at, |n: Instant| n.min(at)));
        for id in ids {
            self.limit_session(id);
            let Some(tab) = self.tabs.get(id) else { continue };
            let found = stop(tab);
            if found.is_some() {
                self.refresh_claude_code(id, wall);
            }
            let tab = self.tabs.get_mut(id).unwrap();
            tab.limit.observe(found, wall, awake(now));
            // A hidden tab whose turn runs is read once a second (input's poll): wake for it.
            if turn_runs(tab) && self.tabs.active != Some(id) {
                wake(now + goal::POLL);
            }
            let tab = self.tabs.get_mut(id).unwrap();
            match state(tab, wall) {
                Some((stop, State::Late)) if tab.goal.as_ref().is_some_and(|g| g.active()) => {
                    tab.limit.due = Some(stop.key);
                }
                Some((stop, State::Due)) => {
                    tab.limit.due = Some(stop.key);
                    wake(now + goal::POLL);
                    // A running goal: its reminder, held until now, is the continue; it is
                    // counted when it goes in (`goal_reminded`).
                    let goal = tab.goal.as_ref().is_some_and(|g| g.active());
                    if !goal && self.limit_send(id, now, window_allows_writes, stop.key) {
                        self.tabs.get_mut(id).unwrap().limit.sent(stop.key, wall);
                    }
                }
                Some((_, State::Waiting { at })) => {
                    wake(now + Duration::from_secs((at - wall).clamp(1, 3600) as u64));
                }
                Some((_, State::Sent)) => wake(now + goal::POLL),
                _ => {}
            }
            let tab = self.tabs.get_mut(id).unwrap();
            let shown = state(tab, wall).map(|(_, s)| s);
            tab.limit.watch = matches!(shown, Some(State::Waiting { .. } | State::Due | State::Sent));
            if tab.limit.shown != shown {
                tab.limit.shown = shown;
                changed = true;
            }
            self.limit_persist(id);
        }
        (changed, next)
    }

    /// Sends the continue into tab `id` when nothing holds it: the newest records read, the same
    /// gate a goal's reminder meets (a draft, typing, a card or menu, a send on its way, the
    /// window), and the session at rest. Whether it went.
    fn limit_send(&mut self, id: u64, now: Instant, window_allows_writes: bool, key: u64) -> bool {
        let shown = self.tabs.active == Some(id);
        let held = |tab: &Tab| {
            let Some(pane) = tab.pane.as_ref() else { return true };
            let may_write = window_allows_writes && (!shown || !pane.chat.drawer_focus);
            !goal::current_sample(pane)
                || goal::held(tab, now, may_write, tab.in_place.is_some()).is_some()
                || !goal::rests(tab, now)
                || tab.goal_sending.is_some()
                || stop(tab).is_none_or(|s| s.key != key)
        };
        if self.tabs.get(id).is_none_or(held) {
            return false;
        }
        let _ = self.pump_terms();
        // What the pump brought (a turn starting, a prompt drawn, typing) is looked at again.
        let Some(tab) = self.tabs.get(id).filter(|tab| !held(tab)) else { return false };
        let Some(session) = goal::current_session(tab) else { return false };
        let tab = self.tabs.get_mut(id).unwrap();
        if tab.stream.is_some() {
            return super::stream::say_text(tab, now, limit::TEXT.to_owned());
        }
        let pane = tab.pane.as_mut().unwrap();
        let before = (pane.chat.error, pane.chat.retry);
        // Staged as Switch's own paste, as the cleared goal's notice is: Enter only on its echo,
        // a failed echo takes it back off Claude Code's input, and it reports to no goal.
        pane.chat.editor.set(limit::TEXT.to_owned());
        pane.chat.echo_first = true;
        pane.chat.own_paste = Some((session, false));
        Self::chat_send(tab, now, false);
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.echo_first = false;
        chat.own_paste = None;
        if chat.goal_echo_pending() {
            return true;
        }
        if chat.queue.is_some() {
            chat.stop_waiting();
        }
        let went = chat.demo && chat.error.is_none() && chat.editor.text.is_empty();
        if chat.goal_withdrawing() {
            return false;
        }
        chat.editor.set(String::new());
        chat.editor.clear_history();
        (chat.error, chat.retry) = before;
        went
    }

    /// The button on the limit's row, as it was painted: Cancel drops the continue for this stop;
    /// Continue lets a late stop go. A row painted for the limit never toggles the goal, however
    /// late the click comes.
    pub(crate) fn limit_button(&mut self, id: u64, painted: &str) {
        let wall = goal::wall_now(Instant::now());
        let Some(tab) = self.tabs.get_mut(id) else { return };
        match (state(tab, wall), painted) {
            (Some((stop, s)), CANCEL) if Tracker::may_cancel(s, tab.limit.tries_left()) => tab.limit.cancel(stop.key),
            (Some((stop, State::Late)), CONTINUE) => tab.limit.release(stop.key),
            _ => return,
        }
        self.limit_persist(id);
    }
}

#[cfg(test)]
mod tests;
