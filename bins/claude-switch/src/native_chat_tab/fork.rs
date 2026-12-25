//! Create a new history file at a prompt's original journal position, off the window thread.

use std::path::PathBuf;
use std::time::Instant;

use claude_switch_agent::history::History;
use claude_switch_core::config::{Endpoint, native_history};
use mdshared_app::job::Job;

use super::NativeTab;
use crate::opencode_chat::types::DraftText;
use crate::source::Source;
use crate::state::AppState;

pub(crate) type Jobs = Vec<Job<Result<Fork, String>>>;

pub(crate) struct Fork {
    folder: PathBuf,
    native: NativeTab,
    draft: DraftText,
    /// The endpoint the tab opened on: the fork opens on it, or not at all.
    source: Endpoint,
}

pub(super) const NOTICE: &str = "Forked conversation. Project files preserved.";

impl AppState {
    pub(crate) fn start_native_fork(&mut self, tab: u64, prompt: &str, draft: DraftText) {
        let Some(from) = self.tabs.get(tab) else { return };
        let (Some(folder), Some(old)) = (from.folder.clone(), from.native.clone()) else { return };
        let native = fork_tab(&old);
        let Source::Real(roots) = &self.source else {
            let Some(session) =
                from.opencode_chat.as_ref().and_then(|pane| pane.fork_preview(native.session.clone(), prompt))
            else {
                return;
            };
            match self.native_pane_with_session(
                &folder,
                &native,
                Some(draft),
                Vec::new(),
                false,
                None,
                None,
                Some(session),
                None,
            ) {
                Ok((mut pane, live)) => {
                    pane.draft_notice(NOTICE);
                    let id = self.show_native_tab(folder, pane, native);
                    self.native_lives.insert(id, live);
                    self.refresh_tab_addresses();
                    self.sync_native_rules(super::RulesFrom::Opening);
                }
                Err(why) => self.error("Could not open the fork", why),
            }
            return;
        };
        let source = native_history(roots, self.marks.native_origin(&old.session).unwrap_or(&folder), &old.session);
        let target = native_history(roots, &folder, &native.session);
        // The endpoint the tab opened on: the fork opens on it, or not at all.
        let Some(opened) = self.native_lives.get(&tab).and_then(|live| live.endpoint.clone()) else { return };
        let prompt = prompt.to_owned();
        match Job::start(self.wake_fn(), move |_, _| {
            History::branch_at(&source, &target, &native.session, &prompt, true).map_err(|e| e.to_string())?;
            Ok(Fork { folder, native, draft, source: opened })
        }) {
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
        // The copy took a moment: the endpoint is the one the tab opened on, or the fork stays
        // closed. A replacement under the same name must not take the conversation elsewhere.
        let fits = self.endpoint(&fork.native.endpoint).is_ok_and(|now| now.fits(&fork.source));
        if !fits {
            self.error(
                "Could not open the fork",
                format!("{} changed in Settings while the conversation was copied. The fork is saved: open it from the sessions list once the endpoint is as you want it.", fork.native.endpoint),
            );
            return;
        }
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

fn fork_tab(old: &NativeTab) -> NativeTab {
    NativeTab { session: crate::opencode_chat::new_session_id(), scheduled: None, ..old.clone() }
}

#[cfg(test)]
#[test]
fn a_fork_inherits_its_tab_mode() {
    let original = NativeTab {
        scheduled: Some(serde_json::from_value(serde_json::json!({"at": 42, "proof": vec![0u8; 32]})).unwrap()),
        session: "original".into(),
        endpoint: "fixture".into(),
        model: "model".into(),
        effort: Some("low".into()),
        mode: super::NativeMode::Sandbox,
        network: true,
    };
    let fork = fork_tab(&original);
    assert_eq!((fork.mode, fork.network), (original.mode, original.network));
    assert_ne!(fork.session, original.session);
    assert!(fork.scheduled.is_none());
    assert_eq!((&fork.endpoint, &fork.model, &fork.effort), (&original.endpoint, &original.model, &original.effort));
}

#[cfg(test)]
#[test]
fn cold_chatgpt_fork_keeps_its_mode() {
    super::tests::cold_mode("fork", |st, folder, native, source| {
        st.finish_native_fork(Fork {
            folder: folder.into(),
            native: fork_tab(&native),
            draft: "Continue".into(),
            source,
        });
    });
}
