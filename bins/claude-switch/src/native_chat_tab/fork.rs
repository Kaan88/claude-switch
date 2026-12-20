//! Create a new history file at a prompt's original journal position, off the window thread.

use std::path::PathBuf;
use std::time::Instant;

use claude_switch_agent::history::History;
use claude_switch_core::config::native_history;
use mdshared_app::job::Job;

use super::{Live, NativeTab};
use crate::opencode_chat::types::DraftText;
use crate::source::Source;
use crate::state::AppState;

pub(crate) type Jobs = Vec<Job<Result<Fork, String>>>;

pub(crate) struct Fork {
    folder: PathBuf,
    native: NativeTab,
    draft: DraftText,
}

pub(super) const NOTICE: &str = "Forked conversation. Project files were not changed.";

impl AppState {
    pub(crate) fn start_native_fork(&mut self, tab: u64, prompt: &str, draft: DraftText) {
        let Some(from) = self.tabs.get(tab) else { return };
        let (Some(folder), Some(old)) = (from.folder.clone(), from.native.clone()) else { return };
        let native = NativeTab { session: crate::opencode_chat::new_session_id(), ..old.clone() };
        let Source::Real(roots) = &self.source else {
            let Some(session) =
                from.opencode_chat.as_ref().and_then(|pane| pane.fork_preview(native.session.clone(), prompt))
            else {
                return;
            };
            match self.native_pane_with_session(&folder, &native, Some(draft), false, Some(session)) {
                Ok((mut pane, meter, rules)) => {
                    pane.draft_notice(NOTICE);
                    let id = self.show_native_tab(folder, pane, native);
                    self.native_lives.insert(id, Live { meter, rules, ..Live::default() });
                }
                Err(why) => self.error("Could not open the fork", why),
            }
            return;
        };
        let source = native_history(roots, &folder, &old.session);
        let target = native_history(roots, &folder, &native.session);
        let prompt = prompt.to_owned();
        let wake = self.opencode_chat_wake();
        match Job::start(
            move || wake(),
            move |_, _| {
                History::fork_before(&source, &target, &native.session, &prompt).map_err(|e| e.to_string())?;
                Ok(Fork { folder, native, draft })
            },
        ) {
            Ok(job) => self.native_forks.push(job),
            Err(e) => self.error("Could not fork the conversation", e.to_string()),
        }
    }

    pub(super) fn take_native_forks(&mut self) -> bool {
        let jobs = std::mem::take(&mut self.native_forks);
        let mut changed = false;
        for job in jobs {
            if job.running() {
                self.native_forks.push(job);
                continue;
            }
            changed = true;
            match job.take() {
                Some(Ok(fork)) => self.finish_native_fork(fork),
                Some(Err(why)) => self.error("Could not fork the conversation", why),
                None => self.error("Could not fork the conversation", "The history copy ended early.".into()),
            }
        }
        changed
    }

    fn finish_native_fork(&mut self, fork: Fork) {
        match self.open_native_agent_tab(&fork.folder, Some(fork.native), Some(fork.draft)) {
            Ok(id) => {
                if let Some(pane) = self.tabs.get_mut(id).and_then(|tab| tab.opencode_chat.as_mut()) {
                    pane.draft_notice(NOTICE);
                }
                self.autosave_soon(Instant::now());
            }
            Err(why) => self.error("Could not open the fork", why),
        }
    }
}
