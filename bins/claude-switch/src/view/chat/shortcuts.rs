use crate::text_hint::TextHint;
use std::time::Instant;

use mdshared_ui::host::Cx;
use mdshared_ui::keys::KeyName;
use mdshared_ui::menu::{Item, Menu};

use super::{Chat, Control, commands};
use crate::dialogs::{Dialog, Pending};
use crate::state::{AppState, MenuKind, Msg, Target};
use crate::tabs::Tab;

/// The editor menu's Undo and Redo ids; Cut, Copy, Paste and Select all are 0 to 3.
pub(super) const UNDO: u32 = 4;
pub(super) const REDO: u32 = 5;
/// The editor menu's entry for the goal Switch keeps (`goal`).
const GOAL: u32 = 6;
/// "Paste as plain text" (rich paste off for one paste).
const PASTE_PLAIN: u32 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MenuMode {
    Editor,
    Attach,
    Model,
    Effort,
    /// The goal chip's menu.
    Goal,
}

impl AppState {
    pub(super) fn chat_attach_menu(&mut self) {
        let Some(tab) = self.tabs.shown() else { return };
        let Some(anchor) = self.hits.iter().find_map(|(r, t)| (*t == Target::Chat(Control::Attach)).then_some(*r))
        else {
            return;
        };
        let items = vec![Item::new(0, "Choose files…"), Item::new(1, "Paste picture")];
        self.menu = Some((MenuKind::Chat(tab.id, MenuMode::Attach), Menu::new(items, 0.0, 0.0, false).around(anchor)));
    }

    pub fn chat_editor_menu(&mut self, x: f32, y: f32) {
        self.mouse = (x, y);
        self.clear_session_text_focus();
        let Some(tab) = self.tabs.shown_mut() else { return };
        let Some(pane) = &mut tab.pane else { return };
        let chat = &mut pane.chat;
        if !chat.enabled {
            return;
        }
        chat.drawer_focus = false;
        chat.editor_drag = false;
        chat.editor_words = None;
        let (fx, fy) = chat.editor_point(x, y);
        let at = chat.editor.hit(fx, fy);
        if !chat.editor.selection().contains(&at) && chat.editor.selection().end != at {
            chat.editor.point(fx, fy, false);
        }
        let selected = !chat.editor.selection().is_empty();
        let editable = !chat.editor_locked();
        // As in Windows text boxes: Undo and Redo first, then the clipboard.
        let items = vec![
            Item::new(UNDO, "Undo").hint("Ctrl+Z").enabled(editable && chat.editor.history.can_undo()),
            Item::new(REDO, "Redo").hint("Ctrl+Y").enabled(editable && chat.editor.history.can_redo()).sep(),
            Item::new(0, "Cut").enabled(selected && editable),
            Item::new(1, "Copy").enabled(selected),
            Item::new(2, "Paste").hint("Ctrl+V").enabled(editable),
            Item::new(PASTE_PLAIN, "Paste as plain text").hint("Ctrl+Shift+V").enabled(editable),
            Item::new(3, "Select all").enabled(!chat.editor.text.is_empty()).sep(),
            Item::new(GOAL, if tab.goal.is_some() { "Edit goal…" } else { "Set goal…" }).sep(),
        ];
        self.menu = Some((MenuKind::Chat(tab.id, MenuMode::Editor), Menu::new(items, x, y, false)));
    }

    pub(super) fn chat_choice_menu(&mut self, control: Control) {
        let Some(tab) = self.tabs.shown() else { return };
        let choices = if control == Control::Model { &commands::MODELS[..] } else { &commands::EFFORT[..] };
        let mode = if control == Control::Model { MenuMode::Model } else { MenuMode::Effort };
        let mut items: Vec<_> = choices.iter().enumerate().map(|(i, label)| Item::new(i as u32, *label)).collect();
        // JSON mode has no CLI menu to open.
        let stream = tab.stream.is_some();
        if mode == MenuMode::Model {
            items.push(Item::new(choices.len() as u32, "Open the CLI’s own /model menu…").enabled(!stream).sep());
        } else {
            // Claude Code's own session switch, checked as its screen (a JSON tab: `get_settings`)
            // last said. A JSON tab offers it only while Claude Code says it can be turned on, as
            // its schema asks of hosts (DESIGN.md, "Ultracode").
            let on = tab.pane.as_ref().is_some_and(|p| p.chat.ultracode_on());
            let available = tab.stream.as_ref().map_or(Some(true), |st| st.session.ultracode_available);
            let hint = match available {
                Some(true) => "dynamic workflows on every task",
                Some(false) => "not available in this session",
                None => "not known yet",
            };
            let enabled = available == Some(true) || on;
            items.push(Item::new(choices.len() as u32, "Ultracode").text_hint(hint).checked(on).enabled(enabled).sep());
        }
        let Some(anchor) = self.hits.iter().find_map(|(r, t)| (*t == Target::Chat(control)).then_some(*r)) else {
            return;
        };
        self.menu = Some((MenuKind::Chat(tab.id, mode), Menu::new(items, 0.0, 0.0, false).around(anchor)));
    }

