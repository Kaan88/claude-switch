//! The one-time question when OpenCode or claude-workers is found (welcome screen, Settings),
//! and the short real test call before Switch relies on either (`claude_switch_core::helpers`).
//! Until the user says yes nothing changes; a failed test keeps Claude in use and says why.

use claude_switch_core::helpers::{Check, WORKERS};
use mdshared_app::job::Job;

use crate::dialogs::{Dialog, Pending};
use crate::state::AppState;

/// What a question is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    OpenCode,
    Workers,
}

/// A test call running in the background: what it tests and its worker.
pub struct Probe {
    what: String,
    job: Job<Result<(), String>>,
}

/// The question's text.
pub(crate) fn question(piece: Piece) -> (&'static str, &'static str, &'static str) {
    match piece {
        Piece::OpenCode => (
            "Use OpenCode in Switch?",
            "OpenCode was found. Switch works without it: Claude (Haiku, on the account that owns the session) \
             writes handover summaries and search summaries. With OpenCode, the model you choose writes them \
             instead. Switch makes a short test call first and keeps Claude if it fails. \
             Choose the model in Hand over… or Settings › Sessions.",
            "Use OpenCode",
        ),
        Piece::Workers => (
            "Use claude-workers in Switch?",
            "claude-workers was found. Switch works without it. With it, Switch shows the Workers page and sets \
             which account Claude workers use. Switch checks that claude-workers answers first.",
            "Use workers",
        ),
    }
}

impl AppState {
    /// The question due for what was found, marked as asked so it comes only once; `then` opens
    /// after it is answered. `None` when nothing is due.
    pub(crate) fn helper_question(
        &mut self,
        opencode: bool,
        workers: bool,
        then: Option<&'static str>,
    ) -> Option<Dialog> {
        let helpers = &self.config.helpers;
        let piece = if helpers.ask_opencode(opencode) {
            Piece::OpenCode
        } else if helpers.ask_workers(workers) {
            Piece::Workers
        } else {
            return None;
        };
        match piece {
            Piece::OpenCode => self.config.helpers.opencode_asked = true,
            Piece::Workers => self.config.helpers.workers_asked = true,
        }
        self.save_config();
        let (title, text, ok) = question(piece);
        Some(Dialog::Confirm {
            title: title.into(),
            text: text.into(),
            ok: ok.into(),
            then: Pending::UseHelper { piece, yes_then: then },
        })
    }

    /// The answer. Yes records the choice and starts the test call; no changes nothing.
    pub(crate) fn answer_helper(&mut self, piece: Piece, yes: bool, then: Option<&'static str>) {
        if yes {
            match piece {
                Piece::OpenCode => {
                    self.config.helpers.handover = true;
                    self.config.helpers.names = true;
                    let model = self.config.compact.model.clone();
                    if claude_switch_core::compact::provider(&model).is_some() {
                        self.start_helper_probe(Piece::OpenCode, &model);
                    }
                }
                Piece::Workers => {
                    self.config.helpers.workers = true;
                    self.start_helper_probe(Piece::Workers, WORKERS);
                }
            }
            self.save_config();
        }
        if let Some(category) = then
            && self.dialog.is_none()
        {
            self.dialog = Some(crate::dialogs::settings_page(self, Some(category)));
        }
    }

    /// Starts the test call for `what` (an OpenCode model, or [`WORKERS`]). In the demo the
    /// answer is a pass at once.
    pub(crate) fn start_helper_probe(&mut self, piece: Piece, what: &str) {
        let Some(roots) = self.source.roots().cloned() else {
            self.config.helpers.record(Check { what: what.into(), ok: true, why: String::new() });
            return;
        };
        let model = what.to_owned();
        let job = Job::start(self.wake_fn(), move |cancel, _| match piece {
            Piece::OpenCode => {
                let program = crate::compact_runner::opencode().map_err(|_| "OpenCode was not found".to_owned())?;
                crate::compact_runner::probe(&program, &model, || cancel.cancelled())
            }
            Piece::Workers => {
                crate::compact_runner::probe_workers(&roots.primary_cli_dir().join("mcp-servers").join("workers"))
            }
        });
        if let Ok(job) = job {
            self.helper_probe = Some(Probe { what: what.into(), job });
        }
    }

    /// The test call's result, once it ended: recorded, and said. True when something changed.
    pub(crate) fn take_helper_probe(&mut self) -> bool {
        if !self.helper_probe.as_ref().is_some_and(|p| !p.job.running()) {
            return false;
        }
        let Probe { what, job } = self.helper_probe.take().expect("checked above");
        let result = job.take().unwrap_or_else(|| Err("the test stopped".into()));
        self.helper_tested(what, result);
        true
    }

    pub(crate) fn helper_tested(&mut self, what: String, result: Result<(), String>) {
        let name = if what == WORKERS { "claude-workers".to_owned() } else { format!("OpenCode ({what})") };
        match &result {
            Ok(()) => self.toast(format!("{name} answered the test call and is used."), std::time::Instant::now()),
            Err(why) => self.error(
                "Claude stays in use",
                format!("{name} did not pass the test call: {why}. Switch keeps using Claude Code for this."),
            ),
        }
        let (ok, why) = match result {
            Ok(()) => (true, String::new()),
            Err(why) => (false, why),
        };
        self.config.helpers.record(Check { what, ok, why });
        self.save_config();
        self.check_workers_folder();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    fn demo() -> AppState {
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.config.helpers = Default::default();
        st
    }

    #[test]
    fn found_pieces_are_asked_about_once_and_no_changes_nothing() {
        let mut st = demo();
        assert!(st.helper_question(false, false, None).is_none(), "nothing found, nothing asked");
        let Some(Dialog::Confirm { then: Pending::UseHelper { piece, .. }, .. }) = st.helper_question(true, true, None)
        else {
            panic!("asks")
        };
        assert_eq!(piece, Piece::OpenCode);
        st.answer_helper(Piece::OpenCode, false, None);
        assert!(!st.config.helpers.handover && !st.config.helpers.names, "no changes nothing");
        let Some(Dialog::Confirm { then: Pending::UseHelper { piece, .. }, .. }) = st.helper_question(true, true, None)
        else {
            panic!("then workers")
        };
        assert_eq!(piece, Piece::Workers);
        assert!(st.helper_question(true, true, None).is_none(), "each asked once");
        assert_eq!(st.config.helpers.handover_writer(&st.config.compact), claude_switch_core::helpers::Writer::Claude);
    }

    #[test]
    fn a_yes_with_a_failed_test_keeps_claude_and_says_why() {
        let mut st = demo();
        st.config.compact.model = "fake/model".into();
        st.config.compact.consents.insert("fake".into());
        st.answer_helper(Piece::OpenCode, true, None);
        assert!(st.config.helpers.handover);
        assert_eq!(
            st.config.helpers.handover_writer(&st.config.compact),
            claude_switch_core::helpers::Writer::OpenCode("fake/model".into()),
            "the demo's test passes"
        );
        st.helper_tested("fake/model".into(), Err("no credentials for fake".into()));
        assert_eq!(st.config.helpers.handover_writer(&st.config.compact), claude_switch_core::helpers::Writer::Claude);
        let info = st.info.as_ref().expect("says why");
        assert!(info.message().contains("no credentials for fake") && info.message().contains("Claude Code"));
    }
}
