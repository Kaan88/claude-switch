//! Native composer bar actions: permission mode switching, Clear (fresh conversation with work
//! protection), pinned slash commands, composer preferences sync, and opening the handover dialog.

use std::path::Path;
use std::time::Instant;

use claude_switch_core::config::{NativeRule, NativeRuleKind};

use super::NativeTab;
use crate::dialogs::{Dialog, Pending};
use crate::state::AppState;
use crate::tabs::Tab;
use crate::view::opencode::{NativeComposerPrefs, NativeMode};

impl AppState {
    pub(crate) fn native_all_tools_in(&self, folder: &Path) -> bool {
        self.config
            .native_agent
            .rules
            .iter()
            .any(|r| r.kind == NativeRuleKind::AllTools && r.pattern == "*" && r.holds_in(folder))
    }

    pub(crate) fn native_mode(&self, tab: &Tab) -> NativeMode {
        let Some(native) = tab.native.as_ref() else {
            return NativeMode::Ask;
        };
        if native.auto && claude_switch_agent::sandbox::available().is_ok() {
            return NativeMode::Auto;
        }
        if tab.folder.as_deref().is_some_and(|f| self.native_all_tools_in(f)) {
            return NativeMode::AllTools;
        }
        if native.edits {
            return NativeMode::Edits;
        }
        NativeMode::Ask
    }

    pub(crate) fn native_composer_prefs(&self, tab: &Tab) -> NativeComposerPrefs {
        NativeComposerPrefs {
            chips: crate::view::chat::composer::chips_of(&self.config.chat),
            own_commands: self.config.chat.commands.clone(),
            pins: self.win_file.chat_pins.clone(),
            mode: self.native_mode(tab),
            auto_available: claude_switch_agent::sandbox::available().is_ok(),
            prompt_suggestions: self.config.chat.prompt_suggestions,
        }
    }

