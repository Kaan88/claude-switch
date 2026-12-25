//! A native tab's permission mode: one per tab, in its menu and its saved row, and inherited by its
//! subagents (they share its rules), its worktree tabs and its forks.

use std::path::{Path, PathBuf};
use std::time::Instant;

use mdshared_ui::menu::Item;
use serde_json::json;

use super::{NATIVE_ASK, NATIVE_EDITS, NATIVE_NOTE_OPEN_1, NATIVE_NOTE_OPEN_2, NATIVE_OPEN, NativeTab, RulesFrom};
use crate::state::AppState;

/// Any `match` on it is meant to be whole: a mode in which a model reviews commands comes later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeMode {
    /// Read local files and edit only the shared plan.
    Plan,
    /// Every change, command and request asks first, unless a saved rule covers it.
    Ask,
    /// Ask, with Write and Edit unasked inside the tab's folder (decision E3).
    Edits,
    /// Everything runs unasked, without a sandbox; file tools still ask for `.env` files and
    /// private folders.
    Open,
    /// Auto mode (decision E11): commands run unasked in the sandbox.
    Sandbox,
}

impl NativeMode {
    /// What a new tab starts in, and one saved before there were modes.
    pub const NEW_TAB: NativeMode = NativeMode::Open;

    /// The name in the tab's saved row.
    pub fn name(self) -> &'static str {
        match self {
            NativeMode::Plan => "plan",
            NativeMode::Ask => "ask",
            NativeMode::Edits => "edits",
            NativeMode::Open => "open",
            NativeMode::Sandbox => "sandbox",
        }
    }

    /// A name this Switch does not know, as a newer one may write, asks.
    pub fn from_name(name: &str) -> NativeMode {
        match name {
            "plan" => NativeMode::Plan,
            "edits" => NativeMode::Edits,
            "open" => NativeMode::Open,
            "sandbox" => NativeMode::Sandbox,
            _ => NativeMode::Ask,
        }
    }

    /// The mode a saved name opens in. Windows requires a fresh choice of the sandbox in each run,
    /// even for one saved by a different installation that supported it.
    pub fn saved(name: &str) -> NativeMode {
        match NativeMode::from_name(name) {
            NativeMode::Sandbox if cfg!(windows) => NativeMode::Ask,
            mode => mode,
        }
    }

    /// The mode in another folder: what was allowed for one folder only does not go along.
    pub fn in_another_folder(self) -> NativeMode {
        match self {
            NativeMode::Edits | NativeMode::Sandbox => NativeMode::Ask,
            NativeMode::Plan | NativeMode::Ask | NativeMode::Open => self,
        }
    }
}

pub(crate) const OPEN_NOTICE_TITLE: &str = "Native agent tabs now run without asking";
pub(crate) const OPEN_NOTICE: &str = "Your native tabs switched to the new Open mode. Commands, file changes, web \
requests and MCP tools run at once, in any folder and without a sandbox. That includes deletes and force pushes. \
Only file tools still ask, for .env files and credential folders. To be asked again, open a tab's ⋯ menu and pick Ask.";

impl AppState {
    /// Moves a native tab to `mode`: the running turn and its subagents follow at once, and cards
    /// the mode allows settle themselves. Sandbox comes on once its check on a worker is through.
    pub(crate) fn set_native_mode(&mut self, id: u64, mode: NativeMode) {
        let Some(now) = self.tabs.get(id).and_then(|t| t.native.as_ref()).map(|n| n.mode) else { return };
        if mode == NativeMode::Sandbox {
            if now != mode && self.can_leave_native_mode(id, now) {
                self.check_native_sandbox(id);
            }
            return;
        }
        if self.native_page.auto_check.as_ref().is_some_and(|(req, _)| req.tab_id == Some(id)) {
            self.native_page.auto_check_generation = self.native_page.auto_check_generation.wrapping_add(1);
            self.native_page.auto_check = None;
        }
        self.put_native_mode(id, mode);
    }

