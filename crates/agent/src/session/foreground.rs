//! Move a live foreground wait without interrupting the turn or resubmitting a message.
use super::Session;

impl Session {
    /// A foreground command or Task can report its answer later.
    pub fn can_move_foreground(&self) -> bool {
        self.inner.config.wake && self.inner.tools.context().shells.can_move_foreground()
    }

    /// A press on a stale row cannot move work from the next step. Hold the same lock as
    /// steering until the signal is sent, leaving normal queue and goal ordering intact.
    pub fn move_foreground(&self, id: &str) -> bool {
        let state = self.inner.state.lock().unwrap();
        self.inner.config.wake
            && state.running
            && !state.closed
            && state.queue.iter().any(|s| s.id == id && s.own)
            && self.inner.tools.context().shells.move_foreground()
    }
}
