//! One bounded captured-output read at a time. The window never waits on a
//! command's capture, and a stale completion cannot replace a finished tail.
use super::Inner;
use crate::opencode_chat::panels::PanelRequest;

pub(super) struct Read {
    id: String,
    call: String,
    revision: usize,
    ended: Option<i64>,
    job: mdshared_app::job::Job<String>,
}

impl Inner {
    pub(super) fn panel_request(&mut self, request: PanelRequest) {
        self.status.panels.work.notice = match request {
            PanelRequest::RetryMcp { name, generation } => {
                self.session.retry_mcp(&name, Some(generation));
                self.mcp_panel();
                return;
            }
            PanelRequest::Read { id, call } => {
                let panels = &self.status.panels;
                if self.shell_read.is_some() || panels.work.calls.get(&id) != Some(&call) {
                    return;
                }
                let Some(shell) = panels.shells.iter().find(|s| s.id == id) else { return };
                let (session, wake) = (self.session.clone(), self.wake.clone());
                let (name, launch) = (id.clone(), call.clone());
                let job = mdshared_app::job::Job::start(
                    move || wake(),
                    move |_, _| {
                        session.panel_shell_output(&name, &launch).unwrap_or_else(|| "Output unavailable.".into())
                    },
                );
                match job {
                    Ok(job) => {
                        self.shell_read = Some(Read { id, call, revision: self.mask_revision, ended: shell.ended, job })
                    }
                    Err(_) => {
                        self.status.panels.work.output = Some((id, call, "Output unavailable.".into()));
                        self.status_changed = true;
                    }
                }
                return;
            }
            PanelRequest::StopShell { id, call } => {
                (!self.session.stop_panel_shell(&id, &call)).then_some("That shell is no longer running.")
            }
            PanelRequest::StopChild { id, started } => {
                (!self.session.stop_panel_child(&id, started)).then_some("That agent is no longer running.")
            }
        };
        self.status_changed = true;
        self.shells();
        self.children();
    }

    pub(super) fn finish_panel_read(&mut self) {
        let Some(output) = self.shell_read.as_ref().and_then(|read| read.job.finished()) else { return };
        let Some(Read { id, call, revision, ended, .. }) = self.shell_read.take() else { return };
        let panels = &mut self.status.panels;
        if revision == self.mask_revision
            && panels.work.calls.get(&id) == Some(&call)
            && panels.shells.iter().any(|s| s.id == id && s.ended == ended)
        {
            panels.work.output = Some((id, call, output.unwrap_or_else(|| "Output unavailable.".into()).into()));
        }
        self.status_changed = true;
    }
}
