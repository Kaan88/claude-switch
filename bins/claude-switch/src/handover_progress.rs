//! The milestones Switch witnessed. The card belongs to the job until a failure or its confirmed cut.
use std::time::{Duration, Instant};

use crate::handover_in_place::{InPlace, Stage};
use crate::state::AppState;

/// The reason a handover the user cancelled stopped with.
pub(crate) const CANCELLED: &str = "you cancelled it before /clear";
/// The reason an in-place compaction the user cancelled stopped with.
pub(crate) const COMPACT_CANCELLED: &str = "you cancelled it before /compact";
/// The reason an in-flight handover stopped when "Where it continues" changed.
pub(crate) const DESTINATION_CHANGED: &str = "you changed where it continues";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Switch is still reading the transcript for open work; nothing is known to run yet.
    Scan,
    Background,
    Note,
    Summary,
    Save,
    Fresh,
    Send,
    Compact,
    Continue,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Scan => "Checking for background work",
            Self::Background => "Waiting for background work",
            Self::Note => "Waiting for the agent’s handover note",
            Self::Summary => "Preparing the handover summary",
            Self::Save => "Waiting to save the handover",
            Self::Fresh => "Starting a fresh session",
            Self::Send => "Sending the first message",
            Self::Compact => "Compacting",
            Self::Continue => "Sending the continue message",
        }
    }

    pub fn finished(self) -> &'static str {
        match self {
            Self::Scan | Self::Background => "Confirmed no outstanding background work",
            Self::Note => "Received the agent’s handover note",
            Self::Summary => "Prepared the summary",
            Self::Save => "Saved the handover",
            Self::Fresh => "Started the fresh session",
            Self::Compact => "Compacted",
            Self::Continue => "Sent the continue message",
            _ => self.label(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Card {
    pub source: String,
    pub current: Phase,
    pub since: Instant,
    pub done: Vec<(Phase, Option<Duration>)>,
    pub failure: Option<String>,
    pub waiting: Option<&'static str>,
    pub percent: Option<u8>,
    pub destination: Option<String>,
    /// A stopped handover's kept file, for the card's Open handover.
    pub saved: Option<std::path::PathBuf>,
    /// A stopped handover that can start again as it was: no `/clear` ran (or may have).
    pub retry: Option<Retry>,
    /// A running in-place handover whose `/clear` has not been typed: Cancel stops it cleanly.
    pub cancellable: bool,
}

/// What Try again on a stopped card needs to start the same handover again in its tab.
#[derive(Clone, Debug)]
pub(crate) struct Retry {
    pub names: (String, String),
    pub basis: u64,
    /// The user's "Delete the original" choice, kept for Try again.
    pub delete: bool,
    /// The session's transcript as it stood when the handover stopped: Try again is refused once
    /// conversation was added since (review L2), not only a newer prompt.
    pub transcript: Option<(std::path::PathBuf, crate::auto_handover::Stamp)>,
}

impl Card {
    pub fn new(source: &str, current: Phase, since: Instant) -> Self {
        Self {
            source: source.into(),
            current,
            since,
            done: Vec::new(),
            failure: None,
            waiting: None,
            percent: None,
            destination: None,
            saved: None,
            retry: None,
            cancellable: false,
        }
    }

    pub fn for_job(job: &InPlace) -> Self {
        let phase = if job.seen.compact_in_place {
            match job.stage {
                Stage::Clear | Stage::Follow => Phase::Compact,
                Stage::Prompt | Stage::Sending => Phase::Continue,
            }
        } else {
            match job.stage {
                Stage::Clear if job.pending_auto.is_some() => Phase::Save,
                Stage::Clear | Stage::Follow => Phase::Fresh,
                Stage::Prompt | Stage::Sending => Phase::Send,
            }
        };
        Self::new(&job.from_session, phase, job.since)
    }

    pub fn advance(&mut self, next: Phase, now: Instant) {
        self.done.push((self.current, Some(now.saturating_duration_since(self.since))));
        self.current = next;
        self.since = now;
    }

    pub fn saved_before_start(&mut self, now: Instant) {
        self.done.push((Phase::Save, None));
        self.current = Phase::Fresh;
        self.since = now;
    }

    pub fn stop(&mut self, why: &str) {
        self.failure = Some(why.into());
    }
}

impl AppState {
    pub(crate) fn open_handover_source(&mut self, index: usize) {
        let from = self.tabs.shown().and_then(|t| self.marks.completed_handover(t.pane.as_ref()?.pinned_id()?));
        if let Some((id, _)) = from.filter(|(id, _)| self.by_id.get(*id) == Some(&index)) {
            let id = id.to_owned();
            self.show_sessions();
            self.select(&id);
            self.reveal_selected();
            // Taken only when the details draw: never left set for a later, unrelated showing.
            self.details_scroll.conversation = self.details_shown();
        }
    }

    /// Dismiss on a stopped card in the shown tab: only that card (by its start), and only once
    /// it has stopped.
    pub(crate) fn dismiss_handover_card(&mut self, since: Instant) {
        if let Some(t) = self.tabs.shown_mut() {
            t.handover_card.take_if(|c| c.since == since && c.failure.is_some());
        }
    }

    /// The shown tab's stopped card drawn at `since`, if it is still there.
    fn stopped_card(&self, since: Instant) -> Option<(u64, &Card)> {
        let t = self.tabs.shown()?;
        let card = t.handover_card.as_ref().filter(|c| c.since == since && c.failure.is_some())?;
        Some((t.id, card))
    }

    /// Open handover on a stopped card: its kept Markdown file, in the user's editor.
    pub(crate) fn open_stopped_handover(&mut self, since: Instant) {
        let Some(saved) = self.stopped_card(since).and_then(|(_, c)| c.saved.clone()) else { return };
        let hint = format!("It is kept at {}.", saved.display());
        if let Err(e) = crate::shell_open::open_file("Could not open the handover", &saved, &["md"], Some(hint)) {
            self.warn("Could not open the handover", format!("{e} It is kept at {}.", saved.display()));
        }
    }

    /// Show terminal on a handover card: the shown tab's terminal drawer, to see what Claude Code shows.
    pub(crate) fn show_handover_terminal(&mut self) {
        if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) {
            pane.chat.show_terminal();
        }
    }

    /// Try again on a stopped card: the same kept handover, in the same tab, with every check of
    /// a new start (the tab still runs the session, nothing was sent since the handover was made).
    /// Offered only when no `/clear` ran or may have, so the session was never cleared.
    pub(crate) fn retry_stopped_handover(&mut self, since: Instant) {
        let Some((tab, card)) = self.stopped_card(since) else { return };
        let (Some(retry), Some(saved)) = (card.retry.clone(), card.saved.clone()) else { return };
        let source = card.source.clone();
        // One handover a session at a time: a written or failed one in the background opens instead.
        if self.background_handover_of(&source, Instant::now()) {
            return;
        }
        if let Some((file, at)) = &retry.transcript
            && crate::auto_handover::coverage(file, *at) == crate::auto_handover::Cover::Changed
        {
            self.warn(
                "Could not try again",
                "The session went on after this handover stopped, so the handover no longer covers it. Make a new handover.".into(),
            );
            return;
        }
        let Some(session) = self.by_id.get(&source).and_then(|&i| self.sessions.get(i)).cloned() else {
            self.warn("Could not try again", "The session is not in the list. Refresh and try again.".into());
            return;
        };
        let effective = self.tabs.get(tab).map(|t| t.effective_continue_in(self.config.compact.continue_in()));
        match effective {
            Some(claude_switch_core::compact::ContinueIn::SameSession) => {
                if let Err(why) = self.start_compact_in_place(tab, &session, "retry, compact in place", false, None) {
                    self.warn("Could not try again", why);
                }
                return;
            }
            Some(claude_switch_core::compact::ContinueIn::NewTab) => {
                self.warn(
                    "Could not try again",
                    "Where it continues is now set to A new tab. Open the saved handover or start a new handover instead."
                        .into(),
                );
                return;
            }
            _ => {}
        }
        let text = match std::fs::read_to_string(&saved) {
            Ok(text) => text,
            Err(e) => {
                self.warn("Could not try again", format!("Could not read {}: {e}", saved.display()));
                return;
            }
        };
        match self.continue_in_place(tab, &session, retry.names, &text, (saved, retry.basis)) {
            Ok(()) => {
                if let Some(job) = self.tabs.get_mut(tab).and_then(|t| t.in_place.as_mut()) {
                    job.delete_original = retry.delete;
                }
            }
            Err(why) => self.warn("Could not try again", why),
        }
    }

    /// Cancel on a running card: only while its command has not been typed, so the session is
    /// untouched; the handover stops as any other would, and its kept file is named.
    pub(crate) fn cancel_handover(&mut self) {
        let Some(t) = self.tabs.shown() else { return };
        let Some(job) = t.in_place.as_ref().filter(|job| job.stage == Stage::Clear && job.seen.typed.is_none()) else {
            return;
        };
        let id = t.id;
        let reason = if job.seen.compact_in_place { COMPACT_CANCELLED } else { CANCELLED };
        self.in_place_failed(id, reason);
    }

    pub(crate) fn stop_handover_card(&mut self, tab: u64, why: &str) {
        if let Some(card) = self.tabs.get_mut(tab).and_then(|t| t.handover_card.as_mut()) {
            card.stop(why);
        }
    }

    pub(crate) fn progress_card(&self, tab: &crate::tabs::Tab) -> Option<Card> {
        if let Some(job) = &tab.in_place {
            let mut card = job.seen.progress.clone().unwrap_or_else(|| Card::for_job(job));
            // Before `/clear` is typed nothing of the session has changed: Cancel is safe then.
            card.cancellable = job.stage == Stage::Clear && job.seen.typed.is_none();
            card.waiting = if job.seen.held.is_some() {
                Some("Waiting for Chat to be available")
            } else if job.stage == Stage::Sending && tab.pane.as_ref().is_some_and(|p| p.chat.enter_only()) {
                Some("Press Enter to send the first message")
            } else {
                None
            };
            return Some(card);
        }
        let id = tab.pane.as_ref()?.pinned_id()?;
        if let Some(job) = self.compact.jobs.of(id).filter(|j| j.state == crate::handover_jobs::State::Writing) {
            return Some(Card::new(id, Phase::Summary, job.started));
        }
        if let Some(card) = self.rollover_card(tab, id) {
            return Some(card);
        }
        if let Some(card) = &tab.handover_card
            && (card.source == id || card.destination.as_deref() == Some(id))
            && card.failure.is_some()
        {
            return Some(card.clone());
        }
        None
    }

    pub(crate) fn clear_stopped_summary(&mut self, id: &str) {
        for tab in &mut self.tabs.list {
            tab.handover_card.take_if(|c| c.source == id && c.current == Phase::Summary && c.failure.is_some());
        }
    }

    pub(crate) fn stopped_attempt(&mut self, id: &str, phase: Phase, started: Instant, why: &str) {
        if let Some(tab) = self.tabs.list.iter_mut().find(|t| t.resume_id.as_deref() == Some(id)) {
            let mut card = Card::new(id, phase, started);
            card.stop(why);
            tab.handover_card = Some(card);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;
    use crate::{tabs::NewTab, term::Term};

    #[test]
    fn dismiss_takes_only_the_stopped_card_it_was_drawn_for() {
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: None };
        let id = st.tabs.open(new, Term::empty((8, 4)));
        st.tabs.active = Some(id);
        let since = Instant::now();
        let card = |stopped: bool| {
            let mut card = Card::new("s", Phase::Fresh, since);
            if stopped {
                card.stop("The handover’s tab ended before Claude Code wrote the new session.");
            }
            Some(card)
        };
        let has_card = |st: &AppState| st.tabs.get(id).unwrap().handover_card.is_some();
        st.tabs.get_mut(id).unwrap().handover_card = card(false);
        st.dismiss_handover_card(since);
        assert!(has_card(&st), "a card still going has no Dismiss");
        st.tabs.get_mut(id).unwrap().handover_card = card(true);
        st.dismiss_handover_card(since + Duration::from_secs(1));
        assert!(has_card(&st), "another card's Dismiss");
        st.dismiss_handover_card(since);
        assert!(!has_card(&st));
    }
}
