//! Unfinished work in open native agent tabs, for close, Close others, window close and update
//! restarts. Native tabs run their turns, subagents, background shells, MCP/worker calls and
//! goals inside Switch, so closing a tab or restarting the app ends all of them.

use std::sync::atomic::Ordering;

use claude_switch_agent::subagents::ChildState as SubState;

use super::Live;
use crate::opencode_chat::panels::WorkerRun;
use crate::opencode_chat::types::RunState;
use crate::state::AppState;
use crate::tabs::Tab;

/// Live work in one or more native agent tabs that closing or restarting would end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NativeWork {
    pub turn: bool,
    pub writing: bool,
    pub subagents: bool,
    pub shells: bool,
    pub mcp_calls: bool,
    pub workers: bool,
    pub goal: bool,
}

impl NativeWork {
    pub(crate) fn any(&self) -> bool {
        self.turn || self.writing || self.subagents || self.shells || self.mcp_calls || self.workers || self.goal
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        self.turn |= other.turn;
        self.writing |= other.writing;
        self.subagents |= other.subagents;
        self.shells |= other.shells;
        self.mcp_calls |= other.mcp_calls;
        self.workers |= other.workers;
        self.goal |= other.goal;
    }

    fn items(&self, mode: PhraseMode) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.turn {
            out.push(match mode {
                PhraseMode::SingleTab => "its running turn",
                PhraseMode::MultiTab => "running turns",
                PhraseMode::Restart => "a running turn",
            });
        }
        if self.writing {
            out.push(match mode {
                PhraseMode::MultiTab => "summaries being written",
                PhraseMode::SingleTab | PhraseMode::Restart => "a summary being written",
            });
        }
        if self.subagents {
            out.push("running subagents");
        }
        if self.shells {
            out.push("background shells");
        }
        match (self.workers, self.mcp_calls) {
            (true, true) => out.push("worker and MCP calls"),
            (true, false) => out.push("worker jobs"),
            (false, true) => out.push("MCP or worker calls"),
            (false, false) => {}
        }
        if self.goal {
            out.push(match mode {
                PhraseMode::SingleTab => "its running goal",
                PhraseMode::MultiTab => "running goals",
                PhraseMode::Restart => "a running goal",
            });
        }
        out
    }

    /// Truthful confirmation text when closing one native tab.
    pub(crate) fn close_tab_warning(&self) -> String {
        let items = join_plain(&self.items(PhraseMode::SingleTab));
        format!("Closing ends {items}. You can reopen the conversation later.")
    }

    /// Truthful confirmation text when clearing one native tab.
    pub(crate) fn clear_warning(&self) -> String {
        let items = join_plain(&self.items(PhraseMode::SingleTab));
        format!("Clearing ends {items} and starts a fresh conversation with empty context.")
    }

    /// Truthful confirmation text when closing other tabs that include active native tabs.
    pub(crate) fn close_others_warning(&self, active_tabs: usize) -> String {
        let mode = if active_tabs > 1 { PhraseMode::MultiTab } else { PhraseMode::SingleTab };
        let items = join_plain(&self.items(mode));
        if active_tabs <= 1 {
            format!("Closing ends {items} in the other native tab.")
        } else {
            format!("Closing ends {items} in {active_tabs} other native tabs.")
        }
    }

    /// Truthful confirmation text when closing the window while native tabs are active.
    pub(crate) fn quit_warning(&self, active_tabs: usize) -> String {
        let mode = if active_tabs > 1 { PhraseMode::MultiTab } else { PhraseMode::SingleTab };
        let items = join_plain(&self.items(mode));
        if active_tabs <= 1 {
            format!("A native tab is still active: closing the window ends {items}.")
        } else {
            format!("{active_tabs} native tabs are still active: closing the window ends {items}.")
        }
    }

    /// Noun phrase for the update-restart notice: "Tab \"...\" has <summary>, which the restart would end."
    pub(crate) fn restart_summary(&self) -> String {
        join_plain(&self.items(PhraseMode::Restart))
    }
}

#[derive(Clone, Copy)]
enum PhraseMode {
    SingleTab,
    MultiTab,
    Restart,
}

