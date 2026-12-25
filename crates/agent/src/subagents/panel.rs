//! A panel press belongs to one start of a Task, not a later resume with the same ID.
use super::Subagents;

impl Subagents {
    pub(crate) fn stop_from_panel(&self, id: &str, started: i64) -> bool {
        self.task(id).filter(|c| c.started_ms == started).is_some_and(|child| self.stop_task(&child))
    }
}
