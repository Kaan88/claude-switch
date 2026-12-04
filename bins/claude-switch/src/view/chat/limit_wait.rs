//! Continue after a usage limit (DESIGN.md, "Continue after a usage limit"). The stop is read
//! afresh from the transcript each look: its newest turn ended in an API error notice that is the
//! usage limit, and nothing started a turn since (Claude Code's own continuation included). The
//! tab keeps only what Switch did: a cancel and its continues (`limit::Tracker`).
use std::time::{Duration, Instant};

use claude_switch_core::limit::{self, State, Stop};
use claude_switch_core::transcript::{ItemKind, NoticeKind};

use super::goal::{self, Line, Tone};
use crate::state::AppState;
use crate::tabs::Tab;

const HOLD_WAIT: &str = "waiting for the usage limit to reset";
const HOLD_STOPPED: &str = "stopped on the usage limit";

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
    let at = timestamp
        .and_then(claude_switch_core::transcript::timestamp_ms)
        .map_or_else(|| goal::wall_now(Instant::now()), |ms| ms / 1000);
    let offset = claude_switch_core::clock::local_offset_minutes();
    let from_text = limit::reset_from_text(text, at, offset);
    // A JSON run's `rate_limit_event` says the reset exactly.
    let from_stream = tab.stream.as_ref().and_then(|st| st.session.limit_rejected).filter(|&r| r > 0);
    Some(Stop { key: id.offset, resets: from_stream.or(from_text) })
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

/// What Switch does about the tab's stop now, if it stopped on the limit.
pub(crate) fn state(tab: &Tab, wall: i64) -> Option<(Stop, State)> {
    let stop = stop(tab)?;
    let progressed = tab.limit.sent_key().is_some_and(|from| progressed(tab, from, stop.key));
    Some((stop, tab.limit.state(stop, progressed, wall)))
}

/// Why a goal's reminder waits: it never goes into a limit that has not reset, nor after the
/// continue was cancelled or the limit hit again. Once the continue is due the goal's own reminder
/// is the continue.
pub(super) fn hold(tab: &Tab, wall: i64) -> Option<&'static str> {
    match state(tab, wall)?.1 {
        State::Waiting { .. } => Some(HOLD_WAIT),
        State::Unknown | State::Cancelled | State::Again | State::GaveUp => Some(HOLD_STOPPED),
        State::Due | State::Sent => None,
    }
}

/// The row over the toolbar while the tab is stopped on the limit (in place of the goal's).
pub(super) fn line(tab: &Tab, wall: i64) -> Option<Line> {
    let (_, state) = state(tab, wall)?;
    let goal = tab.goal.as_ref().is_some_and(|g| g.active());
    let then = if goal { " · the goal's reminder goes then" } else { "" };
    let (detail, toggle, tone) = match state {
        State::Waiting { at } => {
            (format!("Continues by itself at {}{then}", goal::nudge_time(at, wall)), Some("Cancel"), Tone::Running)
        }
        State::Due => ("Reset · continues as soon as Claude Code is at rest".to_owned(), Some("Cancel"), Tone::Running),
        State::Sent => ("Reset · continue sent".to_owned(), None, Tone::Running),
        State::Unknown => ("The reset time could not be read · continue by hand".to_owned(), None, Tone::Paused),
        State::Cancelled => ("Not continued by itself (cancelled)".to_owned(), None, Tone::Paused),
        State::Again => ("Hit again right after the continue · not continued by itself".to_owned(), None, Tone::Paused),
        State::GaveUp => ("The continue was not taken · continue by hand".to_owned(), None, Tone::Paused),
    };
    Some(Line { label: "Usage limit".to_owned(), detail, toggle, tone })
}

/// The tab's tooltip line.
pub(crate) fn tab_tip(tab: &Tab) -> Option<String> {
    line(tab, goal::wall_now(Instant::now())).map(|l| format!("{} · {}", l.label, l.detail))
}

impl AppState {
    /// One look at every tab's stop. Returns whether something shown changed and when to look
    /// again.
    pub(super) fn limit_tick(&mut self, now: Instant, window_allows_writes: bool) -> (bool, Option<Instant>) {
        let wall = goal::wall_now(now);
        let ids: Vec<u64> = self.tabs.list.iter().filter(|t| t.pane.is_some()).map(|t| t.id).collect();
        let (mut changed, mut next) = (false, None::<Instant>);
        let mut wake = |at: Instant| next = Some(next.map_or(at, |n: Instant| n.min(at)));
        for id in ids {
            let Some(tab) = self.tabs.get(id) else { continue };
            let found = state(tab, wall);
            if let Some((stop, State::Due)) = found {
                wake(now + goal::POLL);
                let goal = tab.goal.as_ref().is_some_and(|g| g.active());
                // A running goal: its reminder, held until now, is the continue.
                if goal || self.limit_send(id, now, window_allows_writes, stop.key) {
                    self.tabs.get_mut(id).unwrap().limit.sent(stop.key, wall);
                }
            } else if let Some((_, State::Waiting { at })) = found {
                wake(now + Duration::from_secs((at - wall).clamp(1, 3600) as u64));
            } else if let Some((_, State::Sent)) = found {
                wake(now + Duration::from_secs(limit::RETRY as u64));
            }
            let tab = self.tabs.get_mut(id).unwrap();
            let shown = state(tab, wall).map(|(_, s)| s);
            if tab.limit.shown != shown {
                tab.limit.shown = shown;
                changed = true;
            }
        }
        (changed, next)
    }

    /// Sends the continue into tab `id` when nothing holds it: the same gate a goal's reminder
    /// meets (a draft, typing, a card or menu, a send on its way, the window), and the session at
    /// rest. Whether it went.
    fn limit_send(&mut self, id: u64, now: Instant, window_allows_writes: bool, key: u64) -> bool {
        let shown = self.tabs.active == Some(id);
        let held = |tab: &Tab| {
            let Some(pane) = tab.pane.as_ref() else { return true };
            let may_write = window_allows_writes && (!shown || !pane.chat.drawer_focus);
            goal::held(tab, now, may_write, tab.in_place.is_some()).is_some()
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

    /// The Cancel on the limit's row: Switch will not continue after this stop. Whether there
    /// was a continue to cancel.
    pub(crate) fn cancel_limit(&mut self, id: u64) -> bool {
        let wall = goal::wall_now(Instant::now());
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        match state(tab, wall) {
            Some((stop, State::Waiting { .. } | State::Due)) => {
                tab.limit.cancel(stop.key);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests;