pub(crate) fn join_plain(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [a, b] => format!("{a} and {b}"),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

impl AppState {
    /// Live work in `tab` when it is a native agent tab; empty for every other tab kind.
    pub(crate) fn native_work(&self, tab: &Tab) -> NativeWork {
        if tab.native.is_none() {
            return NativeWork::default();
        }
        let live = self.native_lives.get(&tab.id);
        let status = tab.opencode_chat.as_ref().and_then(|p| p.attention_status());
        let session = live.and_then(|l| l.meter.session());
        let turn = tab.opencode_chat.as_ref().is_some_and(|p| p.running())
            || session.as_ref().is_some_and(|s| s.is_running() || s.is_asking())
            || status.is_some_and(|s| matches!(s.run, RunState::Running | RunState::Stopping) || !s.asks.is_empty());
        let writing = live.is_some_and(Live::writing);
        let subagents = status.is_some_and(|s| s.panels.children.iter().any(|c| c.state.active()))
            || session.as_ref().is_some_and(|s| {
                s.children().iter().any(|c| matches!(c.state, SubState::Waiting | SubState::Running | SubState::Asking))
            });
        let session_shells = session.as_ref().map(|s| s.shells());
        let shells = status.is_some_and(|s| s.panels.shells.iter().any(|sh| sh.state.active() && !sh.is_call))
            || session_shells.as_ref().is_some_and(|list| list.iter().any(|sh| sh.ended.is_none() && !sh.is_call));
        let mcp_calls = status.is_some_and(|s| s.panels.shells.iter().any(|sh| sh.state.active() && sh.is_call))
            || session_shells.as_ref().is_some_and(|list| list.iter().any(|sh| sh.ended.is_none() && sh.is_call))
            || live.is_some_and(|l| l.meter.jobs.load(Ordering::Relaxed));
        let workers = status.is_some_and(|s| s.panels.workers.iter().any(WorkerRun::live));
        let goal = live.is_some_and(|l| l.meter.goal.lock().unwrap().as_ref().is_some_and(|g| g.active))
            || status.is_some_and(|s| s.native_goal.as_ref().is_some_and(|g| g.active));
        NativeWork { turn, writing, subagents, shells, mcp_calls, workers, goal }
    }

    /// Aggregates live native work over `tabs`, returning the combined work and the number of
    /// native tabs that have any active work.
    pub(crate) fn native_work_total<'a>(&self, tabs: impl Iterator<Item = &'a Tab>) -> (NativeWork, usize) {
        let mut total = NativeWork::default();
        let mut active_tabs = 0;
        for tab in tabs {
            let work = self.native_work(tab);
            if work.any() {
                active_tabs += 1;
                total.merge(&work);
            }
        }
        (total, active_tabs)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use claude_switch_core::bridge::{Job, State as BridgeState, WorkerCall};

    use crate::dialogs::{Dialog, Pending};
    use crate::native_chat::goal::Goal;
    use crate::native_chat_tab::NativeTab;
    use crate::opencode_chat::panels::{Child, ChildState, Shell, WorkerRun};
    use crate::opencode_chat::types::{
        Attach, Command, DraftText, LinkState, Outgoing, Port, PromptText, RunState, SendState, Status, Unsent, Update,
    };
    use crate::source::Source;
    use crate::state::AppState;
    use crate::tabs::NewTab;
    use crate::term::Term;
    use crate::view::opencode::OpenCodePane;

    #[derive(Clone, Default)]
    struct TestPort {
        updates: Arc<Mutex<Vec<Update>>>,
    }

    impl TestPort {
        fn push(&self, status: Status) {
            self.updates.lock().unwrap().push(Update::Status(Box::new(status)));
        }
    }

    impl Port for TestPort {
        fn send(&self, _cmd: Command) -> bool {
            true
        }
        fn drain(&self) -> Vec<Update> {
            std::mem::take(&mut *self.updates.lock().unwrap())
        }
    }

    fn base_status() -> Status {
        Status {
            link: LinkState::Ready { version: String::new() },
            session: Some("ses_native".into()),
            ..Status::default()
        }
    }

    fn open_native_with_status(st: &mut AppState, label: &str, status: Status) -> (u64, TestPort) {
        let port = TestPort::default();
        port.push(status);
        let mut pane = OpenCodePane::new(Box::new(port.clone()), PathBuf::from("/repo"), String::new());
        pane.set_native();
        let new = NewTab { label: label.into(), color: [0; 3], session: None, account: None };
        let id = st.tabs.open(new, Term::empty(st.grid));
        let tab = st.tabs.get_mut(id).unwrap();
        tab.opencode_chat = Some(Box::new(pane));
        tab.native = Some(NativeTab {
            scheduled: None,
            session: format!("ses_{id}"),
            endpoint: "gw".into(),
            model: "test-model".into(),
            effort: None,
            mode: crate::native_chat_tab::NativeMode::Ask,
            network: false,
        });
        st.native_lives.insert(id, crate::native_chat_tab::Live::default());
        (id, port)
    }

    fn live_worker(id: &str) -> WorkerRun {
        WorkerRun {
            job: id.into(),
            call: "call_1".into(),
            input: WorkerCall::default(),
            started: Some(1_000),
            state: Some(Arc::new(Job {
                id: id.into(),
                label: Some("worker task".into()),
                worker: Some("w".into()),
                model: None,
                effort: None,
                effort_default: false,
                directory: PathBuf::new(),
                dir: PathBuf::new(),
                state: BridgeState::Running,
                session: None,
                reply: None,
                review: None,
                owner_gone: false,
                takes_messages: false,
                started_ms: 1_000,
                running_ms: Some(1_000),
                finished_ms: None,
                last_event_ms: None,
                last_tool: None,
                in_flight: None,
                waiting: None,
                owner: Some(1),
                child_pid: None,
                saved_ms: 1_000,
                log: PathBuf::new(),
            })),
        }
    }

    fn assert_all_four_paths_guard(mut st: AppState, target: u64, keep: u64, expected_fragment: &str, label: &str) {
        // 1. Closing the native tab asks first and says truthfully what ends.
        st.ask_close_tab(target);
        match st.dialog.take() {
            Some(Dialog::Confirm { text, then: Pending::CloseTab(t), .. }) => {
                assert_eq!(t, target, "{label}: single close targets the native tab");
                assert!(text.contains(expected_fragment), "{label}: single close text={text:?}");
                assert!(!text.contains("OpenCode"), "{label}: must not mention OpenCode: {text:?}");
                assert!(!text.contains("keeps running"), "{label}: must not claim it keeps running: {text:?}");
            }
            _ => panic!("{label}: expected CloseTab confirmation"),
        }
        assert!(st.tabs.get(target).is_some(), "{label}: tab stays open while confirming");

        // 2. Close others from another tab asks first and names what ends.
        st.tab_menu_chosen(Instant::now(), keep, crate::tabcontrols::CLOSE_OTHERS);
        match st.dialog.take() {
            Some(Dialog::Confirm { text, then: Pending::CloseOtherTabs(t), .. }) => {
                assert_eq!(t, keep, "{label}: close others keeps the right tab");
                assert!(text.contains(expected_fragment), "{label}: close others text={text:?}");
                assert!(!text.contains("OpenCode"), "{label}: close others must not mention OpenCode: {text:?}");
            }
            _ => panic!("{label}: expected CloseOtherTabs confirmation"),
        }

        // 3. Closing the window asks first and says truthfully what ends.
        assert!(!st.ask_quit(), "{label}: ask_quit must confirm first");
        match st.dialog.take() {
            Some(Dialog::Confirm { text, then: Pending::Quit, .. }) => {
                assert!(text.contains(expected_fragment), "{label}: quit text={text:?}");
                assert!(!text.contains("OpenCode"), "{label}: quit must not mention OpenCode: {text:?}");
            }
            _ => panic!("{label}: expected Quit confirmation"),
        }

        // 4. Restarting for an update blocks with a truthful message.
        let why = st.switch_restart_allowed().expect_err(&format!("{label}: update restart must be blocked"));
        assert!(why.contains(expected_fragment), "{label}: restart text={why:?}");
        assert!(!why.contains("OpenCode"), "{label}: restart must not mention OpenCode: {why:?}");

        // 5. Confirming close removes the tab and unblocks update restart once no work remains.
        st.close_tab_now(target);
        assert!(st.tabs.get(target).is_none(), "{label}: confirmed close removes tab");
        assert!(
            st.switch_restart_allowed().is_ok(),
            "{label}: update restart should succeed once the only running tab is closed"
        );
    }

    #[test]
    fn native_close_close_others_quit_and_restart_guard_every_kind_of_live_work() {
        // Running turn
        {
            let mut st = AppState::new(Source::Demo, None, Default::default());
            let (keep, _) = open_native_with_status(&mut st, "idle", base_status());
            let (target, _) =
                open_native_with_status(&mut st, "turn", Status { run: RunState::Running, ..base_status() });
            assert_all_four_paths_guard(st, target, keep, "running turn", "running turn");
        }
        // Running subagent
        {
            let mut st = AppState::new(Source::Demo, None, Default::default());
            let (keep, _) = open_native_with_status(&mut st, "idle", base_status());
            let mut status = base_status();
            status.panels.children =
                Arc::new(vec![Child { id: "c1".into(), state: ChildState::Running, ..Default::default() }]);
            let (target, _) = open_native_with_status(&mut st, "subagent", status);
            assert_all_four_paths_guard(st, target, keep, "running subagents", "subagent");
        }
        // Background shell
        {
            let mut st = AppState::new(Source::Demo, None, Default::default());
            let (keep, _) = open_native_with_status(&mut st, "idle", base_status());
            let mut status = base_status();
            status.panels.shells = vec![Shell {
                id: "sh_1".into(),
                state: ChildState::Running,
                ended: None,
                script: false,
                is_call: false,
                title: "cargo test".into(),
                started: Some(1_000),
            }];
            let (target, _) = open_native_with_status(&mut st, "shell", status);
            assert_all_four_paths_guard(st, target, keep, "background shells", "background shell");
        }
        // Background MCP call
        {
            let mut st = AppState::new(Source::Demo, None, Default::default());
            let (keep, _) = open_native_with_status(&mut st, "idle", base_status());
            let mut status = base_status();
            status.panels.shells = vec![Shell {
                id: "call_1".into(),
                state: ChildState::Running,
                ended: None,
                script: false,
                is_call: true,
                title: "mcp call".into(),
                started: Some(1_000),
            }];
            let (target, _) = open_native_with_status(&mut st, "mcp", status);
            assert_all_four_paths_guard(st, target, keep, "MCP or worker calls", "mcp call");
        }
        // Live worker job
        {
            let mut st = AppState::new(Source::Demo, None, Default::default());
            let (keep, _) = open_native_with_status(&mut st, "idle", base_status());
            let port = TestPort::default();
            port.push(base_status());
            let mut pane = OpenCodePane::new(Box::new(port), PathBuf::from("/repo"), String::new());
            pane.set_native();
            pane.set_workers_for_test(vec![live_worker("job_1")]);
            let new = NewTab { label: "worker".into(), color: [0; 3], session: None, account: None };
            let target = st.tabs.open(new, Term::empty(st.grid));
            let tab = st.tabs.get_mut(target).unwrap();
            tab.opencode_chat = Some(Box::new(pane));
            tab.native = Some(NativeTab {
                scheduled: None,
                session: format!("ses_{target}"),
                endpoint: "gw".into(),
                model: "test-model".into(),
                effort: None,
                mode: crate::native_chat_tab::NativeMode::Ask,
                network: false,
            });
            st.native_lives.insert(target, crate::native_chat_tab::Live::default());
            assert_all_four_paths_guard(st, target, keep, "worker jobs", "worker job");
        }
        // Running goal (via live meter)
        {
            let mut st = AppState::new(Source::Demo, None, Default::default());
            let (keep, _) = open_native_with_status(&mut st, "idle", base_status());
            let (target, _) = open_native_with_status(&mut st, "goal", base_status());
            let cfg = claude_switch_agent::Config::new(
                claude_switch_agent::Format::Anthropic,
                "http://gw.invalid",
                claude_switch_agent::Secret::new(String::new()),
                "test-model",
            );
            *st.native_lives.get(&target).unwrap().meter.goal.lock().unwrap() =
                Some(Goal::start("Ship the fix", 5, cfg));
            assert_all_four_paths_guard(st, target, keep, "running goal", "running goal");
        }
    }

    #[test]
    fn idle_native_tab_closes_freely_and_draft_warning_uses_native_wording() {
        let mut st = AppState::new(Source::Demo, None, Default::default());
        let (idle, _) = open_native_with_status(&mut st, "idle", base_status());
        assert!(st.switch_restart_allowed().is_ok());
        assert!(st.ask_quit());
        st.ask_close_tab(idle);
        assert!(st.dialog.is_none(), "idle native tab closes without confirmation");
        assert!(st.tabs.get(idle).is_none());

        // Native tab with an unsent prompt uses native wording (never OpenCode or keeps running).
        let port = TestPort::default();
        let mut held_status = base_status();
        held_status.outgoing =
            vec![Outgoing { id: "m1".into(), text: PromptText::from("hold this"), state: SendState::Held }];
        port.push(held_status);
        let attach = Attach {
            folder: PathBuf::from("/repo"),
            session: Some("ses_unsent".into()),
            planned_session: None,
            project: None,
            unsent: vec![Unsent::new("m1", "hold this")],
        };
        let mut pane = OpenCodePane::with_attach(Box::new(port), attach, DraftText::from("draft text"));
        pane.set_native();
        let new = NewTab { label: "draft".into(), color: [0; 3], session: None, account: None };
        let id = st.tabs.open(new, Term::empty(st.grid));
        let tab = st.tabs.get_mut(id).unwrap();
        tab.opencode_chat = Some(Box::new(pane));
        tab.native = Some(NativeTab {
            scheduled: None,
            session: "ses_unsent".into(),
            endpoint: "gw".into(),
            model: "m".into(),
            effort: None,
            mode: crate::native_chat_tab::NativeMode::Ask,
            network: false,
        });
        st.native_lives.insert(id, crate::native_chat_tab::Live::default());
        st.ask_close_tab(id);
        match st.dialog.take() {
            Some(Dialog::Confirm { text, then: Pending::CloseTab(t), .. }) => {
                assert_eq!(t, id);
                assert!(!text.contains("OpenCode"), "{text}");
                assert!(!text.contains("keeps running"), "{text}");
                assert!(text.contains("not been sent") && text.contains("unsent draft"), "{text}");
            }
            _ => panic!("expected CloseTab confirmation"),
        }
        let why = st.switch_restart_allowed().unwrap_err();
        assert!(!why.contains("OpenCode") && !why.contains("Review unfinished work"), "{why}");
    }
}
