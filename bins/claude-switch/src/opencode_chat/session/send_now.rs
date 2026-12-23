//! Why "Stop and send now" on a queued message has to wait.

pub(crate) const ASKS_WAIT: &str =
    "Answer the waiting permission or question first: stopping the step now would cancel it.";
pub(crate) const TAKE_BACK_WAIT: &str = "Wait for Take back to finish: OpenCode would send everything still waiting.";
pub(crate) const ON_ITS_WAY: &str = "Your message on its way starts the turn and sends the waiting ones first.";
