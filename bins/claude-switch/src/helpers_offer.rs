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

/// A test call running in the background: what it is about, what it tests and its worker.
pub struct Probe {
    piece: Piece,
    what: String,
    job: Job<Result<(), String>>,
}

/// The question's text.
pub(crate) fn question(piece: Piece) -> (&'static str, &'static str, &'static str) {
    match piece {
        Piece::OpenCode => (
            "Use OpenCode in Switch?",
            "OpenCode was found. Switch works without it: Claude Haiku writes handover summaries (on the account \
             the session runs as) and search summaries (on the account set for Claude workers). With OpenCode, \
             the model you choose writes them instead. Switch makes a short test call first and keeps Claude if \
             it fails. You can change this any time in Settings › Handovers and Settings › Sessions.",
            "Use OpenCode",
        ),
        Piece::Workers => (
            "Use claude-workers in Switch?",
            "claude-workers was found. Switch works without it. With it, Switch shows the Workers page and sets \
             which account Claude workers use. Switch checks that claude-workers answers first. You can change \
             this any time in Settings › OpenCode.",
            "Use workers",
        ),
    }
}

impl AppState {
    /// Whether OpenCode and claude-workers (the bridge itself) are installed. Tests set
    /// `helper_found`; without it a test sees neither, whatever this machine has.
    pub(crate) fn helpers_found(&self) -> (bool, bool) {
        if let Some(found) = self.helper_found {
            return found;
        }
        match self.source.roots() {
            Some(roots) if !cfg!(test) => (
                crate::compact_runner::opencode().is_ok(),
                roots.primary_cli_dir().join("mcp-servers").join("workers").join("workers.mjs").is_file(),
            ),
            _ => (false, false),
        }
    }

