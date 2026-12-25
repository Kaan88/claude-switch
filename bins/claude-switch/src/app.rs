//! The window loop's side of the state: the host's events routed to the open layer (palette,
//! drop-down, menu, dialog, then the window), timers, and the frame drawn from top to bottom.

use claude_switch_core::usage::Demand;
use mdshared_ui::chrome::{TITLE_H, WinButton};
use mdshared_ui::dropdown::Outcome as DdOutcome;
use mdshared_ui::gfx::Rect;
use mdshared_ui::host::{Button, Cx, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::palette::Outcome as PalOutcome;
use mdshared_ui::splitter::Axis;

use crate::actions;
use crate::dialogs::{self, Dialog};
use crate::state::{AppState, Focus, MenuKind, Msg, POLL, Target};
use crate::tabs::fixed;
use crate::termkeys;
use crate::topbar::{self, Bar};
use crate::{list, winfile};
use mdshared_ui::host::Event;
use std::time::Instant;

mod events;
#[cfg(test)]
pub(crate) use events::ExitStop;
mod pointer;

// A release follows the original press, even if a popup closed or the pointer moved.
pub(crate) enum PressOwner {
    Window,
    Chat(Option<u64>),
    Palette,
    Accounts,
    Menu(MenuKind),
    Settings,
    OpenCode(Option<u64>),
    Terminal(Option<u64>),
    Session(Option<u64>),
    /// Another button of what the tab shows.
    Content(Option<u64>),
}

impl PressOwner {
    /// Whether the press is on what tab `id` shows (`None` for Sessions and Workers).
    pub(crate) fn in_tab(&self, id: Option<u64>) -> bool {
        matches!(
            self,
            Self::Chat(tab) | Self::OpenCode(tab) | Self::Terminal(tab) | Self::Session(tab) | Self::Content(tab)
                if *tab == id
        )
    }
}

#[derive(Clone, Copy)]
struct Mouse {
    size: (f32, f32),
    scale: f32,
    now: Instant,
    mods: Mods,
}

// Only operations that require a native host leave the offscreen event path.
enum MouseAction {
    Ignore,
    Done,
    Title(u32),
    Activate(Target, f32),
    Session(f32, f32),
    Redraw,
    Menu(MenuKind, u32),
}

impl AppState {
    pub(crate) fn chat_has_keyboard(&self) -> bool {
        self.opencode_chat_active() || self.chat_takes_input()
    }

    pub(crate) fn tab_shortcut(&self, name: &KeyName, mods: Mods) -> Option<u32> {
        termkeys::shortcut(name, mods).or_else(|| {
            // Neither message editor binds these two chords. Leave other editing
            // shortcuts alone, and let the drawer's focused terminal take both.
            if !self.chat_has_keyboard() || self.picture_overlay() {
                return None;
            }
            self.keymap.lookup(name, mods).filter(|id| matches!(*id, actions::NEW_SESSION | actions::PALETTE))
        })
    }

    fn resume_polling(&mut self, now: std::time::Instant) {
        if !matches!(self.source, crate::source::Source::Demo) {
            self.next_poll.get_or_insert(now + POLL);
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Target> {
        let modal = self.dialog.is_some();
        self.hits
            .iter()
            .rev()
            .filter(|(_, t)| !modal || matches!(t, Target::Dialog(_)))
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, t)| *t)
    }

    pub(crate) fn rect_of(&self, t: Target) -> Option<Rect> {
        self.hits.iter().rev().find(|(_, h)| *h == t).map(|(r, _)| *r)
    }

    /// The panes' area below the title row and the info bar, as the last frame laid it out.
    fn main_area(&self, (w, h): (f32, f32)) -> Rect {
        let top = self.main_top.max(TITLE_H);
        Rect::new(0.0, top, w, h - top)
    }

    pub(crate) fn timers(&self, cx: &mut Cx<'_, Msg>) {
        for at in [
            self.next_poll,
            self.feed_poll,
            self.conversation_search.due.filter(|_| self.scanned),
            self.tip.deadline(),
            self.toasts.deadline(),
            self.tabs.list.iter().filter_map(|t| t.pane.as_ref()?.chat.layout_notice.map(|(_, until)| until)).min(),
            self.opencode_chat_deadline(),
            self.undo_hide.as_ref().map(|u| u.until),
            self.copy_undo_deadline(),
            self.marks_flush_at,
            self.memory_look,
            self.autosave.due,
            self.usage_warnings.next,
            self.usage.popup.due,
            self.usage.cache_retry_at().filter(|_| self.config.show_usage),
            self.field_deadline(),
            self.folder_scroll_deadline(),
            self.list_bar.deadline(),
            self.palette.as_ref().and_then(|p| p.text_deadline()),
            self.handover_held(cx.now()),
            self.typing.due(),
            self.cc_update_deadline(cx.now()),
            self.idle_offer_deadline(cx.now()),
            self.native_cold_deadline(),
            self.native_open_deadline(),
            self.remote.deadline(),
        ]
        .into_iter()
        .flatten()
        {
            cx.wake_at(at);
        }
    }

    /// A setting kept in window.ini changed: it is written on the writer thread, now or right
    /// after a write still under way; a failure is said, and tried again, by the autosave.
    pub(crate) fn save_window(&mut self) {
        if self.restore.second_window {
            return;
        }
        // The panes' places go into `win_file` also where nothing is written (the demo).
        self.window_text();
        self.autosave_window_now(std::time::Instant::now());
    }

    /// Writes window.ini on this thread, after any write still under way (the exit).
    pub(crate) fn write_window(&mut self) -> Result<(), claude_switch_core::Refusal> {
        if self.restore.second_window {
            return Ok(());
        }
        self.autosave_drain();
        let text = self.window_text();
        winfile::save_text(self.source.window_file().as_deref(), &text)?;
        self.autosave.window_written(text);
        Ok(())
    }

    /// window.ini as it would be written now (the splitters' places taken in first).
    pub(crate) fn window_text(&mut self) -> String {
        self.win_file.split = self.splitter.to_setting();
        self.win_file.session_split = self.session_view.splitter.to_setting();
        let panel = self.session_view.markdown;
        (self.win_file.markdown_split, self.win_file.markdown_reading) =
            (panel.split.to_setting(), panel.reading.key().to_owned());
        // The folded folders, and the Chat drawer's height as last dragged in the shown tab.
        let mut collapsed: Vec<String> = self.collapsed.iter().cloned().collect();
        collapsed.sort_unstable();
        self.win_file.collapsed = collapsed;
        if let Some(height) = self.tabs.shown().and_then(|t| t.pane.as_ref()).and_then(|p| p.chat.drawer_height()) {
            self.win_file.chat_drawer = Some(height);
        }
        winfile::to_text(&self.win_file)
    }

    fn activate(&mut self, cx: &mut Cx<'_, Msg>, t: Target, x: f32) {
        let now = cx.now();
        match t {
            Target::Caption(WinButton::Close) => {
                self.request_window_close(cx);
            }
            Target::TabClose(id) => self.ask_close_tab(id),
            Target::OtherJob(token) => self.choose_other_job(token),
            Target::OtherJobsPage(next) => self.page_other_jobs(next),
            Target::WorkerBack
            | Target::WorkerCall
            | Target::WorkerResult
            | Target::WorkerCancel
            | Target::WorkerCopy
            | Target::WorkerContinue
            | Target::WorkerFresh
            | Target::WorkerReview
            | Target::WorkerCheck
            | Target::WorkerSend
            | Target::AgentTranscript
            | Target::AgentMessage => self.workers_activate(t),
            Target::RestoreTabs => self.begin_tab_restore(now),
            Target::DismissTabs => self.dismiss_tab_restore(),
            Target::IdleHandoverAccept => self.accept_idle_offer(now),
            Target::IdleHandoverDismiss => self.dismiss_idle_offer(now),
            Target::SessionToggle => self.toggle_session_view(),
            Target::ChatMode(enabled) => self.set_chat_layout(enabled),
            Target::Chat(control) => self.chat_control(cx, control),
            Target::Caption(WinButton::Max) => cx.toggle_maximize(),
            Target::Caption(WinButton::Min) => cx.minimize(),
            Target::SearchClear => {
                self.search.clear();
                self.after_search();
            }
            Target::SearchConversation => self.toggle_conversation_search(now),
            Target::NewSession => self.command(now, actions::NEW_SESSION, None),
            Target::Refresh => self.command(now, actions::REFRESH, None),
            Target::UsageLines => self.open_usage(now, true),
            Target::UsageRefresh => {
                let slug = self.current().slug.clone();
                self.request_usage(now, Demand::Refresh, Some(&slug));
            }
            Target::UsageOpenAs => self.usage_open_as(claude_switch_core::usage::now_ms()),
            Target::MenuButton => {
                if let Some(r) = self.rect_of(t) {
                    self.main_menu(r);
                }
            }
            Target::OpenDefault => self.command(now, actions::OPEN_LAST, None),
            Target::FolderOpen => self.edit_folder_open(),
            Target::ArchiveMenu => {
                if let Some(r) = self.rect_of(t) {
                    self.archive_menu(r);
                }
            }
            Target::ArchivePick(entry) => {
                if let Some(i) = self.session_at(entry) {
                    self.toggle_archive_pick(i);
                }
            }
            Target::ArchiveSelected => self.archive_action(now, crate::archive::ARCHIVE_ROW),
            Target::ArchiveHandover(entry) => {
                if let Some(i) = self.session_at(entry) {
                    let id = self.sessions[i].id.clone();
                    self.select(&id);
                    self.archive_action(now, crate::archive::ARCHIVE_ROW);
                }
            }
            Target::OpenAs => self.command(now, actions::OPEN_AS, self.rect_of(t)),
            Target::OpenCopy => self.command(now, actions::OPEN_COPY, None),
            Target::HandoverSession => self.command(now, crate::compact_dialog::COMMAND, None),
            Target::Handovers => self.ask_compact(true),
            Target::ListMode(mode) if self.list_mode() != mode => {
                self.config.sessions_mode = mode;
                self.save_config();
                self.rebuild_after_mode_change();
            }
            Target::ListGrouping => {
                use claude_switch_core::grouping::Mode;
                match self.list_mode() {
                    Mode::Projects => self.config.group_by_folder ^= true,
                    Mode::Recent => self.config.show_sittings ^= true,
                    Mode::Topics if self.config.meaning.on() => self.config.meaning.group_topics ^= true,
                    _ => return,
                }
                self.save_config();
                self.rebuild_view();
                self.reveal_selected();
            }
            Target::ThreadToggle(i) => self.toggle_thread(i),
            Target::Related(i) if self.selected == self.grouping.related_id => {
                if let Some((id, _)) = self.grouping.related.get(i).cloned() {
                    self.select(&id);
                    self.reveal_selected();
                }
            }
            Target::ListFilter(filter) => {
                if filter != self.filter {
                    self.archive_picks.clear();
                }
                self.filter = filter;
                self.rebuild_view();
                self.sections.scroll = 0.0;
                if filter != list::model::Filter::Unseen
                    && self.selected.as_deref().is_none_or(|id| self.entry_of(id).is_none())
                {
                    self.select_first();
                }
            }
            Target::Pin(e) => {
                if let Some(i) = self.session_at(e) {
                    self.toggle_pin(i);
                }
            }
            Target::UndoHide => self.undo_hidden(now),
            Target::UndoCopy(tab) => self.undo_account_copy(now, tab),
            Target::SearchInConversations => self.toggle_conversation_search(now),
            Target::SearchField(field) => self.pick_field(field),
            Target::ShellCopy => {
                if mdshared_ui::platform::set_clipboard_text(&self.shell_notice.full_text()) {
                    self.toast("Copied".into(), std::time::Instant::now());
                } else {
                    self.toast("Could not copy: the clipboard did not take the text".into(), std::time::Instant::now());
                }
            }
            Target::ShellClose => self.shell_notice = Default::default(),
            Target::DuplicateLoginClose => {
                let dups = self.duplicate_logins();
                if !dups.is_empty() {
                    self.duplicate_login_dismissed = Some(AppState::duplicate_login_signature(&dups));
                }
            }
            Target::InfoClose => {
                self.close_info();
                self.check_again = None;
                // The next notice of Claude Code's update, if one waits (`cc_update`).
                self.cc_info_closed(now);
            }
            Target::Info(crate::cc_update::PUT_BACK) => self.cc_put_back(),
            Target::Info(crate::actions::CHECK_AGAIN) => self.check_again(now),
            Target::Info(crate::cc_update::COPY_INSTALL) => self.cc_copy_install(),
            Target::Info(crate::switch_update::RESTART) => self.switch_update_action(now),
            Target::Info(topbar::RESET_SETTINGS) => self.reset_settings(now),
            Target::Info(topbar::DUPLICATE_SIGN_IN) => {
                if let Some(slug) = self.duplicate_login_sign_in_slug() {
                    dialogs::sign_in(self, now, &slug);
                }
            }
            Target::Info(topbar::DUPLICATE_ACCOUNTS) => {
                self.dialog = Some(dialogs::accounts(self, now));
            }
            Target::Info(crate::resume_tabs::TAKE_OVER) => self.autosave_take_over(now),
            Target::Info(crate::resume_tabs::REREAD) => self.autosave_reread(now, true),
            Target::Info(id) if id >= crate::handover_jobs::INFO_RETRY => {
                self.info = None;
                let job = u64::from(id - crate::handover_jobs::INFO_RETRY);
                self.handover_act(job, crate::handover_jobs::Act::Retry, now);
            }
            Target::HandoverJob(id, act) => self.handover_act(id, act, now),
            Target::Dialog(id) => dialogs::click(self, now, id, x),
            _ => {}
        }
    }

    pub(crate) fn after_search(&mut self) {
        self.forget_empty_scope();
        if self.conversation_search.on {
            self.restart_conversation_search(std::time::Instant::now());
        }
        self.rebuild_view();
        let visible = self.selected.clone().and_then(|id| self.entry_of(&id)).is_some();
        if !visible {
            self.select_first();
        }
        self.sections.scroll = 0.0;
        self.reveal_selected();
    }

    fn palette_outcome(&mut self, now: Instant, o: PalOutcome) {
        match o {
            PalOutcome::Chosen(id) => {
                self.palette = None;
                self.command(now, id, None);
            }
            PalOutcome::Closed => self.palette = None,
            _ => {}
        }
    }

    fn dropdown_outcome(&mut self, now: std::time::Instant, o: DdOutcome) {
        if o == DdOutcome::Opened {
            self.usage.popup = Default::default();
            self.request_usage(now, Demand::Automatic, None);
        }
        if let DdOutcome::Changed(i) = o
            && let Some(slug) = self.accounts_dd.value(i).cloned()
        {
            self.switch_account(&slug);
        }
    }

    fn host_menu(&mut self, cx: &mut Cx<'_, Msg>, kind: MenuKind, id: u32) {
        match kind {
            MenuKind::Chat(tab, mode) => self.chat_menu_chosen(cx, tab, mode, id),
            MenuKind::Conversation(tab) => self.conversation_menu_chosen(cx, tab, id),
            _ => unreachable!(),
        }
    }

    fn menu_chosen(&mut self, now: Instant) -> MouseAction {
        if let Some((kind, menu)) = self.menu.take()
            && let Some(id) = menu.chosen()
        {
            let anchor = match kind {
                MenuKind::Main => self.rect_of(Target::MenuButton),
                MenuKind::OpenAs => self.rect_of(Target::OpenAs),
                MenuKind::Row => {
                    Some(self.row_anchor.take().unwrap_or(Rect::new(self.mouse.0, self.mouse.1, 0.0, 0.0)))
                }
                MenuKind::Tab(tab) => {
                    self.tab_menu_chosen(now, tab, id);
                    return MouseAction::Done;
                }
                MenuKind::TabHandoverPoint(tab) => {
                    self.tab_handover_point_chosen(now, tab, id);
                    return MouseAction::Done;
                }
                MenuKind::Chat(..) | MenuKind::Conversation(_) => return MouseAction::Menu(kind, id),
                MenuKind::Field(field) => {
                    self.field_menu_chosen(field, id);
                    return MouseAction::Done;
                }
                MenuKind::HandoverMore => {
                    dialogs::click(self, now, id, 0.0);
                    return MouseAction::Done;
                }
                MenuKind::NativeEndpoint => {
                    self.choose_native_endpoint(id);
                    return MouseAction::Done;
                }
            };
            self.command(now, id, anchor);
        }
        MouseAction::Done
    }

    fn key(&mut self, cx: &mut Cx<'_, Msg>, k: KeyPress) {
        let now = cx.now();
        let Some(name) = k.name.clone() else {
            // A find bar with the keyboard takes the text such a key typed.
            if self.find_focused() {
                if let Some(text) = k.text.as_deref() {
                    self.find_text(text);
                }
                return;
            }
            // A key the toolkit has no name for may still have typed text for a program.
            if self.opencode_chat_active() && self.nothing_over() && !self.picture_overlay() {
                self.opencode_chat_key(cx, &k);
                return;
            }
            if !self.chat_key(cx, &k) && self.terminal_shown() && self.nothing_over() && !self.picture_overlay() {
                self.term_key(now, &k);
            }
            return;
        };
        let (mods, text) = (k.mods, k.text.as_deref());
        if let Some(p) = self.palette.as_mut().filter(|p| p.edit_menu_open()) {
            let o = crate::fieldmouse::with_gfx(|gfx| p.key_with_menu(&name, mods, text, gfx));
            self.palette_outcome(cx.now(), o);
            return;
        }
        if self.source.is_demo() && self.usage.demo_echo && name == KeyName::F(8) && mods.none() {
            self.open_usage(now, false);
            return;
        }
        let bar = Bar::layout(cx.size().0);
        if crate::view::chat::layout_shortcut(
            &name,
            mods,
            self.palette.is_some(),
            self.tabs.shown().is_some_and(|tab| tab.pane.is_some()),
        ) {
            self.palette = None;
            self.set_chat_layout(!self.chat_active());
            return;
        }
        if self.palette.is_some()
            && let Some(id) = crate::tabcontrols::number(&name, mods, false).and_then(|n| self.tabs.numbered(n))
        {
            self.palette = None;
            self.show_tab(id);
            return;
        }
        if let Some(p) = &mut self.palette {
            let o = crate::fieldmouse::with_gfx(|gfx| p.key_with_menu(&name, mods, text, gfx));
            self.palette_outcome(cx.now(), o);
            return;
        }
        if self.accounts_dd.is_open() {
            let o = self.accounts_dd.key(bar.account, &name, mods);
            self.dropdown_outcome(now, o);
            return;
        }
        if shift_f10(&name, mods) && self.context_key() {
            return;
        }
        if let Some((_, menu)) = &mut self.menu {
            match name {
                KeyName::Up => menu.step(false),
                KeyName::Down => menu.step(true),
                KeyName::Enter | KeyName::Space => {
                    if let MouseAction::Menu(kind, id) = self.menu_chosen(now) {
                        self.host_menu(cx, kind, id);
                    }
                }
                KeyName::Escape | KeyName::Tab => {
                    let was_native_endpoint = matches!(self.menu, Some((MenuKind::NativeEndpoint, _)));
                    self.menu = None;
                    if was_native_endpoint {
                        self.cancel_native_endpoint_picker();
                    }
                }
                _ => {}
            }
            return;
        }
        if self.dialog.is_some() {
            dialogs::key_press(self, now, &name, mods, text, k.repeat);
            return;
        }
        if self.usage.popup.takes_keyboard() {
            match name {
                KeyName::Escape | KeyName::Tab => self.usage.popup = Default::default(),
                KeyName::Enter if mods.shift => self.activate(cx, Target::UsageOpenAs, 0.0),
                KeyName::Enter | KeyName::Space => self.activate(cx, Target::UsageRefresh, 0.0),
                _ => {}
            }
            return;
        }
        if name == KeyName::Escape {
            self.disarm_shown_handover_read();
        }
        if self.find_focused() && self.find_key(&name, mods, text) {
            return;
        }
        if self.session_key(cx.size().0, &name, mods) {
            return;
        }
        // The shortcuts that stay with the window in every tab, then a terminal's own keys.
        if let Some(number) = crate::tabcontrols::number(&name, mods, self.terminal_shown()) {
            if let Some(id) = self.tabs.numbered(number) {
                self.show_tab(id);
            }
            return;
        }
        let shortcut = self.tab_shortcut(&name, mods);
        if shortcut == Some(actions::SESSION_VIEW) && self.chat_key(cx, &k) {
            return;
        }
        if let Some(id) = shortcut
            && (id != actions::SESSION_VIEW || self.tabs.shown().is_some_and(|t| t.pane.is_some()))
        {
            self.command(now, id, None);
            return;
        }
        if self.terminal_shown() {
            if self.opencode_chat_active() {
                if !self.picture_overlay() {
                    self.opencode_chat_key(cx, &k);
                }
                return;
            }
            if !self.picture_overlay() && !self.chat_key(cx, &k) {
                self.term_key(now, &k);
            }
            Self::cursor_moved(cx);
            return;
        }
        if self.tabs.workers_shown() {
            if self.worker_message_key(&name, mods, text, k.repeat) {
                return;
            }
            if !self.tabs.worker_details && matches!(name, KeyName::PageUp | KeyName::PageDown) {
                self.page_other_jobs(name == KeyName::PageDown);
            } else if !self.workers_key(&name)
                && let Some(id) = self.keymap.lookup(&name, mods)
            {
                self.command(now, id, None);
            }
            return;
        }
        if matches!(name, KeyName::Char('f' | 'F')) && mods.ctrl && mods.shift && !mods.alt {
            self.key_used = true;
            self.toggle_conversation_search(now);
            return;
        }
        if name == KeyName::Escape && self.conversation_search.on && !self.search.is_empty() {
            self.search.clear();
            self.after_search();
            return;
        }
        if let Some(id) = self.keymap.lookup(&name, mods) {
            self.command(now, id, None);
            return;
        }
        if name == KeyName::Tab {
            self.key_used = true;
            let order = [Focus::List, Focus::Search, Focus::Account];
            let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
            self.focus = order[(at + if mods.shift { 2 } else { 1 }) % 3];
            return;
        }
        match self.focus {
            Focus::Search => match name {
                KeyName::Escape if !self.search.is_empty() => {
                    self.search.clear();
                    self.after_search();
                }
                KeyName::Escape => self.focus = Focus::List,
                KeyName::Enter if self.offers_conversation_search() => self.toggle_conversation_search(now),
                KeyName::Left | KeyName::Right if mods.alt && !mods.ctrl && self.step_field(name == KeyName::Right) => {
                    self.key_used = true;
                }
                KeyName::Enter => self.command(now, actions::OPEN_LAST, None),
                KeyName::Up | KeyName::Down | KeyName::PageUp | KeyName::PageDown => {
                    list::key(self, &name);
                }
                _ => {
                    if self.search.handle_key(&name, mods, text, true) == Some(true) {
                        self.after_search();
                    }
                }
            },
            Focus::Account => {
                if name == KeyName::Enter && mods.shift && self.rect_of(Target::UsageLines).is_some() {
                    self.open_usage(now, true);
                } else {
                    let o = self.accounts_dd.key(bar.account, &name, mods);
                    self.dropdown_outcome(now, o);
                }
            }
            Focus::List => {
                if name == KeyName::Space
                    && self
                        .selected
                        .as_ref()
                        .and_then(|id| self.by_id.get(id))
                        .copied()
                        .is_some_and(|i| self.toggle_archive_pick(i))
                {
                    self.key_used = true;
                } else if name == KeyName::Delete && !mods.ctrl && !mods.alt && !mods.shift {
                    self.hide_from_keyboard(now);
                } else if list::key(self, &name) {
                    self.key_used = true;
                } else if name == KeyName::Enter {
                    self.command(now, actions::OPEN_LAST, None);
                } else if name == KeyName::Escape && !self.search.is_empty() {
                    self.search.clear();
                    self.after_search();
                } else if let Some(t) = text.filter(|t| !t.chars().any(char::is_control) && !mods.ctrl && !mods.alt)
                    && !t.trim().is_empty()
                {
                    self.focus = Focus::Search;
                    self.search.insert(t);
                    self.after_search();
                }
            }
        }
    }

    /// The Menu key or Shift+F10 (toolkit `Event::MenuKey`, 2026-12-06): the context menu of
    /// what has the keyboard, as a right press there opens it. A single-line field's edit menu
    /// opens under its text; the focused session row's menu opens under the row. True when a
    /// menu opened; otherwise the key goes on (a terminal program may use Shift+F10).
    pub(crate) fn context_key(&mut self) -> bool {
        if self.menu.is_some() || self.accounts_dd.is_open() || self.palette.is_some() {
            return false;
        }
        if self.field_menu_from_keyboard() {
            return true;
        }
        if self.opencode_chat_active() && self.nothing_over() && !self.picture_overlay() {
            return self.opencode_chat_context_menu_key(std::time::Instant::now());
        }
        if self.focus != Focus::List || !self.nothing_over() || self.terminal_shown() || self.tabs.workers_shown() {
            return false;
        }
        let Some(entry) = self.selected.as_deref().and_then(|id| self.entry_of(id)) else {
            return false;
        };
        let Some(row) = self.rect_of(Target::Entry(entry)) else { return false };
        let anchor = Rect::new(row.x + 12.0, row.bottom(), 0.0, 0.0);
        self.row_menu(entry, anchor);
        self.row_anchor = Some(anchor);
        true
    }

    pub(crate) fn palette_press(
        &mut self,
        at: (f32, f32),
        mods: Mods,
        clicks: u32,
        now: std::time::Instant,
    ) -> Option<PalOutcome> {
        let p = self.palette.as_mut()?;
        Some(crate::fieldmouse::with_gfx(|gfx| p.pointer_press(at, mods, clicks.min(3) as u8, now, gfx)))
    }

    fn capture(&mut self, button: Button, owner: PressOwner) {
        self.mouse_presses.retain(|(b, _)| *b != button);
        self.mouse_presses.push((button, owner));
    }

    #[cfg(test)]
    pub(crate) fn offscreen_mouse(&mut self, size: (f32, f32), event: Event) {
        let input = Mouse { size, scale: 1., mods: Mods::default(), now: Instant::now() };
        assert!(matches!(self.mouse_event(input, event), MouseAction::Done | MouseAction::Ignore));
    }

    fn mouse_event(&mut self, cx: Mouse, event: Event) -> MouseAction {
        match event {
            Event::Press { x, y, button: Button::Left, clicks } => return self.press(cx, x, y, clicks),
            Event::Release { x, y, button } => {
                let Some(index) = self.mouse_presses.iter().position(|(b, _)| *b == button) else {
                    return MouseAction::Ignore;
                };
                let (_, owner) = self.mouse_presses.swap_remove(index);
                return self.release(cx, x, y, button, owner);
            }
            Event::Press { x, y, button: Button::Right, .. } if self.palette.is_some() => {
                let p = self.palette.as_mut().unwrap();
                let o = crate::fieldmouse::with_gfx(|gfx| p.secondary_press((x, y), cx.now, gfx));
                self.palette_outcome(cx.now, o);
            }
            Event::Press { x, y, button: Button::Right, .. }
                if self.nothing_over()
                    && !self.picture_overlay()
                    && let Some(Target::Tab(id) | Target::TabClose(id)) = self.hit(x, y)
                    && self.tabs.get(id).is_some_and(|t| t.native.is_some()) =>
            {
                self.field_mouse.cancel();
                self.mouse = (x, y);
                self.tab_menu(id, Rect::new(x, y, 0., 0.));
            }
            Event::Press { x, y, button: Button::Right, .. } if self.field_menu(x, y, cx.now) => {}
            Event::Press { x, y, button, clicks } => {
                self.field_mouse.cancel();
                if !self.nothing_over() || self.picture_overlay() {
                    return MouseAction::Ignore;
                }
                match self.hit(x, y) {
                    // The find bar is over the conversation: it takes the right press (the field has its own menu).
                    Some(Target::Find(_)) if button == Button::Right => {}
                    _ if button == Button::Right && self.conversation_menu(x, y) => {}
                    Some(Target::Tab(id) | Target::TabClose(id)) if button == Button::Middle && !fixed(id) => {
                        self.ask_close_tab(id)
                    }
                    Some(Target::Tab(id) | Target::TabClose(id)) if button == Button::Right && !fixed(id) => {
                        self.tab_menu(id, Rect::new(x, y, 0.0, 0.0));
                    }
                    _ if self.opencode_chat_active() && self.opencode_chat_area.contains(x, y) => {
                        self.capture(button, PressOwner::OpenCode(self.tabs.active));
                        self.opencode_chat_press(cx.now, cx.mods, x, y, button, clicks);
                    }
                    Some(Target::Terminal) => {
                        self.capture(button, PressOwner::Terminal(self.tabs.active));
                        self.term_press(x, y, button, clicks, cx.mods);
                    }
                    Some(Target::Chat(crate::view::chat::Control::Editor)) if button == Button::Right => {
                        self.chat_editor_menu(x, y);
                    }
                    Some(Target::Chat(crate::view::chat::Control::Context)) if button == Button::Right => {
                        if let Some(id) = self.tabs.active {
                            let anchor = self
                                .rect_of(Target::Chat(crate::view::chat::Control::Context))
                                .unwrap_or(Rect::new(x, y, 0.0, 0.0));
                            self.tab_handover_point_menu(id, anchor);
                        }
                    }
                    Some(Target::Entry(e) | Target::Pin(e) | Target::ArchivePick(e)) if button == Button::Right => {
                        self.mouse = (x, y);
                        self.row_anchor = None;
                        self.focus = Focus::List;
                        self.row_menu(e, Rect::new(x, y, 0.0, 0.0));
                        self.row_menu_shift(cx.mods.shift);
                    }
                    _ => return MouseAction::Ignore,
                }
            }
            _ => unreachable!(),
        }
        MouseAction::Done
    }

    fn press(&mut self, cx: Mouse, x: f32, y: f32, clicks: u32) -> MouseAction {
        self.pressed = None;
        self.capture(Button::Left, PressOwner::Window);
        if clicks != 2 {
            self.list_press = None;
        }
        let hover = self.hit(x, y);
        self.tip.press(hover);
        let bar = Bar::layout(cx.size.0);
        if let Some(o) = self.palette_press((x, y), cx.mods, clicks, cx.now) {
            self.capture(Button::Left, PressOwner::Palette);
            self.palette_outcome(cx.now, o);
            return MouseAction::Done;
        }
        if self.accounts_dd.is_open() {
            self.capture(Button::Left, PressOwner::Accounts);
            let o = self.accounts_dd.press(bar.account, x, y);
            self.dropdown_outcome(cx.now, o);
            return MouseAction::Done;
        }
        if let Some((kind, menu)) = &self.menu {
            if !menu.contains(x, y) {
                let was_native_endpoint = *kind == MenuKind::NativeEndpoint;
                self.menu = None;
                if was_native_endpoint {
                    self.cancel_native_endpoint_picker();
                }
            } else {
                self.capture(Button::Left, PressOwner::Menu(*kind));
            }
            return MouseAction::Done;
        }
        if topbar::press_info_over_dialog(self, x, y) {
            return MouseAction::Done;
        }
        if matches!(self.dialog, Some(Dialog::Settings(_))) {
            self.capture(Button::Left, PressOwner::Settings);
            self.settings_press(x, y, cx.mods, clicks, cx.now, cx.scale);
            return MouseAction::Done;
        }
        if self.dialog.is_some() {
            if self.folder_scroll_press(x, y, cx.now) {
                return MouseAction::Done;
            }
            self.pressed = if self.field_press(x, y, cx.mods, cx.now) { None } else { hover };
            return MouseAction::Done;
        }
        if matches!(hover, Some(Target::UsageLines | Target::UsageRefresh | Target::UsageOpenAs | Target::UsagePopup)) {
            self.pressed = hover;
            return MouseAction::Done;
        }
        if self.list_bar_press(x, y, cx.now) {
            return MouseAction::Done;
        }
        self.usage.popup = Default::default();
        if !matches!(hover, Some(Target::Find(_))) {
            self.blur_chat_find();
        }
        if let Some(Target::Find(control)) = hover {
            // In the box the toolkit places the caret, selects and drags, as in other fields.
            if !(control == crate::termfind::FindControl::Text && self.field_press(x, y, cx.mods, cx.now)) {
                self.find_press(control);
            }
            return MouseAction::Done;
        }
        if matches!(hover, Some(Target::PaneDivider(_))) && self.press_divider(x, y) {
            return MouseAction::Done;
        }
        if matches!(hover, Some(Target::OtherJob(_) | Target::OtherJobsPage(_))) {
            self.capture(Button::Left, PressOwner::Content(self.tabs.active));
            self.pressed = hover;
            return MouseAction::Done;
        }
        if self.detail_scroll_press(hover, x, y) {
            self.capture(Button::Left, PressOwner::Chat(self.tabs.active));
            return MouseAction::Done;
        }
        if self.opencode_chat_active() && hover.is_none() && self.opencode_chat_area.contains(x, y) {
            self.capture(Button::Left, PressOwner::OpenCode(self.tabs.active));
            self.opencode_chat_press(cx.now, cx.mods, x, y, Button::Left, clicks);
            return MouseAction::Done;
        }
        if self.chat_press_at(hover, x, y, clicks, cx.mods, cx.now) {
            self.capture(Button::Left, PressOwner::Chat(self.tabs.active));
            use crate::view::chat::Control;
            if !matches!(
                hover,
                Some(Target::Chat(
                    Control::Question(_) | Control::Commands | Control::CommandBackground | Control::Popup(_)
                ))
            ) {
                self.clear_session_text_focus();
            }
            return MouseAction::Done;
        }
        if self.session_press(cx.size.0, cx.mods, x, y, clicks) {
            let owner = if matches!(self.pressed, Some(Target::Chat(_))) {
                PressOwner::Chat(self.tabs.active)
            } else {
                PressOwner::Session(self.tabs.active)
            };
            self.capture(Button::Left, owner);
            return MouseAction::Done;
        }
        if self.tabs.worker_details {
            if hover == Some(Target::WorkerMessage) {
                self.field_press(x, y, cx.mods, cx.now);
                return MouseAction::Done;
            }
            // Its button leaves the keyboard where it is, to write the next one.
            self.workers.message.focused &= hover == Some(Target::WorkerSend);
        }
        match hover {
            Some(Target::Tab(id)) => {
                self.show_tab(id);
                self.begin_tab_drag(id, x, y);
                return MouseAction::Done;
            }
            Some(Target::Terminal) => {
                self.capture(Button::Left, PressOwner::Terminal(self.tabs.active));
                self.term_press(x, y, Button::Left, clicks, cx.mods);
                return MouseAction::Done;
            }
            Some(Target::Search | Target::Entry(_)) if self.terminal_shown() || self.tabs.workers_shown() => {
                self.show_sessions()
            }
            _ => {}
        }
        let area = self.main_area(cx.size);
        if !self.terminal_shown() && self.splitter.press(area, Axis::Horizontal, x, y) {
            return MouseAction::Done;
        }
        self.key_used = false;
        match hover {
            Some(Target::Title) => return MouseAction::Title(clicks),
            Some(Target::Account) => {
                self.focus = Focus::Account;
                self.capture(Button::Left, PressOwner::Accounts);
                let o = self.accounts_dd.press(bar.account, x, y);
                self.dropdown_outcome(cx.now, o);
            }
            Some(Target::Search) => {
                self.focus = Focus::Search;
                self.field_press(x, y, cx.mods, cx.now);
            }
            Some(Target::Entry(e)) => {
                self.focus = Focus::List;
                if cx.mods.ctrl
                    && let Some(i) = self.session_at(e)
                    && self.toggle_archive_pick(i)
                {
                    return MouseAction::Done;
                }
                if let Some(action) = list::press_entry(self, e, clicks, cx.mods.shift) {
                    self.command(cx.now, action, None);
                }
            }
            Some(t) => {
                if t.in_tab_content() {
                    self.capture(Button::Left, PressOwner::Content(self.tabs.active));
                }
                self.pressed = Some(t);
            }
            None => {}
        }
        MouseAction::Done
    }

    fn release(&mut self, cx: Mouse, x: f32, y: f32, button: Button, owner: PressOwner) -> MouseAction {
        match owner {
            PressOwner::Palette => {
                if let Some(p) = &mut self.palette {
                    let o = crate::fieldmouse::with_gfx(|gfx| p.pointer_release((x, y), cx.now, gfx));
                    self.palette_outcome(cx.now, o);
                }
            }
            PressOwner::Accounts => {
                let o = self.accounts_dd.release(Bar::layout(cx.size.0).account, x, y);
                self.dropdown_outcome(cx.now, o);
            }
            PressOwner::Menu(pressed) => {
                if let Some((kind, menu)) = &mut self.menu
                    && *kind == pressed
                    && menu.contains(x, y)
                {
                    menu.pointer(x, y);
                    return self.menu_chosen(cx.now);
                }
            }
            PressOwner::Settings => {
                if !self.field_release(x, y, cx.now)
                    && let Some(Dialog::Settings(form)) = &mut self.dialog
                {
                    let o = form.release(x, y);
                    dialogs::settings_event(self, o);
                }
            }
            PressOwner::OpenCode(tab) => {
                if tab == self.tabs.active && self.opencode_chat_active() {
                    self.opencode_chat_release(cx.now, cx.mods, x, y, button);
                }
            }
            PressOwner::Terminal(tab) => {
                if tab == self.tabs.active {
                    self.term_release(x, y, button, cx.mods);
                }
            }
            PressOwner::Session(tab) => {
                if tab == self.tabs.active {
                    return MouseAction::Session(x, y);
                }
            }
            PressOwner::Chat(tab) => {
                let pressed = self.pressed.take();
                if self.tabs.active == tab
                    && !self.field_release(x, y, cx.now)
                    && !self.chat_end_drag(Some((x, y)))
                    && let Some(t) = pressed
                    && self.nothing_over()
                    && self.hit(x, y) == Some(t)
                    && self.same_chat_press(t)
                {
                    return MouseAction::Activate(t, x);
                }
            }
            PressOwner::Content(tab) => {
                if let Some(t) = self.pressed.take()
                    && self.tabs.active == tab
                    && self.hit(x, y) == Some(t)
                {
                    return MouseAction::Activate(t, x);
                }
            }
            PressOwner::Window => {
                if self.field_release(x, y, cx.now)
                    || self.folder_scroll_release(x, y)
                    || self.list_bar_release(x, y)
                    || self.tabs.drag.take().is_some()
                {
                    return MouseAction::Done;
                }
                if self.release_divider() {
                    return MouseAction::Redraw;
                }
                if self.splitter.release() {
                    self.save_window();
                    return MouseAction::Done;
                }
                if let Some(t) = self.pressed.take()
                    && self.hit(x, y) == Some(t)
                {
                    return MouseAction::Activate(t, x);
                }
            }
        }
        MouseAction::Done
    }

    /// The window lost the keyboard. A button held through Alt+Tab or a dialog never sends its
    /// release (winit reports none when the capture goes), so every drag and press ends here as
    /// if it were let go off every control: what a drag reached stays, nothing is clicked.
    pub(crate) fn pointer_lost(&mut self) {
        self.mouse_presses.clear();
        self.list_press = None;
        self.pressed = None;
        self.field_mouse.cancel();
        self.folder_scroll_cancel();
        self.tabs.drag = None;
        self.opencode_chat_press_lost();
        self.session_pointer_lost();
        if let Some(p) = &mut self.palette {
            p.cancel();
        }
        self.accounts_dd.cancel();
        if let Some(Dialog::Settings(form)) = &mut self.dialog {
            let o = form.cancel();
            dialogs::settings_event(self, o);
        }
    }
}

/// Shift+F10 with no Ctrl and no Alt: the keyboard's way to a context menu, as the Menu key.
pub(crate) fn shift_f10(name: &KeyName, mods: Mods) -> bool {
    *name == KeyName::F(10) && mods.shift && !mods.ctrl && !mods.control && !mods.alt
}