    fn can_leave_native_mode(&mut self, id: u64, current: NativeMode) -> bool {
        if current == NativeMode::Plan && self.has_native_plan_draft(id) {
            self.toast(
                "Save or discard the unsaved plan and send or clear draft feedback before changing mode.".into(),
                Instant::now(),
            );
            return false;
        }
        true
    }

    /// Sets the mode as it is, a sandbox's check being done.
    pub(crate) fn put_native_mode(&mut self, id: u64, mode: NativeMode) {
        let Some(current) = self.tabs.get(id).and_then(|t| t.native.as_ref()).map(|n| n.mode) else { return };
        // A draft can appear while the sandbox check is running.
        if current == mode || !self.can_leave_native_mode(id, current) {
            return;
        }
        if (current == NativeMode::Plan || mode == NativeMode::Plan)
            && (self.native_goal_active(id) || !self.native_session(id).is_some_and(|s| s.can_change_plan_mode()))
        {
            self.toast("Finish or stop active work and save the plan before changing mode.".into(), Instant::now());
            return;
        }
        let Some(native) = self.tabs.get_mut(id).and_then(|t| t.native.as_mut()) else { return };
        native.mode = mode;
        native.network = false;
        self.sync_native_rules(RulesFrom::Tab(id));
        self.remember_native_modes();
        self.autosave_soon(Instant::now());
    }

    /// Only an explicit press on the displayed revision can start execution.
    pub(crate) fn accept_native_plan(&mut self, id: u64, revision: u64, mode: NativeMode) {
        if !matches!(mode, NativeMode::Ask | NativeMode::Edits) {
            return;
        }
        let Some(session) = self.native_session(id) else { return };
        if session.review_plan(revision).is_none() {
            self.toast("The plan changed or is still saving. Review it again.".into(), Instant::now());
            return;
        };
        self.set_native_mode(id, mode);
        if self.tabs.get(id).and_then(|t| t.native.as_ref()).is_none_or(|n| n.mode != mode)
            || session.rules().read().unwrap().plan
        {
            return;
        }
        if !session.start_reviewed_plan(revision, mode.name()) {
            self.set_native_mode(id, NativeMode::Plan);
            self.toast("Could not start the plan. Check the chat and try again.".into(), Instant::now());
        }
    }

    /// Keeps the mode of every open native tab with its session, for when it is opened again
    /// without its tab's row. Written with the marks soon after.
    pub(crate) fn remember_native_modes(&mut self) {
        for tab in &self.tabs.list {
            let (Some(native), Some(folder)) = (&tab.native, tab.folder.as_ref().and_then(|f| f.to_str())) else {
                continue;
            };
            let mode = json!({
                "mode": native.mode.name(), "network": native.network,
                "folder": folder, "folderId": tab.native_folder_id,
            });
            if self.marks.native_mode(&native.session) != Some(&mode)
                && self.marks.set_native_mode(&native.session, mode)
                && !self.marks_read_only
            {
                self.marks_flush_at.get_or_insert_with(Instant::now);
            }
        }
    }

    /// The mode kept with a session, and the folder it was chosen for.
    pub(super) fn remembered_native_mode(&self, session: &str) -> Option<Remembered> {
        let saved = self.marks.native_mode(session)?;
        let mode = NativeMode::saved(saved["mode"].as_str()?);
        Some(Remembered {
            mode,
            network: mode == NativeMode::Sandbox && saved["network"] == true,
            folder: saved["folder"].as_str().map(PathBuf::from),
            folder_id: saved["folderId"].as_str().map(str::to_owned),
        })
    }

