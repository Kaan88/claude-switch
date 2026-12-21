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
}

/// Snapshot of everything Clear would stop or discard at the moment the confirmation dialog
/// opened, rechecked on confirm so newly arrived work, attachments, or answers are never lost
/// silently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClearSnapshot {
    pub work: super::work::NativeWork,
    pub has_session: bool,
    pub has_outgoing: bool,
    pub has_staged_undo: bool,
    pub has_draft: bool,
    pub has_pending_pictures: bool,
    pub has_unfinished_answers: bool,
    pub draft_fingerprint: (usize, usize, usize),
    pub outgoing_count: usize,
}

impl ClearSnapshot {
    fn anything_to_warn(&self) -> bool {
        self.work.any()
            || self.has_session
            || self.has_outgoing
            || self.has_staged_undo
            || self.has_draft
            || self.has_pending_pictures
            || self.has_unfinished_answers
    }
}

impl AppState {
    fn native_clear_snapshot(&self, tab: &crate::tabs::Tab, from_editor: bool) -> ClearSnapshot {
        let work = self.native_work(tab);
        let pane = tab.opencode_chat.as_ref();
        let status = pane.and_then(|p| p.attention_status());
        let has_session = status.is_some_and(|s| s.session.is_some());
        let outgoing_count = status.map_or(0, |s| s.outgoing.len()) + pane.map_or(0, |p| p.unsent_count());
        let has_outgoing = outgoing_count > 0;
        let has_staged_undo = status.is_some_and(|s| s.revert.is_some());
        let has_pending_pictures = pane.is_some_and(|p| p.unsaved_pictures());
        let has_draft = pane.is_some_and(|p| p.has_clear_residual_draft(from_editor));
        let has_unfinished_answers = tab.parked_answers.as_ref().is_some_and(|a| a.has_drafts())
            || pane.and_then(|p| p.answers()).is_some_and(|a| a.has_drafts());
        let draft_fingerprint = pane.map_or((0, 0, 0), |p| p.clear_draft_fingerprint());
        ClearSnapshot {
            work,
            has_session,
            has_outgoing,
            has_staged_undo,
            has_draft,
            has_pending_pictures,
            has_unfinished_answers,
            draft_fingerprint,
            outgoing_count,
        }
    }
}

impl AppState {
    /// Starts Clear on a native tab: asks before stopping running work or discarding an active
    /// conversation, unsent messages, draft, attachments, pending pictures, unfinished answers,
    /// or staged undo so nothing is lost silently.
    pub(crate) fn ask_native_clear(&mut self, id: u64, from_editor: bool) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(native) = tab.native.as_ref() else { return };
        let session = native.session.clone();
        let snap = self.native_clear_snapshot(tab, from_editor);

        if !snap.anything_to_warn() {
            if from_editor && let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
                pane.clear_editor_command_text("clear");
                pane.clear_editor_command_text("new");
                pane.clear_editor_command_text("reset");
            }
            self.toast("Already in a fresh conversation.".into(), Instant::now());
            return;
        }

        let mut parts = Vec::new();
        if snap.work.any() {
            parts.push(snap.work.clear_warning());
        } else {
            parts.push("This starts a fresh conversation with empty context.".into());
        }
        let mut lost = Vec::new();
        if snap.has_outgoing {
            lost.push("unsent messages");
        }
        if snap.has_draft {
            lost.push(if from_editor { "your attachments or draft" } else { "your draft and attachments" });
        }
        if snap.has_pending_pictures {
            lost.push("pictures still loading");
        }
        if snap.has_unfinished_answers {
            lost.push("unfinished answers");
        }
        if snap.has_staged_undo {
            lost.push("your staged undo");
        }
        if !lost.is_empty() {
            parts.push(format!("Clearing discards {} in this tab.", super::work::join_plain(&lost)));
        }
        if snap.has_session {
            parts.push("The earlier conversation stays in Sessions.".into());
        }
        let (title, ok) = if snap.work.any() {
            ("Stop work and clear this conversation?", "Stop and clear")
        } else {
            ("Clear this conversation?", "Clear")
        };
        self.dialog = Some(Dialog::Confirm {
            title: title.into(),
            text: parts.join(" "),
            ok: ok.into(),
            then: Pending::NativeClear { tab: id, session, from_editor, snapshot: snap },
        });
    }

    /// Starts a fresh native session in tab `id` after the user confirmed Clear. Rechecks whether
    /// work, draft, attachments, pending pictures, or unfinished answers changed while the dialog
    /// was open, and re-warns instead of silently discarding newly arrived state.
    pub(crate) fn confirm_native_clear(
        &mut self,
        id: u64,
        expected_session: &str,
        from_editor: bool,
        warned: &ClearSnapshot,
    ) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(old) = tab.native.clone() else { return };
        if old.session != expected_session {
            self.toast("The session changed. Run Clear again in this tab.".into(), Instant::now());
            return;
        }
        let current = self.native_clear_snapshot(tab, from_editor);
        if current != *warned {
            self.ask_native_clear(id, from_editor);
            self.toast(
                "Work or draft changed while the dialog was open — please confirm again.".into(),
                Instant::now(),
            );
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
