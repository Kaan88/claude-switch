//! "Stop and send now" on a queued message.
//!
//! OpenCode 2.5.1 has no call that hands a waiting message to a step that is still running
//! (Claude Code's `chat:sendNow` does that). What it has is `interrupt?resume=true`: the step is
//! cut off exactly as Stop cuts it off, and OpenCode then starts the next turn with every item in
//! the session's inbox, each delivered once, in order (checked live, see `live_27`). Switch holds
//! no text of its own during it: the messages stay in OpenCode's inbox until they are delivered,
//! so nothing can be lost or sent twice, and Take back works throughout.
//!
//! The same call on an idle session starts a turn with what waits: that is Send now for a message
//! held after a plain Stop, which OpenCode never sends by itself (`Chat::held`).
//!
//! This keeps what the pane needs to know while that happens, and when to stop waiting.

use std::time::{Duration, Instant};

/// How long the waiting messages may stay queued after the interrupt was answered before Switch
/// stops showing "sending now" and says so. Delivery took under half a second in the live check.
pub(super) const SETTLE: Duration = Duration::from_secs(5);

pub(super) const NOTHING_RUNS: &str = "OpenCode is not working on a step, so there is nothing to stop.";
pub(super) const NOT_SENT: &str = "Could not reach OpenCode. The message is still queued.";
pub(super) const UNCONFIRMED: &str = "Could not confirm Stop and send now with OpenCode.";
pub(super) const STILL_QUEUED: &str = "OpenCode has not taken the waiting message yet. It is still queued.";
pub(crate) const ASKS_WAIT: &str =
    "Answer the waiting permission or question first: stopping the step now would cancel it.";
pub(crate) const TAKE_BACK_WAIT: &str = "Wait for Take back to finish: OpenCode would send everything still waiting.";
pub(super) const RUN_CHANGED: &str = "The turn changed before Stop and send now went, so nothing was stopped.";
pub(crate) const ON_ITS_WAY: &str = "Your message on its way starts the turn and sends the waiting ones first.";

#[derive(Debug)]
pub(super) struct SendNow {
    /// The messages that were queued when the user asked: every one of them goes in.
    ids: Vec<String>,
    /// Its interrupt call: only that call's answer settles it.
    ticket: u64,
    /// Asked while nothing ran: it stops nothing.
    idle: bool,
    /// The chat's run-event count when asked: a run that started or ended since makes it stale.
    run_events: u64,
    /// When the answer to the interrupt came; `None` while it is awaited.
    answered: Option<Instant>,
    /// The answer left it uncertain whether the interrupt reached OpenCode.
    uncertain: bool,
}

/// Where a Send now stands after a change.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Settled {
    /// Still on its way.
    Waiting,
    /// Over: every message went in or was taken back. Nothing to say.
    Done,
    /// Over without these messages going in: say this.
    GaveUp(&'static str, Vec<String>),
}

impl SendNow {
    pub(super) fn new(ids: Vec<String>, ticket: u64, idle: bool, run_events: u64) -> Self {
        Self { ids, ticket, idle, run_events, answered: None, uncertain: false }
    }

    pub(super) fn idle(&self) -> bool {
        self.idle
    }

    pub(super) fn run_events(&self) -> u64 {
        self.run_events
    }

    pub(super) fn covers(&self, id: &str) -> bool {
        self.ids.iter().any(|i| i == id)
    }

    pub(super) fn ticket(&self) -> u64 {
        self.ticket
    }

    /// The interrupt was answered: it went through (`uncertain` when the answer was lost and it
    /// may or may not have). A certain failure ends the Send now instead.
    pub(super) fn answered(&mut self, now: Instant, uncertain: bool) {
        self.answered = Some(now);
        self.uncertain = uncertain;
    }

    /// Whether this is over, given which messages still wait (`waiting(id)`: still in the
    /// outbox, in any state).
    pub(super) fn settle(&mut self, now: Instant, waiting: impl Fn(&str) -> bool) -> Settled {
        self.ids.retain(|id| waiting(id));
        if self.ids.is_empty() {
            Settled::Done
        } else if self.deadline().is_some_and(|at| now >= at) {
            Settled::GaveUp(if self.uncertain { UNCONFIRMED } else { STILL_QUEUED }, std::mem::take(&mut self.ids))
        } else {
            Settled::Waiting
        }
    }

    /// When to give up waiting; none while the interrupt is unanswered (the link answers every
    /// call within its request timeout, with `Lost` at the latest).
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.answered.map(|at| at + SETTLE)
    }
}