    pub fn chat_menu_chosen(&mut self, cx: &mut Cx<'_, Msg>, id: u64, mode: MenuMode, index: u32) {
        if self.tabs.active != Some(id) || !self.chat_active() {
            return;
        }
        match (mode, index) {
            (MenuMode::Goal, _) => {
                self.goal_chosen(id, index);
                return self.arm_chat_tick(cx);
            }
            (MenuMode::Editor, GOAL) => {
                let _ = self.goal_dialog(id);
                return;
            }
            _ => {}
        }
        let pane = self.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
        let chat = &mut pane.chat;
        chat.agent_box = pane.model.agent.is_some();
        match mode {
            MenuMode::Goal => {}
            MenuMode::Editor => self.chat_edit_menu_chosen(index),
            MenuMode::Attach if !chat.locked() => {
                if index == 0 {
                    let cwd = self.tabs.shown().unwrap().pane.as_ref().unwrap().cwd.clone();
                    self.attach_picker(Some(&cwd), true);
                } else if index == 1 {
                    chat.paste_clipboard(true);
                }
            }
            MenuMode::Attach => {}
            MenuMode::Model if index as usize == commands::MODELS.len() => {
                self.chat_run_slash(cx, "/model".into(), false);
            }
            MenuMode::Effort if index as usize == commands::EFFORT.len() => {
                // Through the send gate as any `/effort`; the chip follows Claude Code's reply.
                let command = super::submission::ultracode_command(!chat.ultracode_on());
                self.chat_run_slash(cx, command.into(), false);
            }
            MenuMode::Effort => {
                // For this session only, never the account's default (owner, 2026-12-02).
                if let Some(&level) = commands::EFFORT.get(index as usize) {
                    if self.tabs.shown().is_some_and(|t| t.stream.is_some()) {
                        self.end_chat_recall();
                    }
                    self.term_woke(cx);
                    if let Some(tab) = self.tabs.shown_mut() {
                        Self::chat_effort(tab, cx.now(), level, false);
                    }
                    self.arm_chat_tick(cx);
                }
            }
            MenuMode::Model => {
                if let Some(value) = commands::choices("model").get(index as usize) {
                    self.chat_run_slash(cx, format!("/model {value}"), false);
                }
            }
        }
    }

    pub(super) fn chat_open_picker(&mut self, open: bool) {
        let Some(tab) = self.tabs.shown_mut() else { return };
        let Some(pane) = &mut tab.pane else { return };
        let chat = &mut pane.chat;
        chat.commands.open = open;
        chat.commands.reset();
        if open {
            chat.recall.cancel_load();
            chat.drawer_focus = false;
            if let crate::source::Source::Real(roots) = &self.source {
                let account =
                    tab.account.as_deref().and_then(|slug| claude_switch_core::account(&self.config, slug).ok());
                chat.commands.load(
                    account.map(|account| account.cli_dir.clone()),
                    Some(roots.primary_cli_dir()),
                    pane.cwd.clone(),
                );
            }
        }
    }

