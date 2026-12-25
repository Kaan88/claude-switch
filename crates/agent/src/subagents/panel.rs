//! A panel press belongs to one start of a Task, not a later resume with the same ID.
use super::{ChildState, Ordering, Subagents};

impl Subagents {
    pub(crate) fn stop_from_panel(&self, id: &str, started: i64) -> bool {
        let Some(child) = self.find(id).filter(|c| c.lean.is_none() && c.started_ms == started) else { return false };
        let run = child.run.lock().unwrap();
        if !matches!(run.state, ChildState::Waiting | ChildState::Running | ChildState::Asking)
            || child.stop.swap(true, Ordering::SeqCst)
        {
            return false;
        }
        if let Some(session) = child.session.get() {
            session.stop();
        }
        self.place.notify_waiters();
        true
    }
}