    /// The mode and network a native session goes on with in a new session in `folder`: its tab's,
    /// else the one kept with it.
    pub(super) fn native_mode_from(&self, session: &str, folder: &Path) -> Option<(NativeMode, bool)> {
        let kept = match self.native_tab_of(session) {
            Some(tab) => {
                let native = tab.native.as_ref()?;
                Remembered {
                    mode: native.mode,
                    network: native.network,
                    folder: tab.folder.clone(),
                    folder_id: tab.native_folder_id.clone(),
                }
            }
            None => self.remembered_native_mode(session)?,
        };
        let same = kept.folder.as_deref() == Some(folder)
            && (self.source.is_demo() || kept.folder_id == claude_switch_core::config::permission_folder_key(folder));
        Some(if same { (kept.mode, kept.network) } else { (kept.mode.in_another_folder(), false) })
    }

    /// The mode a saved session opens in, with whether it is known: its tab's row says it, else
    /// what was kept with the session, else it is Open and the window says what that means.
    pub(super) fn opening_mode(
        &self,
        session: &str,
        template: Option<&NativeTab>,
        entry: Option<&crate::resume_tabs::Entry>,
    ) -> Opening {
        if entry.is_some()
            && let Some(kept) = self.remembered_native_mode(session)
            && kept.mode == NativeMode::Plan
        {
            return Opening { mode: NativeMode::Plan, network: false, known: true, kept: Some(kept) };
        }
        let row = entry.is_none_or(|e| !e.native_upgraded);
        if let Some(n) = template.or_else(|| entry?.native.as_ref()).filter(|_| row) {
            return Opening { mode: n.mode, network: n.network, known: true, kept: None };
        }
        match self.remembered_native_mode(session) {
            Some(kept) => Opening { mode: kept.mode, network: kept.network, known: true, kept: Some(kept) },
            None => Opening { mode: NativeMode::NEW_TAB, network: false, known: false, kept: None },
        }
    }

    /// A session of unknown mode opened in Open: the window is to say so, unless it has.
    pub(super) fn owe_open_notice(&mut self) {
        if self.config.native_agent.open_notice.is_none() {
            self.config.native_agent.open_notice = Some(true);
            self.save_config();
        }
    }

    /// Says that saved tabs went over to Open, when no other message is up. Another message may
    /// take its place, or Switch may quit: it comes back until the user closes it.
    pub(crate) fn say_open_mode(&mut self) {
        if self.config.native_agent.open_notice == Some(true) && self.info.is_none() {
            self.note(OPEN_NOTICE_TITLE, OPEN_NOTICE.into());
        }
    }

    /// The user closes the message on show.
    pub(crate) fn close_info(&mut self) {
        if self.info.as_ref().is_some_and(|bar| bar.title() == OPEN_NOTICE_TITLE) {
            self.config.native_agent.open_notice = Some(false);
            self.save_config();
        }
        self.info = None;
    }
}

pub(super) struct Remembered {
    pub mode: NativeMode,
    pub network: bool,
    pub folder: Option<PathBuf>,
    pub folder_id: Option<String>,
}

pub(super) struct Opening {
    pub mode: NativeMode,
    pub network: bool,
    pub known: bool,
    /// Where the mode comes from what was kept with the session.
    pub kept: Option<Remembered>,
}

/// The modes' rows in a tab's menu; Sandbox's own follow them.
pub(super) fn rows(mode: Option<NativeMode>) -> Vec<Item<u32>> {
    let row = |id, label: &str, of| Item::new(id, label).enabled(mode.is_some()).checked(mode == Some(of));
    let mut items = vec![
        row(NATIVE_ASK, "Ask: changes and commands ask first", NativeMode::Ask).sep(),
        row(super::NATIVE_PLAN, "Plan: read files and prepare a plan", NativeMode::Plan),
        row(NATIVE_EDITS, "Edits: file edits in this folder run without asking", NativeMode::Edits),
        row(NATIVE_OPEN, "Open: everything runs without asking", NativeMode::Open),
    ];
    if mode == Some(NativeMode::Open) {
        items.extend([
            Item::new(NATIVE_NOTE_OPEN_1, "Deletes and force pushes too, without a sandbox.").enabled(false),
            Item::new(NATIVE_NOTE_OPEN_2, "File tools still ask for .env files and credential folders.").enabled(false),
        ]);
    }
    items
}