    /// An item of the message box's edit menu (`MenuMode::Editor`). Undo and redo bring the draft
    /// back as it was: a `!` at its start stays text and shell mode stays as it is.
    pub(super) fn chat_edit_menu_chosen(&mut self, index: u32) {
        let Some(chat) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()).map(|p| &mut p.chat) else { return };
        match index {
            0 if !chat.editor_locked() => chat.editor_copy(true),
            1 => chat.editor_copy(false),
            2 if !chat.editor_locked() => chat.paste_clipboard(false),
            PASTE_PLAIN if !chat.editor_locked() => chat.paste_plain(),
            3 => chat.editor.select_all(),
            UNDO | REDO if !chat.editor_locked() => {
                chat.undo_or_redo(index == REDO);
            }
            _ => (),
        }
        if matches!(index, 0 | 2 | PASTE_PLAIN | UNDO | REDO) {
            self.chat_draft_changed(!matches!(index, UNDO | REDO));
        }
    }

    pub(super) fn chat_editor_changed(&mut self) {
        self.chat_draft_changed(true);
    }

    /// After the draft changed. With `shell`, a draft that now starts with `!` turns the box to
    /// shell mode (`Chat::shell_from_text`); an addition at its end (Quote reply) passes false,
    /// so it never changes the mode or the draft's start.
    pub(super) fn chat_draft_changed(&mut self, shell: bool) {
        let Some(chat) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()).map(|p| &mut p.chat) else { return };
        chat.clear_clipboard_offer();
        chat.recall.cancel_load();
        if shell {
            chat.shell_from_text();
        }
        if chat.error.is_some_and(super::submission::control_error)
            && super::submission::control_refusal(&chat.editor.text).is_none()
        {
            chat.error = None;
        }
        if chat.error == Some(super::submission::BAD_COMMAND)
            && (!chat.editor.text.trim_start().starts_with('/')
                || super::submission::slash_bytes(chat.editor.text.trim_matches(' ')).is_some())
        {
            chat.error = None;
        }
        let open = chat.editor.text.starts_with('/') && !chat.editor.text.contains('\n');
        self.chat_open_picker(open);
        if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) {
            pane.chat.popup_edited(&pane.cwd);
        }
    }

    pub(super) fn chat_picker_key(&mut self, cx: &mut Cx<'_, Msg>, key: &KeyName) -> bool {
        let Some(chat) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()).map(|p| &mut p.chat) else { return false };
        if !chat.commands.open {
            return false;
        }
        let pins = &self.win_file.chat_pins;
        match key {
            KeyName::Escape => chat.commands.open = false,
            KeyName::Up | KeyName::Down => chat.commands.step(&chat.editor.text, pins, *key == KeyName::Down),
            KeyName::Tab => {
                if let Some(index) = chat.commands.chosen(&chat.editor.text, pins) {
                    chat.fill_suggestion(index);
                }
            }
            KeyName::Enter => {
                let draft = &chat.editor.text;
                let chosen = chat.commands.chosen(draft, pins).map(|i| chat.commands.catalog[i].name.as_str());
                let typed = draft.starts_with('/');
                let exact = chat.commands.catalog.iter().any(|c| c.name == commands::query(draft));
                let line = if let Some(name) =
                    chosen.filter(|_| chat.commands.moved || typed && !exact && !commands::query(draft).is_empty())
                {
                    commands::fill(name, draft)
                } else if typed {
                    draft.clone()
                } else {
                    chat.error = Some("Choose a command with the arrow keys or click a row.");
                    chat.retry = None;
                    return true;
                };
                self.chat_run_slash(cx, line, typed);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn chat_picker_action(&mut self, cx: &mut Cx<'_, Msg>, control: Control) {
        let Some(tab) = self.tabs.shown_mut() else { return };
        let Some(pane) = &mut tab.pane else { return };
        let chat = &mut pane.chat;
        if control == Control::Commands {
            let open = !chat.commands.open;
            self.chat_open_picker(open);
            return;
        }
        if !chat.commands.open {
            return;
        }
        match control {
            Control::Suggestion(i) => chat.fill_suggestion(i),
            Control::Argument(i, n) => {
                let Some(cmd) = chat.commands.catalog.get(i) else { return };
                let Some(value) = commands::choices(&cmd.name).get(n) else { return };
                let line = format!("/{} {value}", cmd.name);
                let typed = chat.editor.text.starts_with('/')
                    && !(tab.stream.is_none() && cmd.name == "effort" && !chat.chips.is_empty());
                self.chat_run_slash(cx, line, typed);
            }
            Control::PinCommand(i) => {
                let Some(cmd) = chat.commands.catalog.get(i) else { return };
                let pins = &mut self.win_file.chat_pins;
                if let Some(at) = pins.iter().position(|p| *p == cmd.name) {
                    pins.remove(at);
                } else if pins.len() < 128 {
                    pins.push(cmd.name.clone());
                } else {
                    chat.error = Some("Too many pinned commands. Unpin one first.");
                    chat.retry = None;
                    return;
                }
                chat.commands.reset();
                // On the writer thread: a failed write keeps the pins here, says so and is tried
                // again (`autosave_apply`).
                self.save_window();
            }
            _ => {}
        }
    }

    pub(super) fn chat_run_slash(&mut self, cx: &mut Cx<'_, Msg>, line: String, from_editor: bool) {
        if from_editor
            || self.tabs.shown().is_some_and(|t| t.stream.is_some())
            || super::submission::effort_step::level_line(&line).is_none()
        {
            self.end_chat_recall();
        }
        self.term_woke(cx);
        if self.json_instead(&line, from_editor) {
            return self.arm_chat_tick(cx);
        }
        let Some(tab) = self.tabs.shown_mut() else { return };
        if let Some(confirm) = Self::prepare_slash(tab, cx.now(), &line, from_editor) {
            self.dialog = Some(confirm);
        }
        self.arm_chat_tick(cx);
    }

    /// A JSON tab's `/resume` or `/theme`, which Claude Code refuses there: Switch's own Sessions
    /// list or theme setting opens instead, nothing is sent, and the line stays in the box with a
    /// word on what to use. Whether it was one.
    pub(super) fn json_instead(&mut self, line: &str, from_editor: bool) -> bool {
        let Some(tab) = self.tabs.shown_mut() else { return false };
        let Some(instead) = super::stream::instead(tab, line) else { return false };
        if let Some(pane) = tab.pane.as_mut() {
            let chat = &mut pane.chat;
            chat.commands.open = false;
            if from_editor && chat.pasted() {
                chat.refused(super::submission::PASTE_IN_COMMAND, None);
                return true;
            }
            let line = line.trim_matches(' ');
            if from_editor && !chat.editor_locked() && chat.editor.text != line {
                chat.recall.end();
                chat.editor.set(line.to_owned());
                chat.editor.move_to(line.len(), false);
            }
            chat.refused(instead.notice(), None);
        }
        use super::stream::Instead;
        match instead {
            Instead::Sessions => self.show_sessions(),
            Instead::Appearance => self.dialog = Some(crate::dialogs::settings(self, Some("Appearance"))),
            Instead::Mcp => self.dialog = Some(crate::dialogs::settings(self, Some(crate::dialogs::MCP_SERVERS))),
            Instead::Config => self.dialog = Some(crate::dialogs::settings(self, Some(crate::dialogs::CLAUDE_CODE))),
            Instead::Model => self.chat_choice_menu(Control::Model),
            Instead::Effort => self.chat_choice_menu(Control::Effort),
        }
        true
    }

    pub(super) fn prepare_slash(tab: &mut Tab, now: Instant, line: &str, from_editor: bool) -> Option<Dialog> {
        let pane = tab.pane.as_mut()?;
        let chat = &mut pane.chat;
        let line = line.trim_matches(' ');
        let panel_choice = tab.stream.is_none()
            && (!chat.shell_mode || !from_editor)
            && super::submission::effort_step::level_line(line).is_some();
        if from_editor || !panel_choice {
            chat.commands.open = false;
        }
        if from_editor && chat.pasted() {
            chat.refused(super::submission::PASTE_IN_COMMAND, None);
            return None;
        }
        if from_editor && !chat.editor_locked() && chat.editor.text != line {
            chat.recall.end();
            chat.editor.set(line.to_owned());
            chat.editor.move_to(line.len(), false);
        }
        // Refused before a confirmation is asked for a command that could not run anyway.
        if from_editor && let Some(why) = super::submission::attachment_refusal(chat, line) {
            chat.refused(why, None);
            return None;
        }
        // A level from Chat's box goes for this session only, as the effort menu's (owner,
        // 2026-12-02): Claude Code would save a typed one as the account's default.
        if tab.stream.is_none() && (!chat.shell_mode || !from_editor) {
            if let Some(why) = super::submission::effort_refusal(chat, line, from_editor) {
                chat.refused(why, None);
                return None;
            }
            if let Some(level) = super::submission::effort_step::level_line(line) {
                Self::chat_effort(tab, now, level, from_editor);
                return None;
            }
        }
        if let Some(action) = commands::confirm_name(line) {
            Some(Dialog::Confirm {
                title: format!("{action} this conversation?"),
                text: if action == "Clear" {
                    "This asks Claude Code to start a new conversation with empty context.".into()
                } else {
                    "Claude Code will summarize the conversation to make room in its context. This can take a moment."
                        .into()
                },
                ok: action.into(),
                then: Pending::ChatSlash {
                    tab: tab.id,
                    session: tab.session.clone(),
                    line: line.to_owned(),
                    from_editor,
                },
            })
        } else {
            // A command that opens a panel in the terminal is typed there with the drawer open
            // and then the keyboard in it, so its panel can be used (owner, 2026-12-06).
            // The keyboard follows once its Enter went (`Chat::focus_after_command`): while the
            // drawer has it, the gate writes nothing and the Enter would be held back.
            // A command refused (a turn runs) moves nothing: the drawer opens only for one that
            // is on its way.
            let panel = tab.stream.is_none() && commands::opens_panel(line);
            Self::submit_user_slash(tab, now, line, from_editor);
            let chat = &mut tab.pane.as_mut()?.chat;
            if panel && chat.error.is_none() && (chat.command_in_flight() || chat.submission_pending()) {
                chat.open_drawer();
                chat.drawer_focus = false;
                chat.focus_after_command = true;
            }
            None
        }
    }

    /// The session re-read right before writing was not the one the command was meant for, or
    /// could not be read.
    pub(super) const SLASH_SESSION_CHANGED: &str = "The session changed. Run the command again in the correct tab.";

    pub fn chat_confirm_slash(
        &mut self,
        now: Instant,
        id: u64,
        session: Option<String>,
        line: &str,
        from_editor: bool,
    ) {
        if self.tabs.active == Some(id) {
            self.confirm_slash(now, id, session, line, from_editor);
        }
    }

    /// As `chat_confirm_slash`, for a tab wherever it is: an in-place handover's own `/clear`,
    /// which runs in its tab without bringing it to the front (owner, 2026-12-03). Its writes
    /// still go through the gate, with every check a confirmed command has.
    pub(super) fn chat_confirm_slash_in_tab(
        &mut self,
        now: Instant,
        id: u64,
        session: Option<String>,
        line: &str,
        from_editor: bool,
    ) {
        self.confirm_slash(now, id, session, line, from_editor);
    }

    fn confirm_slash(&mut self, now: Instant, id: u64, session: Option<String>, line: &str, from_editor: bool) {
        self.pump_terms();
        // Every confirmed or delayed command (Compact, Clear, a queued /rename) re-reads the
        // session records right before writing: a /clear typed meanwhile moves the tab on.
        let live = self.recheck_tab_identity(id);
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let Some(pane) = &mut tab.pane else { return };
        let moved = session.is_some() && live != session;
        if tab.session != session || moved || !pane.chat.enabled {
            pane.chat.error = Some(Self::SLASH_SESSION_CHANGED);
            pane.chat.retry = None;
            return;
        }
        Self::submit_user_slash(tab, now, line, from_editor);
    }
}

impl Chat {
    fn fill_suggestion(&mut self, index: usize) {
        let Some(cmd) = self.commands.catalog.get(index) else { return };
        if self.editor_locked() || !self.editor.text.trim().is_empty() && !self.editor.text.starts_with('/') {
            self.error = Some("Finish or clear the current draft before filling in a command.");
            self.retry = None;
            return;
        }
        let draft = self.editor.text.as_str();
        let name_end = draft
            .strip_prefix('/')
            .map_or(draft.len(), |name| name.find(char::is_whitespace).map_or(draft.len(), |at| at + 1));
        let end = self.editor.pastes.first_key_value().map_or(name_end, |(&at, _)| at.min(name_end));
        let suffix = if end == draft.len() { " " } else { "" };
        let command = format!("/{}{suffix}", cmd.name);
        self.recall.end();
        self.editor.swap(0..end, &command);
        self.editor.move_to(self.editor.text.len(), false);
        self.commands.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_completion_keeps_the_card_and_its_suffix() {
        let mut chat = Chat::default();
        chat.commands.catalog = vec![commands::Command { name: "compact".into(), description: String::new() }];
        chat.editor.insert("/comp ");
        let paste = "one\r\ntwo\r\nthree\r\nfour";
        chat.paste_card(paste.into());
        chat.editor.insert(" trailing ");
        chat.fill_suggestion(0);
        assert_eq!(chat.draft_text(), format!("/compact {paste} trailing "));
        assert_eq!(chat.card_count(), 1);
        assert!(chat.undo_or_redo(false));
        assert_eq!(chat.draft_text(), format!("/comp {paste} trailing "));
    }
}