    /// The question due for what was found; `then` opens after it is answered. `None` when
    /// nothing is due. It counts as asked only once answered (`answer_helper`).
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
        let (title, text, ok) = question(piece);
        Some(Dialog::Confirm {
            title: title.into(),
            text: text.into(),
            ok: ok.into(),
            then: Pending::UseHelper { piece, yes_then: then },
        })
    }

    /// The answer. Yes records the choice and starts the test call. No (or Esc) changes nothing;
    /// the first one lets the question come once more, the second ends it. Settings can change
    /// either answer later.
    pub(crate) fn answer_helper(&mut self, piece: Piece, yes: bool, then: Option<&'static str>) {
        let h = &mut self.config.helpers;
        let (asked, dismissed) = match piece {
            Piece::OpenCode => (&mut h.opencode_asked, &mut h.opencode_dismissed),
            Piece::Workers => (&mut h.workers_asked, &mut h.workers_dismissed),
        };
        if yes || *dismissed {
            *asked = true;
        } else {
            *dismissed = true;
        }
        if yes {
            match piece {
                Piece::OpenCode => {
                    self.config.helpers.handover = true;
                    self.config.helpers.names = true;
                }
                Piece::Workers => self.config.helpers.workers = true,
            }
        }
        self.save_config();
        if yes {
            self.test_helper(piece);
        }
        if let Some(category) = then
            && self.dialog.is_none()
        {
            self.dialog = Some(crate::dialogs::settings_page(self, Some(category)));
        }
    }

    /// Tests `piece` when it is in use: OpenCode with the handover model (or the search model),
    /// workers with `workers.mjs list`. Also Settings' "Test again".
    pub(crate) fn test_helper(&mut self, piece: Piece) {
        match piece {
            Piece::OpenCode => {
                let h = &self.config.helpers;
                let search = match &self.config.meaning.engine {
                    claude_switch_core::meaning::Engine::OpenCode(model) if h.names => Some(model.clone()),
                    _ => None,
                };
                let model = Some(self.config.compact.model.clone())
                    .filter(|m| h.handover && claude_switch_core::compact::provider(m).is_some())
                    .or(search);
                if let Some(model) = model {
                    self.start_helper_probe(Piece::OpenCode, &model);
                }
            }
            Piece::Workers if self.config.helpers.workers => self.start_helper_probe(Piece::Workers, WORKERS),
            Piece::Workers => {}
        }
    }

    /// An OpenCode model was chosen or changed (Hand over…, Settings): test it before it is relied on.
    pub(crate) fn opencode_model_chosen(&mut self, model: &str) {
        if claude_switch_core::compact::provider(model).is_some() {
            self.start_helper_probe(Piece::OpenCode, model);
        }
    }

    /// Settings › Handovers' writer: `None` is Claude, `Some(model)` an OpenCode model (a yes).
    pub(crate) fn set_handover_writer(&mut self, model: Option<String>) {
        match model {
            None => self.config.helpers.handover = false,
            Some(model) => {
                self.config.helpers.handover = true;
                self.config.helpers.opencode_asked = true;
                self.opencode_model_chosen(&model);
            }
        }
        self.save_config();
    }

    /// Settings › OpenCode's "Use claude-workers".
    pub(crate) fn set_use_workers(&mut self, on: bool) {
        self.config.helpers.workers = on;
        self.config.helpers.workers_asked = true;
        self.save_config();
        if on {
            self.test_helper(Piece::Workers);
        }
        self.check_workers_folder();
    }

    /// Starts the test call for `what` (an OpenCode model, or [`WORKERS`]); one runs per piece,
    /// a new one replacing the old. In the demo the answer is a pass at once.
    pub(crate) fn start_helper_probe(&mut self, piece: Piece, what: &str) {
        let Some(roots) = self.source.roots().cloned() else {
            self.config.helpers.record(Check { what: what.into(), ok: true, why: String::new() });
            return;
        };
        // Tests answer with `helper_tested`: no test calls this machine's OpenCode or bridge.
        if cfg!(test) {
            log_probe(what);
            return;
        }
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
            if let Some(old) = self.helper_probes.iter().position(|p| p.piece == piece) {
                self.helper_probes.remove(old).job.cancel();
            }
            self.helper_probes.push(Probe { piece, what: what.into(), job });
        }
    }

    /// A probe of `piece` is running.
    pub(crate) fn helper_testing(&self, piece: Piece) -> bool {
        self.helper_probes.iter().any(|p| p.piece == piece)
    }

    /// The test calls that ended: recorded, and said. True when something changed.
    pub(crate) fn take_helper_probe(&mut self) -> bool {
        let (done, running): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.helper_probes).into_iter().partition(|p| !p.job.running());
        self.helper_probes = running;
        let changed = !done.is_empty();
        for Probe { what, job, .. } in done {
            let result = job.take().unwrap_or_else(|| Err("the test stopped".into()));
            self.helper_tested(what, result);
        }
        changed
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
        self.record_helper_run(what, result);
        self.check_workers_folder();
        crate::dialogs::refresh_helper_rows(self);
    }

    /// Records how a call to `what` went (a test, or a real run): a later success clears a failure.
    pub(crate) fn record_helper_run(&mut self, what: String, result: Result<(), String>) {
        let (ok, why) = match result {
            Ok(()) => (true, String::new()),
            Err(why) => (false, why),
        };
        self.config.helpers.record(Check { what, ok, why });
        self.save_config();
    }
}

#[cfg(not(test))]
fn log_probe(_: &str) {}

#[cfg(test)]
fn log_probe(what: &str) {
    PROBED.with(|p| p.borrow_mut().push(what.to_owned()));
}

