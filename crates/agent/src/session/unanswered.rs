//! Cards nobody answers (`Config::answer_within`): each has a time of its own, and when it is up a
//! permission is declined and a question left to the model, in words that never pass for the
//! user's. The time runs from the moment the card came up; a card reopened with its conversation
//! waits until the tab is shown, so a restored tab never starts a paid turn by itself.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::model::{CallToolResult, ContentBlock};

use super::{Answer, By, Inner, Session, State};

/// How long the window's cards wait.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(5 * 60);

const UNANSWERED_CALL: &str = "Nobody answered this permission request in time, so the call was not made. The user did \
not refuse it: nobody was there to answer. Take a safer route that needs no permission. Do not attempt the same action \
in another form. Go on with the other work, and at the end say what was skipped and why.";

const UNANSWERED_QUESTION: &str = "Nobody answered the questions in time. Choose the best option yourself, say which \
you chose and why, and go on. This is not the user's approval for anything destructive or irreversible: leave such \
steps undone and say so at the end.";

/// For the same call made again in the same turn.
pub(crate) const UNANSWERED_AGAIN: &str = "Nobody answered when this was asked before in this turn, so it was not \
asked again and the call was not made. Take a safer route that needs no permission, or leave it out and say so at the \
end.";

/// When a waiting card gives up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerBy {
    /// Its time starts when the tab is shown ([`Session::asks_shown`]).
    OnceShown,
    At(Instant),
}

/// Whether a failed call's result says that nobody answered; `Some(true)` for a question.
pub fn was_unanswered(text: &str) -> Option<bool> {
    match text {
        UNANSWERED_QUESTION => Some(true),
        UNANSWERED_CALL | UNANSWERED_AGAIN => Some(false),
        _ => None,
    }
}

pub(super) fn result(question: bool) -> CallToolResult {
    let text = if question { UNANSWERED_QUESTION } else { UNANSWERED_CALL };
    CallToolResult::error(vec![ContentBlock::text(text)])
}

impl State {
    /// The first card to give up, of those that wait now.
    fn next_deadline(&self) -> Option<Instant> {
        self.asking.iter().filter_map(|id| self.deadlines.get(id)).min().copied()
    }
}

impl Inner {
    /// `None` where cards wait for ever, or never come up.
    fn answer_within(&self) -> Option<Duration> {
        self.config.answer_within.filter(|_| self.config.unattended.is_none())
    }

    pub(super) fn deadlines(&self, asking: &[String], now: Instant) -> HashMap<String, Instant> {
        let Some(within) = self.answer_within() else { return HashMap::new() };
        asking.iter().map(|id| (id.clone(), now + within)).collect()
    }

    /// Watches the cards that have a time, in place of the timer before. It holds no session
    /// alive, and ends when none of them waits any more: answered, stopped, closed or replaced.
    pub(super) fn watch_answers(self: &Arc<Self>) {
        let timer = {
            let mut state = self.state.lock().unwrap();
            if state.next_deadline().is_none() {
                return;
            }
            state.answer_timer = state.answer_timer.wrapping_add(1);
            state.answer_timer
        };
        let this = Arc::downgrade(self);
        let closed = self.close_cancel.clone();
        crate::runtime::get().spawn(async move {
            loop {
                let due = {
                    let Some(inner) = this.upgrade() else { return };
                    let state = inner.state.lock().unwrap();
                    if state.closed || state.answer_timer != timer {
                        return;
                    }
                    let Some(due) = state.next_deadline() else { return };
                    due
                };
                tokio::select! {
                    _ = closed.cancelled() => return,
                    _ = tokio::time::sleep_until(due.into()) => {}
                }
                let Some(inner) = this.upgrade() else { return };
                let session = Session { owner: false, inner };
                let expired = crate::panics::caught_now(|| {
                    crate::panics::point(&session.inner.id, "expire");
                    session.expire_asks(Instant::now())
                });
                // Nobody would settle these cards any more.
                if let Err(fault) = expired {
                    session.inner.abandon_if(None, &fault, |state| !state.running && !state.closed);
                }
            }
        });
    }
}

impl Session {
    /// The tab is on screen at `now`: a card reopened with the conversation starts its time.
    pub fn asks_shown(&self, now: Instant) {
        self.give_time(now, false);
    }

    /// The user is at the cards at `now` (types, picks, answers another): every one of them starts
    /// its time again.
    pub fn keep_asks(&self, now: Instant) {
        self.give_time(now, true);
    }

    fn give_time(&self, now: Instant, again: bool) {
        let Some(within) = self.inner.answer_within() else { return };
        let started = {
            let mut state = self.inner.state.lock().unwrap();
            let State { asking, deadlines, .. } = &mut *state;
            let mut started = false;
            for id in asking.iter() {
                let known = deadlines.contains_key(id);
                started |= !known;
                if again || !known {
                    deadlines.insert(id.clone(), now + within);
                }
            }
            started
        };
        if started {
            self.inner.watch_answers();
        }
    }

    /// When the waiting call `id` gives up; `None` when it never does, or does not wait.
    pub fn answer_by(&self, id: &str) -> Option<AnswerBy> {
        self.inner.answer_within()?;
        let state = self.inner.state.lock().unwrap();
        state.asking.iter().any(|a| a == id).then(|| match state.deadlines.get(id) {
            Some(due) => AnswerBy::At(*due),
            None => AnswerBy::OnceShown,
        })
    }

    /// Settles every card whose time is up at `now`, each on its own: the others keep waiting, and
    /// an answer given first stands. Returns how many. The timer calls it; tests give the time.
    pub fn expire_asks(&self, now: Instant) -> usize {
        let Some(within) = self.inner.answer_within() else { return 0 };
        let due: Vec<String> = {
            let read_only = self.writer_status().is_err();
            let mut state = self.inner.state.lock().unwrap();
            if state.closed {
                return 0;
            }
            // Another window holds the conversation, or a removed model waits for a new choice:
            // the turn cannot go on, so the cards stay.
            let held = read_only || state.selection_invalid;
            let State { asking, deadlines, .. } = &mut *state;
            let due: Vec<String> =
                asking.iter().filter(|id| deadlines.get(*id).is_some_and(|d| *d <= now)).cloned().collect();
            if held {
                deadlines.extend(due.into_iter().map(|id| (id, now + within)));
                return 0;
            }
            due
        };
        due.iter().filter(|id| self.finish_card(id, None, Answer::Unanswered, By::Nobody(now), || {})).count()
    }
}