    pub(crate) fn set_native_prompt_suggestions(&self, on: bool) {
        for live in self.native_lives.values() {
            live.meter.prompt_suggestions.store(on, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub(crate) fn set_native_mode(&mut self, id: u64, mode: NativeMode) {
        let Some(folder) = self.tabs.get(id).and_then(|t| t.folder.clone()) else { return };
        if mode == NativeMode::Auto
            && let Err(why) = claude_switch_agent::sandbox::available()
        {
            self.warn("Auto mode is unavailable", why);
            return;
        }
        let mut config_changed = false;
        let rules = &mut self.config.native_agent.rules;
        let had_all = rules.iter().any(|r| r.kind == NativeRuleKind::AllTools && r.holds_in(&folder));
        if mode == NativeMode::AllTools {
            if !had_all && let Some(path) = folder.to_str() {
                rules.push(NativeRule {
                    folder: Some(path.into()),
                    kind: NativeRuleKind::AllTools,
                    pattern: "*".into(),
                });
                config_changed = true;
            }
        } else if had_all {
            rules.retain(|r| r.kind != NativeRuleKind::AllTools || !r.holds_in(&folder));
            config_changed = true;
        }
        if let Some(native) = self.tabs.get_mut(id).and_then(|t| t.native.as_mut()) {
            match mode {
                NativeMode::Ask => {
                    native.edits = false;
                    native.auto = false;
                }
                NativeMode::Edits => {
                    native.edits = true;
                    native.auto = false;
                }
                NativeMode::AllTools => {
                    native.edits = false;
                    native.auto = false;
                }
                NativeMode::Auto => {
                    native.edits = false;
                    native.auto = true;
                }
            }
        }
        if config_changed {
            self.save_config();
        }
        self.sync_native_rules();
        self.autosave_soon(Instant::now());
    }

    pub(crate) fn toggle_native_pin(&mut self, tab_id: u64, name: String) {
        let pins = &mut self.win_file.chat_pins;
        if let Some(at) = pins.iter().position(|p| p.eq_ignore_ascii_case(&name)) {
            pins.remove(at);
        } else if pins.len() < 128 {
            pins.push(name);
        } else {
            if let Some(pane) = self.tabs.get_mut(tab_id).and_then(|t| t.opencode_chat.as_mut()) {
                pane.draft_notice("Too many pinned commands. Unpin one first.");
            }
            return;
        }
        self.save_window();
    }

    /// Starts Clear on a native tab: asks before stopping running work or discarding an active
    /// conversation, unsent messages, draft, or staged undo so nothing is lost silently.
    pub(crate) fn ask_native_clear(&mut self, id: u64, from_editor: bool) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(native) = tab.native.as_ref() else { return };
        let work = self.native_work(tab);
        let pane = tab.opencode_chat.as_ref();
        let status = pane.and_then(|p| p.attention_status());
        let has_session = status.is_some_and(|s| s.session.is_some());
        let has_outgoing = status.is_some_and(|s| !s.outgoing.is_empty()) || pane.is_some_and(|p| p.unsent_count() > 0);
        let has_staged_undo = status.is_some_and(|s| s.revert.is_some());
        let has_draft = !from_editor && pane.and_then(|p| p.draft()).is_some_and(|d| d.has_content());

        if !work.any() && !has_session && !has_outgoing && !has_staged_undo && !has_draft {
            if from_editor
                && let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut())
            {
                pane.clear_editor_command_text("clear");
                pane.clear_editor_command_text("new");
                pane.clear_editor_command_text("reset");
            }
            self.toast("Already in a fresh conversation.".into(), Instant::now());
            return;
        }

        let mut parts = Vec::new();
        if work.any() {
            parts.push(work.clear_warning());
        } else {
            parts.push("This starts a fresh conversation with empty context.".into());
        }
        let mut lost = Vec::new();
        if has_outgoing {
            lost.push("unsent messages");
        }
        if has_draft {
            lost.push("your draft");
        }
        if has_staged_undo {
            lost.push("your staged undo");
        }
        if !lost.is_empty() {
            parts.push(format!("Clearing discards {} in this tab.", super::work::join_plain(&lost)));
        }
        if has_session {
            parts.push("The earlier conversation stays in Sessions.".into());
        }
        let (title, ok) = if work.any() {
            ("Stop work and clear this conversation?", "Stop and clear")
        } else {
            ("Clear this conversation?", "Clear")
        };
        self.dialog = Some(Dialog::Confirm {
            title: title.into(),
            text: parts.join(" "),
            ok: ok.into(),
            then: Pending::NativeClear { tab: id, session: native.session.clone() },
        });
    }

    /// Starts a fresh native session in tab `id` after the user confirmed Clear.
    pub(crate) fn confirm_native_clear(&mut self, id: u64, expected_session: &str) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(old) = tab.native.clone() else { return };
        if old.session != expected_session {
            self.toast("The session changed. Run Clear again in this tab.".into(), Instant::now());
            return;
        }
        let Some(folder) = tab.folder.clone() else { return };
        if let Err(why) = self.flush_native_history(id) {
            self.error("Could not save pending results before clearing", why);
            return;
        }
        let fresh = NativeTab { scheduled: None, session: crate::opencode_chat::new_session_id(), ..old };
        let (pane, live) = match self.native_pane(&folder, &fresh, None, Vec::new(), false, None, None) {
            Ok(parts) => parts,
            Err(why) => {
                self.error("Could not start a fresh conversation", why);
                return;
            }
        };
        if let Some(session) = self.native_session(id) {
            session.stop();
        }
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.opencode_chat = Some(pane);
            tab.native = Some(fresh);
            tab.attention = crate::attention::TabAttention::default();
        }
        self.native_lives.insert(id, live);
        self.autosave_soon(Instant::now());
    }

    /// Opens the existing Handover dialog (`Dialog::Compact`) for native tab `id`.
    pub(crate) fn open_native_handover_dialog(&mut self, id: u64) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(native) = tab.native.clone() else { return };
        let Some(folder) = tab.folder.clone() else { return };
        let title = tab.opencode_chat.as_ref().and_then(|p| p.title()).map(str::to_owned);
        let session = match &self.source {
            crate::source::Source::Real(roots) => {
                let file = claude_switch_core::config::native_history(roots, &folder, &native.session);
                match claude_switch_core::sessions::read_transcript(&file) {
                    Some(session) => session,
                    None => {
                        self.warn("Nothing to hand over yet", "Send a message in this conversation first.".into());
                        return;
                    }
                }
            }
            crate::source::Source::Demo => claude_switch_core::Session {
                id: native.session.clone(),
                title: title.unwrap_or_else(|| "Native session".into()),
                last_prompt: String::new(),
                grouping: Default::default(),
                turn_ended: true,
                transcript_ms: 0,
                cwd: folder.clone(),
                branch: None,
                last_active_ms: 0,
                bytes: 0,
                last_app: claude_switch_core::App::Cli,
                desktop_id: None,
                desktop_account: None,
                archived: false,
                worker: false,
                file: folder.join(format!("{}.jsonl", native.session)),
                owner_uuid: None,
            },
        };
        self.ask_compact_for_native_tab(session, id);
    }
}
