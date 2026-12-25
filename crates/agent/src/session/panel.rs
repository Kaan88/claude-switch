//! Panel actions run on the session worker. Reading captured output may wait for the disk.
use super::Session;

impl Session {
    /// The same bounded, redacted output available to the session. This does
    /// not consume a background notification or advance its read position.
    pub fn panel_shell_output(&self, id: &str, call: &str) -> Option<String> {
        let shell = self.inner.tools.context().shells.find_for(id, self.inner.shell_owner_filter())?;
        if shell.is_agent() || shell.call() != call {
            return None;
        }
        Some(self.mask_text(&shell.output()))
    }

    /// Recheck ownership and identity after the confirmation.
    pub fn stop_panel_shell(&self, id: &str, call: &str) -> bool {
        let Some(shell) = self.inner.tools.context().shells.find_for(id, self.inner.shell_owner_filter()) else {
            return false;
        };
        if shell.is_agent() || shell.call() != call || shell.ending().is_some() {
            return false;
        }
        shell.kill();
        true
    }

    /// Stop only this particular Task. Its own waiter publishes the result.
    pub fn stop_panel_child(&self, id: &str, started: i64) -> bool {
        self.inner.subagents.as_ref().is_some_and(|children| children.stop_from_panel(id, started))
    }
}