#[cfg(test)]
thread_local! {
    /// What tests asked to probe, in order.
    pub(crate) static PROBED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::{CANCEL, OK};
    use crate::source::Source;
    use claude_switch_core::helpers::Writer;
    use std::time::Instant;

    /// A real settings file in a scratch folder, so every answer goes through save and re-parse.
    fn real(tag: &str) -> (AppState, claude_switch_core::Roots, crate::testing::Scratch) {
        let scratch = crate::testing::Scratch::new(tag);
        let folder = scratch.to_path_buf();
        let roots = claude_switch_core::Roots { home: folder.join("home"), appdata: folder.join("appdata") };
        let st = AppState::new(Source::Real(roots.clone()), Some(false), Default::default());
        PROBED.with(|p| p.borrow_mut().clear());
        (st, roots, scratch)
    }

    fn probed() -> Vec<String> {
        PROBED.with(|p| p.borrow().clone())
    }

    fn question_of(st: &AppState) -> Option<Piece> {
        match &st.dialog {
            Some(Dialog::Confirm { then: Pending::UseHelper { piece, .. }, .. }) => Some(*piece),
            _ => None,
        }
    }

    #[test]
    fn settings_asks_about_found_pieces_then_opens_the_page_and_a_dismissal_comes_back_once() {
        let (mut st, roots, _scratch) = real("cs-helpers-ask");
        st.dialog = Some(crate::dialogs::settings(&mut st, Some("Handovers")));
        assert!(matches!(st.dialog, Some(Dialog::Settings(_))), "nothing found, nothing asked");
        st.dialog = None;
        st.helper_found = Some((true, true));
        let open = |st: &mut AppState| st.dialog = Some(crate::dialogs::settings(st, Some("Handovers")));
        open(&mut st);
        assert_eq!(question_of(&st), Some(Piece::OpenCode));
        crate::dialogs::click(&mut st, Instant::now(), CANCEL, 0.0);
        assert!(matches!(&st.dialog, Some(Dialog::Settings(_))), "then the page");
        assert_eq!(st.settings_category, Some("Handovers"));
        let disk = claude_switch_core::config::load(&roots).helpers;
        assert!(disk.opencode_dismissed && !disk.opencode_asked && !disk.handover, "{disk:?}");
        // Dismissed once: it comes again once, and the second no ends it.
        open(&mut st);
        assert_eq!(question_of(&st), Some(Piece::OpenCode));
        crate::dialogs::click(&mut st, Instant::now(), CANCEL, 0.0);
        assert!(claude_switch_core::config::load(&roots).helpers.opencode_asked);
        // Then workers: yes starts the test call and opens the page.
        open(&mut st);
        assert_eq!(question_of(&st), Some(Piece::Workers));
        crate::dialogs::click(&mut st, Instant::now(), OK, 0.0);
        assert!(matches!(st.dialog, Some(Dialog::Settings(_))));
        assert_eq!(probed(), [WORKERS]);
        let disk = claude_switch_core::config::load(&roots).helpers;
        assert!(disk.workers && disk.workers_asked && !disk.handover);
        open(&mut st);
        assert!(matches!(st.dialog, Some(Dialog::Settings(_))), "nothing more to ask");
    }

    #[test]
    fn a_failed_test_keeps_claude_says_why_and_a_later_success_clears_it() {
        let (mut st, roots, _scratch) = real("cs-helpers-probe");
        claude_switch_core::config::update_compact(&roots, |p| {
            p.model = "fake/model".into();
            p.consents.insert("fake".into());
            Ok(())
        })
        .unwrap();
        st.config = claude_switch_core::config::load(&roots);
        st.answer_helper(Piece::OpenCode, true, None);
        assert_eq!(probed(), ["fake/model"], "the yes tests the chosen model");
        st.helper_tested("fake/model".into(), Err("no credentials for fake".into()));
        let info = st.info.as_ref().expect("says why");
        assert!(info.message().contains("no credentials for fake") && info.message().contains("Claude Code"));
        let disk = claude_switch_core::config::load(&roots);
        assert_eq!(disk.helpers.handover_writer(&disk.compact), Writer::Claude, "kept after a re-parse");
        // A model chosen later is tested; its success clears the failure.
        st.opencode_model_chosen("fake/model");
        assert_eq!(probed().len(), 2);
        st.helper_tested("fake/model".into(), Ok(()));
        let disk = claude_switch_core::config::load(&roots);
        assert_eq!(disk.helpers.handover_writer(&disk.compact), Writer::OpenCode("fake/model".into()));
    }

    #[test]
    fn settings_controls_change_the_answers_both_ways() {
        let (mut st, roots, _scratch) = real("cs-helpers-controls");
        st.set_handover_writer(Some("fake/model".into()));
        assert!(claude_switch_core::config::load(&roots).helpers.handover);
        assert_eq!(probed(), ["fake/model"]);
        st.set_handover_writer(None);
        assert!(!claude_switch_core::config::load(&roots).helpers.handover, "back to Claude");
        st.set_use_workers(true);
        assert!(claude_switch_core::config::load(&roots).helpers.workers);
        st.set_use_workers(false);
        let disk = claude_switch_core::config::load(&roots).helpers;
        assert!(!disk.workers && disk.workers_asked);
        assert!(!disk.workers_on());
        st.sync_worker_accounts();
        assert!(!roots.workers_file().exists(), "after a no Switch writes nothing of claude-workers'");
    }
}
