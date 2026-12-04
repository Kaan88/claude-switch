//! The milestones Switch witnessed. The card belongs to the job until a failure or its confirmed cut.
use std::time::{Duration, Instant};

use crate::handover_in_place::{InPlace, Stage};
use crate::state::AppState;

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
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Scan => "Checking for background work",
            Self::Background => "Waiting for background work",
            Self::Note => "Waiting for the agent’s rollover note",
            Self::Summary => "Preparing the compact model summary",
            Self::Save => "Waiting to save the handover",
            Self::Fresh => "Starting a fresh session",
            Self::Send => "Sending the first message",
        }
    }

    pub fn finished(self) -> &'static str {
        match self {
            Self::Scan | Self::Background => "Confirmed no outstanding background work",
            Self::Note => "Received the agent’s rollover note",
            Self::Summary => "Prepared the summary",
            Self::Save => "Saved the handover",
            Self::Fresh => "Started the fresh session",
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
        }
    }

    pub fn for_job(job: &InPlace) -> Self {
        let phase = match job.stage {
            Stage::Clear if job.pending_auto.is_some() => Phase::Save,
            Stage::Clear | Stage::Follow => Phase::Fresh,
            Stage::Prompt | Stage::Sending => Phase::Send,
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

    pub(crate) fn stop_handover_card(&mut self, tab: u64, why: &str) {
        if let Some(card) = self.tabs.get_mut(tab).and_then(|t| t.handover_card.as_mut()) {
            card.stop(why);
        }
    }

    pub(crate) fn progress_card(&self, tab: &crate::tabs::Tab) -> Option<Card> {
        if let Some(job) = &tab.in_place {
            let mut card = job.seen.progress.clone().unwrap_or_else(|| Card::for_job(job));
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
