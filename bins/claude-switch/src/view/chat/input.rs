use std::path::PathBuf;
use std::time::{Duration, Instant};

use mdshared_ui::host::{Cx, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::platform;
use mdshared_ui::textfield::{FieldHit, TextField};

use super::{Chat, Chip, Drawer, Side, clipboard, submission};
use crate::state::{AppState, Msg, Target};
use crate::tabs::Tab;
use crate::view::model::Model;

const SUBMISSION_POLL: Duration = Duration::from_millis(250);
const RENAME_NOTICE_POLL: Duration = Duration::from_secs(1);
/// How often a hidden tab whose mark turns reads its records (`Tab::busy`).
const MARK_POLL: Duration = Duration::from_secs(3);

pub fn layout_shortcut(name: &KeyName, mods: Mods, palette: bool, session_tab: bool) -> bool {
    palette && session_tab && *name == KeyName::F(6) && mods.none()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Drawer,
    Open,
    Grip,
    Panel,
    Detail(super::side::Hit),
    DetailScroll,
    /// A tab of Chat's panel: Tasks, Agents, Shells, Files or Outputs.
    SideTab(super::Side),
    Shells,
    Editor,
    Attach,
    Send,
    Override,
    SendWithoutClipboardBackup,
    DismissClipboardNotice,
    /// Dismisses the notice that the tab still has Claude Code's own compaction.
    DismissUnwatched,
    DismissMcpWarning,
    SwitchMcpToTerminal,
    /// A sleeping tab whose wake keeps failing: wake it now, or close it (asking as any close).
    WakeAgain,
    CloseAsleep,
    SendNow,
    PressEnter,
    CancelSend,
    CancelPending(u64),
    Model,
    Effort,
    Context,
    Mode,
    /// The Compact chip running Claude Code's `/compact`.
    Compact,
    /// The Compact chip running the Switch handover plugin's skill in Claude Code.
    Handover,
    Clear,
    Commands,
    /// Own command `n` from Settings › Chat.
    Own(usize),
    Suggestion(usize),
    Argument(usize, usize),
    PinCommand(usize),
    CommandBackground,
    /// A row of the `@` or Ctrl+R pop-up.
    Popup(usize),
    /// The CLI's suggested next prompt.
    NextPrompt,
    Stop(u64, u64),
    /// The chip of the goal Switch keeps for the session: its menu (`goal`).
    Goal,
    /// Pause or Resume beside that chip.
    GoalToggle,
    /// Send now on the messages waiting in Claude Code's queue.
    SendQueued,
    OpenHandover(usize),
    DismissHandover(Instant),
    /// A stopped handover card's actions (by the card's start) and a running one's Cancel.
    OpenStoppedHandover(Instant),
    RetryHandover(Instant),
    HandoverTerminal,
    CancelHandover,
    /// A JSON tab's queued message `n` as the last frame drew it: Send now, or Cancel.
    QueuedNow(usize),
    QueuedCancel(usize),
    /// The composer's `!` mark: back from shell mode to a message.
    ShellMode,
    Remove(usize),
    /// A long paste's card in the draft, by its number among the cards: its text in the viewer,
    /// back into the text field, or taken out.
    OpenPaste(usize),
    Unpaste(usize),
    RemovePaste(usize),
    MoreChips,
    Question(super::question::Hit),
    /// A start under a new session's message box: it fills the box and sends nothing.
    Start(super::welcome::Start),
    /// A button of the card that shows the terminal screen Chat cannot read.
    Screen(super::terminal_card::Hit),
    /// An entry of the switcher in the drawer's header of a split tab: the pane to show.
    DrawerPane(crate::panes::PaneId),
}

impl AppState {
    /// The Handover chip when its skill is not installed: Switch's own handover dialog for the
    /// shown tab instead of a command Claude Code would not know. False when the skill is there.
    pub(super) fn handover_chip_dialog(&mut self) -> bool {
        let same_session = self.tabs.shown().is_some_and(|t| {
            t.effective_continue_in(self.config.compact.continue_in())
                == claude_switch_core::compact::ContinueIn::SameSession
        });
        if !same_session && self.handover_plugin_ready() {
            return false;
        }
        if let Some(id) = self.tabs.shown().map(|t| t.id) {
            self.ask_tab_compact(id, None);
        }
        true
    }

    /// The Handover chip's plugin is there for the shown tab's account (always in the demo).
    pub(super) fn handover_plugin_ready(&self) -> bool {
        let crate::source::Source::Real(roots) = &self.source else { return true };
        let Some(tab) = self.tabs.shown() else { return false };
        let primary = roots.primary_cli_dir();
        let account = tab.account.as_deref().and_then(|slug| claude_switch_core::account(&self.config, slug).ok());
        let dir = account.map_or_else(|| primary.clone(), |a| a.cli_dir.clone());
        let Some(cwd) = tab.pane.as_ref().map(|pane| pane.cwd.clone()) else { return false };
        super::commands::handover_plugin_installed_cached(Some(&dir), Some(&primary), &cwd)
    }
}

/// The slash command a chip sends as a direct command (with its checks and confirmation).
pub(super) fn chip_slash(control: Control) -> Option<&'static str> {
    match control {
        Control::Context => Some("/context"),
        Control::Compact => Some("/compact"),
        Control::Handover => Some("/switch-handover:switch-compact"),
        Control::Clear => Some("/clear"),
        _ => None,
    }
}

/// What a key the message box took did (`Chat::box_key`).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BoxKey {
    /// Enter: send the draft.
    Send,
    /// The field's own key; whether the draft changed. The field alone is drawn.
    Field(bool),
    /// Undo or redo (Ctrl+Z, Ctrl+Y, Ctrl+Shift+Z); whether the draft changed. The draft comes
    /// back as it was, so a `!` at its start stays text (`AppState::chat_box_key`).
    Restored(bool),
    /// Shell mode left, or a held Enter's repeat that does nothing.
    Other,
}

/// What a key does while a card stands in the composer's place.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Docked {
    /// What the card's own "Esc to …" button does, under the same checks.
    Escape,
    /// A key that would have edited or sent the hidden draft: the card says once where typing goes.
    TypedAway,
    Nothing,
}

/// Escape does what the card's "Esc to …" button does, only while the card draws that button
/// (`hits` is the last frame's). Applying blocked-call marks has a distinct click-only hit.
/// Enter, Backspace and Delete go nowhere, and say so.
pub(super) fn docked_key(hits: &[(mdshared_ui::gfx::Rect, Target)], name: Option<&KeyName>, mods: Mods) -> Docked {
    let escape = Target::Chat(Control::Question(super::question::Hit::Escape));
    match name {
        Some(KeyName::Escape) if mods.none() && hits.iter().any(|(_, t)| *t == escape) => Docked::Escape,
        Some(KeyName::Enter | KeyName::Backspace | KeyName::Delete) => Docked::TypedAway,
        _ => Docked::Nothing,
    }
}

impl AppState {
    pub(in crate::view) fn select_shell(&mut self, id: Option<claude_switch_core::transcript::ItemId>) {
        let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) else { return };
        if id.is_some_and(|id| !pane.model.shells.iter().any(|shell| shell.tool == id)) {
            return;
        }
        pane.chat.details.reset_scroll();
        if let Some(id) = id {
            pane.chat.details.select_shell(id, pane.model.generation);
        }
        if pane.chat.enabled {
            pane.chat.side = Side::Shells;
            pane.chat.side_picked = true;
            pane.chat.side_reveal = true;
            pane.chat.side_choice = Some(true);
            pane.chat.side_hidden = false;
        } else {
            pane.ui.show_details(Side::Shells);
        }
    }

    /// The tooltip of a control of the shown tab's session view.
    pub(crate) fn session_tip(&self, target: Target) -> Option<String> {
        let tab = self.tabs.shown()?;
        if target == Target::Chat(Control::Context) {
            let point = tab.auto.effective_point(self.config.compact.auto_point);
            let label = crate::auto_handover::point_short_label(point);
            let source = if tab.auto.point.is_some() { "this tab's override" } else { "setting" };
            let global_continue = self.config.compact.continue_in();
            let effective_continue = tab.effective_continue_in(global_continue);
            let dest = if tab.auto.continue_in.is_some() {
                format!(" · {}", effective_continue.label())
            } else if tab.is_stream_tab() && global_continue == claude_switch_core::compact::ContinueIn::SameSession {
                format!(" · {} (JSON tab)", effective_continue.label())
            } else {
                String::new()
            };
            return Some(format!("Hand over at {label} ({source}){dest} · Right-click to change"));
        }
        let Target::Chat(Control::Detail(hit)) = target else { return None };
        let pane = tab.pane.as_ref()?;
        (hit.tab() == tab.id).then(|| super::side::Details::tip(&pane.model, hit)).flatten()
    }

    /// A command from the panel goes through the same gate as a typed slash command.
    pub(super) fn detail_control(&mut self, hit: super::side::Hit) -> Option<&'static str> {
        let tab = self.tabs.shown_mut()?;
        let pane = tab.pane.as_mut()?;
        // Chat's panel shows every section: a target says which it belongs to.
        let side = if pane.chat.enabled { hit.side() } else { pane.ui.detail_side()? };
        match super::side::activate(pane, tab.id, side, hit) {
            super::side::Activated::None => {}
            super::side::Activated::Focus => self.session_view.text_focus = true,
            super::side::Activated::Stop(id) => self.ask_shell_manager(id),
            super::side::Activated::Command(line) => return Some(line),
            super::side::Activated::Workers(job) => {
                self.workers.select_asked(&job, None);
                self.show_tab(crate::tabs::WORKERS);
                if !self.tabs.workers_shown() {
                    let off =
                        "Switch cannot find the worker bridge's job folder, so this job's output cannot be shown.";
                    self.toast(off.into(), std::time::Instant::now());
                }
            }
        }
        None
    }

    pub fn chat_paste(&mut self) -> bool {
        if !self.chat_takes_input() {
            return false;
        }
        let pane = self.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
        let chat = &mut pane.chat;
        chat.agent_box = pane.model.agent.is_some();
        if chat.hold_shell_key() {
            return true;
        }
        // A card stands where the composer is: its hidden draft takes no paste.
        if !chat.editor_locked() && !chat.question.docked() {
            chat.paste_clipboard(false);
            self.chat_editor_changed();
        }
        true
    }

    /// The conversation menu's Quote reply in the shown tab `tab`: the conversation's selection,
    /// as Copy gives it, quoted at the end of the message box, which takes the keyboard (from the
    /// Session panel and from Find). The box's mode and the draft's start stay as they were: a
    /// draft that starts with `!` outside shell mode keeps it as text. False when nothing is
    /// selected or the box cannot take it.
    pub(in crate::view) fn chat_quote(&mut self, tab: u64) -> bool {
        if self.tabs.active != Some(tab) {
            return false;
        }
        let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) else { return false };
        let Some(selection) = pane.ui.selected_text() else { return false };
        if !pane.chat.quote(&selection) {
            return false;
        }
        self.clear_session_text_focus();
        self.blur_chat_find();
        self.chat_draft_changed(false);
        true
    }

    pub fn chat_active(&self) -> bool {
        self.tabs.shown().and_then(|tab| tab.pane.as_ref()).is_some_and(|pane| pane.chat.enabled)
    }

    pub fn chat_takes_input(&self) -> bool {
        self.tabs
            .shown()
            .and_then(|tab| tab.pane.as_ref())
            .is_some_and(|pane| pane.chat.enabled && !pane.chat.focused_drawer())
    }

    pub fn set_chat_layout(&mut self, enabled: bool) {
        let Some(id) = self.tabs.active else { return };
        let now = Instant::now();
        if let Some(st) = self.tabs.get_mut(id).and_then(|t| t.stream.as_mut()) {
            st.switch_when_idle = false;
        }
        if !enabled && !self.layout_may_move(id, now) {
            return;
        }
        self.apply_chat_layout(id, enabled, now);
    }

    pub(crate) fn apply_chat_layout(&mut self, id: u64, enabled: bool, now: Instant) -> bool {
        if self.tabs.get(id).and_then(|t| t.pane.as_ref()).is_none_or(|p| p.chat.enabled == enabled) {
            return false;
        }
        if !enabled && !self.move_for_layout(id, false, now) {
            return false;
        }
        self.set_tab_chat(id, enabled);
        if self.tabs.active == Some(id) {
            let changed = self.win_file.chat_default != enabled;
            self.win_file.chat_default = enabled;
            if changed {
                let view = if enabled { "Chat" } else { "Terminal" };
                self.toast(format!("New tabs now open in {view}"), now);
            }
        }
        self.save_window();
        if enabled {
            self.move_for_layout(id, true, now);
        }
        true
    }

    /// Switches only the shown tab between Chat and the terminal, leaving the saved default
    /// alone. True when it changed.
    #[cfg(test)]
    pub fn set_shown_tab_chat(&mut self, enabled: bool) -> bool {
        self.tabs.active.is_some_and(|id| self.set_tab_chat(id, enabled))
    }

    /// Switches tab `id`, shown or not, between Chat and the terminal, leaving the saved default
    /// alone. True when it changed.
    pub(crate) fn set_tab_chat(&mut self, id: u64, enabled: bool) -> bool {
        let shown = self.tabs.active == Some(id);
        if shown {
            self.clear_session_text_focus();
        }
        let window_focused = shown && self.window_focused;
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        if tab.pane.as_ref().is_none_or(|pane| pane.chat.enabled == enabled) {
            return false;
        }
        // Chat's drawer opens on the tab's own pane: a shell pane that had the keyboard loses it,
        // and gets it back with the terminal layout. Programs that asked are told, as on a click.
        let before = tab.focused_pane();
        tab.focused_term_mut().stop_pointer();
        if let Some(pane) = &mut tab.pane {
            pane.chat.layout_notice = None;
            pane.chat.mcp_warning = None;
            pane.chat.enabled = enabled;
            pane.chat.details.hide_scrollbar();
            // Chat's drawer starts on Claude's terminal each time.
            pane.chat.drawer_back_to_claude();
        }
        let after = tab.focused_pane();
        if window_focused && before != after {
            for (id, on) in [(before, false), (after, true)] {
                if let Some(t) = tab.term_of(id)
                    && let Some(b) = mdshared_term::input::encode_focus(on, &t.screen.modes())
                {
                    t.write(&b);
                }
            }
        }
        if let Some(pane) = &mut tab.pane {
            pane.chat.drawer_focus = false;
            pane.chat.release_shell_keys();
            pane.chat.resizing = None;
            pane.chat.commands.open = false;
            pane.chat.recall.cancel_load();
            pane.chat.interrupt_layout();
            if enabled {
                pane.ui.chat_conversation(&mut pane.model);
            } else {
                tab.chat_anchor = pane.pinned_id().and_then(|sid| pane.ui.anchor(sid));
                pane.ui.set_chat(false);
            }
        }
        true
    }

    pub fn chat_input_tick(&mut self, cx: &mut Cx<'_, Msg>) {
        let active = self.tabs.active;
        let now = cx.now();
        if crate::keytrace::time("stream", || self.drain_stream_tabs(now)) {
            cx.request_redraw_all();
        }
        if let Some(at) = self.stream_wake_at() {
            cx.wake_at(at.max(now));
        }
        let pending = self.tabs.list.iter().any(Self::has_chat_work);
        // A transcript worker or timer may beat the PTY wake; check the latest screen before writing.
        if pending {
            let woke = self.pump_terms();
            if woke.output || woke.strip || woke.all {
                cx.request_redraw_all();
            }
        }
        let minimized = cx.window().is_minimized() == Some(true);
        if !minimized && self.offer_noticed_copy() {
            cx.request_redraw_all();
        }
        let window_allows_writes = self.chat_window_allows_writes(minimized);
        let only_minimized = minimized && self.chat_window_allows_writes(false);
        let shown_reader = !minimized && self.session_visible(cx.size().0);
        if self.progress_chat_tabs_with_reader(now, window_allows_writes, only_minimized, shown_reader, !minimized) {
            cx.request_redraw_all();
        }
        if self.handover_reads_tick_in(now, window_allows_writes, only_minimized) {
            cx.request_redraw_all();
        }
        if self.cli_rename_tick(now, window_allows_writes) {
            cx.request_redraw_all();
        }
        if self.in_place_tick_in(now, window_allows_writes) {
            cx.request_redraw_all();
        }
        self.alert_waiting_handovers(cx);
        if self.cli_rename_waiting() || self.in_place_waiting() {
            cx.wake_at(now + SUBMISSION_POLL);
        }
        // A usage limit's continue: before the goal, whose reminder it holds or releases.
        let (limit_changed, limit_next) = self.limit_tick(now, window_allows_writes);
        if limit_changed {
            cx.request_redraw_all();
        }
        if let Some(at) = limit_next {
            cx.wake_at(at);
        }
        // After the rename and the handover, which both go before a goal's reminder. At the
        // goal's own pace, not on every tick (a look reads the transcript and the account's
        // settings), except while a reminder or a cleared goal's notice is on its way.
        if self.goal_due(now) {
            self.goal_next = Some(now + super::goal::POLL);
            if self.goal_tick(now, window_allows_writes) {
                cx.request_redraw_all();
            }
        }
        // As the handover it is for, it does not wait for a minimized window.
        if self.rollover_ask_tick(now, window_allows_writes || only_minimized) {
            cx.request_redraw_all();
        }
        if self.rollover_asking() {
            cx.wake_at(now + super::goal::POLL);
        }
        if self.goal_waiting() {
            cx.wake_at(self.goal_next.filter(|at| *at > now).unwrap_or(now + super::goal::POLL));
        }
        for tab in &self.tabs.list {
            let Some(pane) = &tab.pane else { continue };
            if Self::has_chat_work(tab) || Some(tab.id) == active && pane.chat.enabled && pane.chat.commands.loading() {
                cx.wake_at(now + SUBMISSION_POLL);
            } else if tab.watches_rename_notice(now) && (Some(tab.id) != active || !shown_reader) {
                cx.wake_at(pane.next.filter(|at| *at > now).unwrap_or(now + RENAME_NOTICE_POLL));
            } else if !minimized && Some(tab.id) != active && tab.stream.is_none() && tab.working(false) {
                cx.wake_at(pane.mark_next.filter(|at| *at > now).unwrap_or(now + MARK_POLL));
            }
            if let Some(deadline) = submission::stage_deadline(&pane.chat, now) {
                cx.wake_at(deadline);
            }
            // The gate reads the screen's rest: look again when the quiet time is up.
            if Some(tab.id) == active
                && pane.chat.enabled
                && let Some(settled) = pane.chat.next_settle(now)
            {
                cx.wake_at(settled);
            }
        }
    }

    pub(super) fn chat_window_allows_writes(&self, minimized: bool) -> bool {
        !minimized && self.nothing_over() && !self.picture_overlay()
    }

    #[cfg(test)]
    pub(super) fn progress_chat_tabs(&mut self, now: Instant, window_allows_writes: bool) -> bool {
        self.progress_chat_tabs_with_reader(now, window_allows_writes, false, true, true)
    }

    /// Starts the calls that ask Claude Code what a silent tab does (`cli_state`).
    fn ask_cli_states(&mut self) {
        for at in 0..self.tabs.list.len() {
            if !self.tabs.list[at].pane.as_ref().is_some_and(|pane| pane.chat.cli_state.unasked()) {
                continue;
            }
            let wake = self.wake_fn();
            let tab = &mut self.tabs.list[at];
            let Some(state) = tab.pane.as_mut().map(|pane| &mut pane.chat.cli_state) else { continue };
            let account = tab.account.as_ref().and_then(|slug| self.config.accounts.iter().find(|a| a.slug == *slug));
            match (account, &tab.session) {
                (Some(account), Some(session)) => state.start(account.clone(), session.clone(), wake),
                _ => state.answered(None),
            }
        }
    }

    /// `mark_reads`: the window is not minimized, so hidden tabs' turning marks are seen.
    /// `only_minimized`: that alone keeps the window from taking writes.
    pub(super) fn progress_chat_tabs_with_reader(
        &mut self,
        now: Instant,
        window_allows_writes: bool,
        only_minimized: bool,
        shown_reader: bool,
        mark_reads: bool,
    ) -> bool {
        self.release_automatic(now, window_allows_writes, only_minimized);
        let active = self.tabs.active;
        let menus_off = !self.config.chat.answer_menus;
        let asks_cli = !cfg!(test) && !self.source.is_demo();
        let mut redraw = false;
        let mut followed = false;
        for tab in &mut self.tabs.list {
            let shown = Some(tab.id) == active;

            if let Some(pane) = &mut tab.pane
                && let Some((_, until)) = pane.chat.layout_notice.as_mut()
            {
                if now >= *until {
                    pane.chat.layout_notice = None;
                    redraw |= shown;
                } else if shown && *until > now + crate::stream_tab::LAYOUT_NOTICE {
                    // Set while hidden: its time starts now that it is seen.
                    *until = now + crate::stream_tab::LAYOUT_NOTICE;
                }
            }
            if tab.stream.is_some() {
                // A stream tab has no screen to read and no terminal to write: `drain_stream_tabs`.
                continue;
            }
            if let Some(pane) = &mut tab.pane {
                pane.chat.menus_off = menus_off;
            }
            let work = Self::has_chat_work(tab);
            let notice = tab.watches_rename_notice(now);
            // A running or waiting goal reads a hidden tab's turn end and gate once a second, as
            // does the rollover's ask for the agent's note.
            let goal = tab.goal_watches()
                || tab.rollover_watches()
                || super::limit_wait::watches(tab, self.config.chat.continue_after_limit);
            if !shown && !work && !notice && !goal {
                // A hidden tab's mark turns on what its records said when last read (otherwise
                // every 30 s, `memory_due`): while it turns they are read every few seconds, so
                // background work a turn started is known when it ends, and its end soon after.
                if mark_reads
                    && tab.working(false)
                    && tab.pane.as_ref().is_some_and(|p| p.mark_next.is_none_or(|at| at <= now))
                {
                    let before = tab.busy(false);
                    followed |= super::goal::refresh_for_memory(tab, now);
                    if let Some(pane) = tab.pane.as_mut() {
                        pane.mark_next = Some(now + MARK_POLL);
                    }
                    redraw |= before != tab.busy(false);
                }
                continue;
            }
            let Some(pane) = &mut tab.pane else { continue };
            let collected = if (!shown || !shown_reader) && (work || notice || goal) {
                if pane.next.is_none_or(|at| at <= now) {
                    pane.model.poll();
                    let pace = if work {
                        SUBMISSION_POLL
                    } else if goal {
                        super::goal::POLL
                    } else {
                        RENAME_NOTICE_POLL
                    };
                    pane.next = Some(now + pace);
                }
                pane.model.collect()
            } else {
                false
            };
            redraw |= tab.expire_rename_notice();
            redraw |= tab.release_rename_left(now);
            if !shown && !work && !goal {
                continue;
            }
            let pane = tab.pane.as_mut().unwrap();
            if tab.goal_sending.is_some()
                && pane.chat.goal_echo_pending()
                && tab.goal.as_ref().is_some_and(|g| {
                    let minutes = self.config.chat.goal_wait_minutes;
                    // Nudges turned off with one on its way: a nudge about background work, or a
                    // waiting check no longer due.
                    if g.background_due() {
                        minutes == 0
                    } else {
                        matches!(g.status, claude_switch_core::goal::Status::Waiting(_))
                            && !g.waiting_due(minutes, super::goal::monitor_may_wake(pane), super::goal::wall_now(now))
                    }
                })
            {
                pane.chat.cancel_goal_echo(now);
                tab.goal_sending = None;
            }
            let chat = &mut pane.chat;
            chat.agent_box = pane.model.agent.is_some();
            if pane.model.error.is_some() {
                chat.invalidate(&pane.model.chat);
            } else if pane.model.session_id().is_some() {
                chat.observe(&pane.model.chat, now);
            }
            if !chat.enabled
                && tab.cli_rename.is_none()
                && chat.handover_read.is_none()
                && chat.question_notice().is_none()
                && !chat.managed_rename_in_flight()
                && !chat.goal_withdrawing()
                && chat.job_clear.is_none()
            {
                // The tab shows the terminal: Chat does nothing more, but a goal still reads when
                // the screen settles, so a turn end's bell is let go as in Chat (an idle input, or
                // the next record after it was noted).
                // Session view shows the same agents, so the terminal's agent list is read here too:
                // without it an agent the list shows running read "Unknown" once its transcript went
                // quiet (owner, 2026-12-16).
                redraw |= super::question::sync_listed(pane, &tab.term) && shown;
                let chat = &mut pane.chat;
                if goal {
                    chat.settle_hidden(&pane.model.chat, &tab.term, &tab.program_title, now);
                }
                continue;
            }
            // A permission prompt taller than the closed drawer's terminal gets rows to be drawn whole.
            let room = chat.make_room(&mut tab.term, now);
            let reported = chat.observe_cli(&pane.model.chat, &tab.term.screen, now);
            let catalog = chat.commands.collect() | chat.popups.collect();
            let suggested = shown && chat.popups.read_next_prompt(&tab.term.screen);
            // The card first: the gate asks it whether it answers the pending call's menu.
            let card = chat.sync_question(&pane.model, &pane.cwd, &tab.term.screen);
            // What the terminal's agent list says about the agents, for every place they show.
            let card = card | super::question::sync_listed(pane, &tab.term);
            let chat = &mut pane.chat;
            let idle = chat.screen_idle(&tab.term, now);
            let asks = chat.screen_asks(&tab.term.screen);
            chat.settle(idle, super::submission::screen::working(&tab.term.screen), asks, now);
            let queued = chat.reconcile_queued(&pane.model, idle, now);
            let answered = chat.cli_state.collect();
            let decision = chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now);
            // Before Chat says that Claude Code may be waiting, Claude Code is asked; the call
            // starts below.
            let ask = asks_cli && decision.1 == Some(super::Reason::Tool) && tab.session.is_some();
            let decision = if ask && chat.cli_state.ask(chat.last_output, now) {
                chat.decision(&pane.model.chat, &tab.term, &tab.program_title, now)
            } else {
                decision
            };
            if chat.last_gate.is_some_and(|gate| gate != super::Gate::Ready) && decision.0 == super::Gate::Ready {
                chat.layout_notice = None;
            }
            // An ended program has no queue left: its bubbles (and the poll for them) end too.
            let queued = queued | (decision.0 == super::Gate::Ended && chat.forget_queued());
            let tool = decision.1 == Some(super::Reason::Tool) && chat.reason != Some(super::Reason::Tool);
            chat.set_selection(pane.ui.has_selection());
            let reacted = chat.react_at(decision.1, now);
            let running = chat.turn_running();
            chat.resting_at_gate = decision.0 == super::Gate::Running && chat.screen_resting(&tab.term, now);
            let changed = card | reacted | answered | (chat.last_gate.replace(decision.0) != Some(decision.0));
            let changed = changed || running != chat.turn_running();
            let changed = changed
                | super::screen_context::observe(chat, &pane.model, &tab.term.screen)
                | super::terminal_card::observe(chat, &tab.term.screen);
            let may_write = window_allows_writes && (!shown || !chat.drawer_focus);
            let recalled = !chat.locked()
                && chat.recall.advance(&mut chat.editor, &pane.model, shown && may_write && !chat.commands.open);
            // The decision once per tick: the steps reuse it while nothing changed what it reads
            // (a reaction that changed the reason, or a recall into the box, decides afresh).
            let decided = (!reacted && !recalled).then_some(decision);
            let advanced =
                Self::advance_submission_in_tab(tab, now, may_write, window_allows_writes, only_minimized, decided);
            // A panel command was entered (or given up): the drawer it opened gets the keyboard.
            let advanced = advanced
                | tab.pane.as_mut().is_some_and(|pane| {
                    let chat = &mut pane.chat;
                    let done = chat.focus_after_command && !chat.command_in_flight() && !chat.enter_only();
                    if done {
                        // Refused or given up on the way: the keyboard stays in Chat.
                        chat.focus_after_command = false;
                        chat.drawer_focus = chat.drawer != super::Drawer::Closed && chat.error.is_none();
                    }
                    done
                });
            tab.stop_hidden_shell_pointers();
            if tool {
                // Chat says Claude Code may be waiting and cannot show why: keep what it read.
                super::screen_report::save(tab, now, super::Reason::Tool.label());
            }
            redraw |= shown
                && (changed || catalog || suggested || reported || advanced || collected || recalled || queued || room);
        }
        if asks_cli {
            self.ask_cli_states();
        }
        let mut paired = Vec::new();
        for tab in &mut self.tabs.list {
            let Some(pane) = &mut tab.pane else { continue };
            let session = pane.pinned_id().map(str::to_owned);
            pane.chat.pair_pastes(&pane.model, session.as_deref());
            let found = pane.chat.take_paired_pastes();
            if !found.is_empty() {
                paired.push((Some(tab.id) == active, session, found));
            }
        }
        for (shown, session, found) in paired {
            if self.record_pastes(session.as_deref(), found) && shown {
                redraw = true;
            }
        }
        if followed {
            // A hidden tab went on in another session: the list shows it so (as in `memory_due`).
            self.rebuild_view();
            redraw = true;
        }
        redraw
    }

    pub(super) fn has_chat_work(tab: &Tab) -> bool {
        tab.pane.as_ref().is_some_and(|pane| {
            // An in-place handover runs in its tab wherever that tab is, and one that stopped
            // after its `/clear` waits there for the new session: a tab behind is read and its
            // gate driven as the one in front is.
            tab.in_place.is_some()
                || tab.auto.late_compact.is_some()
                || tab.handover_offer.as_ref().is_some_and(|offer| offer.put.is_none())
                || tab.cli_rename.is_some()
                || pane.chat.job_clear.is_some()
                || pane.chat.managed_rename_in_flight()
                || pane.chat.goal_withdrawing()
                || pane.chat.handover_read.is_some()
                || pane.chat.question_notice().is_some()
                || pane.chat.enabled
                    && (pane.chat.queue.is_some()
                        || !pane.chat.outbox.is_empty()
                        || pane.chat.waiting().is_some()
                        || pane.chat.command_in_flight()
                        || !pane.chat.queued.is_empty())
        })
    }

    pub(in crate::view) fn arm_chat_tick(&self, cx: &mut Cx<'_, Msg>) {
        let listing = self.tabs.shown().and_then(|t| t.pane.as_ref()).is_some_and(|p| p.chat.popups.loading_files());
        if listing || self.tabs.list.iter().any(Self::has_chat_work) {
            cx.wake_at(cx.now() + SUBMISSION_POLL);
        }
    }

    pub fn chat_clipboard_tick(&mut self, cx: &mut Cx<'_, Msg>) {
        let now = Instant::now();
        let (poll, report) = clipboard::restore_tick(now);
        match poll {
            clipboard::RestorePoll::Wait(at) => cx.wake_at(at),
            clipboard::RestorePoll::Done { .. } => cx.request_redraw_all(),
            clipboard::RestorePoll::Idle => {}
        }
        if let Some(report) = report {
            self.report_clipboard_failure(&report, now);
        }
        for pane in self.tabs.list.iter_mut().filter_map(|tab| tab.pane.as_mut()) {
            if pane.chat.collect_pictures() {
                cx.request_redraw_all();
            }
        }
    }

    pub(super) fn report_clipboard_failure(&mut self, report: &clipboard::RestoreReport, now: Instant) {
        let tab_exists = self
            .tabs
            .list
            .iter()
            .filter_map(|tab| tab.pane.as_ref())
            .any(|pane| pane.chat.clipboard_restore.same_tab(report));
        if !tab_exists {
            self.toast(clipboard::RESTORE_FAILED.into(), now);
        }
    }

    /// End an active Alt+V wait first, then give the clipboard its bounded restore window.
    pub fn finish_chat_clipboard(&mut self) -> bool {
        for pane in self.tabs.list.iter_mut().filter_map(|tab| tab.pane.as_mut()) {
            if pane.chat.image_wait.is_some() {
                pane.chat.interrupt_staging();
            }
        }
        clipboard::shutdown()
    }

    /// A key over Chat is either for the editor or for the explicitly focused drawer.
    pub fn chat_key(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) -> bool {
        if !self.chat_active() || !self.nothing_over() || self.picture_overlay() {
            return false;
        }
        let mods = k.mods;
        // Reuse the app's already-reserved pane shortcut; no new chord steals PTY input.
        if crate::termkeys::shortcut(k.name.as_ref().unwrap_or(&KeyName::Escape), mods)
            == Some(crate::actions::SESSION_VIEW)
        {
            self.chat_control(cx, Control::Drawer);
            return true;
        }
        if !self.chat_takes_input() {
            return false;
        }
        // Before the message box, which takes every key it is given (Ctrl+Shift+F once did nothing).
        if self.chat_find_key(k) {
            return true;
        }
        // Keys typed for a shell Claude Code took the drawer from go nowhere, Enter above all.
        if self.tabs.shown_mut().and_then(|t| t.pane.as_mut()).is_some_and(|pane| pane.chat.hold_shell_key()) {
            return true;
        }
        if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) {
            pane.chat.typed_at = Some(cx.now());
        }
        if let Some(name) = k.name.as_ref()
            && let Some(tab) = self.tabs.shown_mut()
            && super::question::key(tab, cx.now(), name, mods, k.text.as_deref())
        {
            self.arm_chat_tick(cx);
            return true;
        }
        // Ctrl+C over a selection in a question's preview copies it (plain text).
        if matches!(k.name, Some(KeyName::Char('c' | 'C')))
            && mods.ctrl
            && !mods.alt
            && let Some(text) = self
                .tabs
                .shown()
                .and_then(|t| t.pane.as_ref())
                .and_then(|pane| pane.chat.question.previews.copy_text(true))
        {
            platform::set_clipboard_text(&text);
            return true;
        }
        if let Some(name) = k.name.as_ref()
            && let Some(pane) = self.tabs.shown().and_then(|t| t.pane.as_ref())
            && pane.copy_conversation(name, mods, platform::set_clipboard_text)
        {
            return true;
        }
        // A card stands where the composer is: the hidden draft takes no keys, and Enter sends
        // nothing. The card's own field takes them once it was clicked (above). Escape does what
        // the card's own "Esc to …" button does, under the same checks, while the card offers it.
        if self.tabs.shown().and_then(|t| t.pane.as_ref()).is_some_and(|p| p.chat.question.docked()) {
            match docked_key(&self.hits, k.name.as_ref(), mods) {
                Docked::Escape => self.chat_control(cx, Control::Question(super::question::Hit::Escape)),
                Docked::TypedAway => {
                    if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) {
                        pane.chat.question.note_typed_away();
                    }
                }
                Docked::Nothing => {}
            }
            return true;
        }
        if mods.none()
            && let Some(key) = k.name.as_ref()
            && self.chat_picker_key(cx, key)
        {
            return true;
        }
        if let Some(key) = k.name.as_ref()
            && let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut())
            && pane.chat.popup_key(&pane.model, key, mods, k.text.as_deref())
        {
            return true;
        }
        if self.chat_box_key(k) {
            self.chat_control(cx, Control::Send);
        }
        true
    }

    /// A key for the message box itself (`Chat::box_key`) and what follows a change of the draft.
    /// True when it is Enter to send, which the caller does. Undo and redo bring a draft back as
    /// it was: one that starts with `!` keeps it as text and shell mode stays as it is.
    pub(super) fn chat_box_key(&mut self, k: &KeyPress) -> bool {
        self.clear_session_text_focus();
        let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) else { return false };
        let (changed, shell) = match pane.chat.box_key(&pane.model, k) {
            BoxKey::Send => return true,
            BoxKey::Other => (false, true),
            key @ (BoxKey::Field(changed) | BoxKey::Restored(changed)) => {
                // Typing, deleting, moving the caret or the selection: the field alone is drawn
                // when that is all that changed (`typing::KeyFrame::Field`).
                self.typing.frame = crate::typing::KeyFrame::Field;
                (changed, matches!(key, BoxKey::Field(_)))
            }
        };
        if changed {
            self.chat_draft_changed(shell);
        }
        false
    }

    /// Ctrl+Shift+F (Command+F on a Mac) while the conversation has the keyboard: search in the
    /// conversation. While the drawer has it the key goes on to the drawer's terminal, whose bar
    /// opens instead.
    pub(crate) fn chat_find_key(&mut self, k: &KeyPress) -> bool {
        let Some(name) = k.name.as_ref() else { return false };
        if !crate::termkeys::is_find(name, k.mods) || !self.chat_active() || !self.chat_takes_input() {
            return false;
        }
        self.open_find();
        true
    }

    pub fn chat_text(&mut self, cx: &mut Cx<'_, Msg>, text: &str) -> bool {
        if !self.chat_takes_input() {
            return false;
        }
        let pane = self.tabs.shown_mut().unwrap().pane.as_mut().unwrap();
        let chat = &mut pane.chat;
        if chat.hold_shell_key() {
            return true;
        }
        chat.typed_at = Some(cx.now());
        if super::question::text(chat, &pane.model, cx.now(), text) {
            return true;
        }
        if chat.question.docked() {
            // Typing goes nowhere while a card stands in the composer's place: said once.
            chat.question.note_typed_away();
            return true;
        }
        if chat.popup_text(text) {
            return true;
        }
        if chat.shell_key(text) {
            return true;
        }
        if !chat.editor_locked() {
            chat.insert_text(text);
            self.chat_editor_changed();
            self.typing.frame = crate::typing::KeyFrame::Field;
        }
        true
    }

    /// Maps a card text-field target to its [`FieldId`], if `target` is one.
    pub(crate) fn question_field_id(target: Target) -> Option<crate::fieldmouse::FieldId> {
        match target {
            Target::Chat(Control::Question(super::question::Hit::Field)) => Some(crate::fieldmouse::FieldId::Question),
            Target::Chat(Control::Question(super::question::Hit::FormField(qi))) => {
                Some(crate::fieldmouse::FieldId::QuestionForm(qi))
            }
            _ => None,
        }
    }

    /// Whether `target` is an answer field of the question or permission card.
    pub(crate) fn is_question_field(target: Target) -> bool {
        Self::question_field_id(target).is_some()
    }

    /// The card's answer field and where it was last drawn, while the card is shown.
    pub(crate) fn question_field_parts(&mut self) -> Option<(&mut TextField, Option<FieldHit>)> {
        let chat = &mut self.tabs.shown_mut()?.pane.as_mut()?.chat;
        (chat.enabled && chat.question.visible()).then(|| chat.question.field_parts()).filter(|(_, hit)| hit.is_some())
    }

    /// Question `qi`'s "Other" text field and where it was last drawn, while the form card is shown.
    pub(crate) fn question_form_field_parts(&mut self, qi: usize) -> Option<(&mut TextField, Option<FieldHit>)> {
        let chat = &mut self.tabs.shown_mut()?.pane.as_mut()?.chat;
        (chat.enabled && chat.question.visible())
            .then(|| chat.question.form_field_parts(qi))
            .flatten()
            .filter(|(_, hit)| hit.is_some())
    }

    /// The answer field of the shown card has the keyboard.
    pub(crate) fn question_focused(&self) -> bool {
        let Some(pane) = self.tabs.shown().and_then(|tab| tab.pane.as_ref()) else { return false };
        self.terminal_shown()
            && self.nothing_over()
            && !self.usage.popup.open
            && !self.picture_overlay()
            && self.chat_takes_input()
            && pane.chat.question.visible()
            && pane.chat.question.focus
    }

    /// Which card text field currently has the keyboard.
    pub(crate) fn focused_question_field(&self) -> Option<crate::fieldmouse::FieldId> {
        let pane = self.tabs.shown()?.pane.as_ref()?;
        if !pane.chat.question.focus {
            return None;
        }
        Some(match pane.chat.question.form.active_field {
            Some(qi) => crate::fieldmouse::FieldId::QuestionForm(qi),
            None => crate::fieldmouse::FieldId::Question,
        })
    }

    /// Gives the shown card's answer field or a question's "Other" field the keyboard.
    pub(crate) fn focus_question_field(&mut self, qi: Option<usize>) {
        if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
            pane.chat.focus_question_field(qi);
        }
    }

    /// True while a card's text field is blocked by the new-card half-second cooldown.
    pub(crate) fn question_field_cooling(&mut self, now: Instant) -> bool {
        let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) else { return false };
        let card = &mut pane.chat.question;
        card.expire_cooldown(now);
        if card.is_cooling(now) {
            card.cooling_notice = true;
            return true;
        }
        false
    }

    /// The answer field's text changed through its menu.
    pub(crate) fn question_field_edited(&mut self) {
        if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
            pane.chat.question.field_edited();
        }
    }

    /// Question `qi`'s "Other" field changed through its menu.
    pub(crate) fn question_form_field_edited(&mut self, qi: usize) {
        if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
            pane.chat.question.form_field_edited(qi, &pane.model);
        }
    }

    /// Input to the tab's own terminal; keys for a shell pane beside it are not Claude's.
    pub fn note_chat_terminal_input(&mut self) {
        let Some(tab) = self.tabs.shown_mut() else { return };
        if tab.focused_pane() != crate::panes::MAIN {
            // A shell in Chat's drawer: its keys are no input to Claude, but they keep the
            // keyboard from going to Claude's terminal by itself, and its view follows the cursor.
            let shell = tab.drawer_shell().is_some();
            if let Some(pane) = tab.pane.as_mut().filter(|_| shell) {
                pane.chat.note_shell_input(Instant::now());
            }
            return;
        }
        if let Some(pane) = tab.pane.as_mut() {
            pane.note_terminal_input();
        }
    }

    /// Cancel automatic approval even when a key stays in Switch instead of going to Claude.
    pub(crate) fn disarm_shown_handover_read(&mut self) {
        if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
            super::question::disarm_handover_read(&mut pane.chat, "the user pressed a terminal key or Escape");
        }
    }

    pub(crate) fn detail_scroll_press(&mut self, target: Option<Target>, x: f32, y: f32) -> bool {
        if target != Some(Target::Chat(Control::DetailScroll)) || self.picture_overlay() {
            return false;
        }
        let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) else { return false };
        let pressed = pane.chat.details.scroll_press(x, y);
        if pressed {
            // The press housekeeping of `chat_press`, without moving focus: no popup stays open.
            pane.chat.commands.open = false;
            pane.chat.popups.close();
            pane.chat.question.previews.unselect();
        }
        pressed
    }

    pub(crate) fn chat_press_at(
        &mut self,
        target: Option<Target>,
        x: f32,
        y: f32,
        clicks: u32,
        mods: Mods,
        now: Instant,
    ) -> bool {
        if !self.chat_active() || self.picture_overlay() {
            return false;
        }
        let Some(tab) = self.tabs.shown_mut() else { return false };
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.recall.cancel_load();
        // A click says where the keyboard goes: keys held for a shell are let go.
        chat.release_shell_keys();
        use super::question::Hit as Q;
        if !matches!(target, Some(Target::Chat(Control::Question(Q::Preview(_) | Q::CopyPreview(_))))) {
            chat.question.previews.unselect();
        }
        if !matches!(
            target,
            Some(Target::Chat(
                Control::Editor
                    | Control::Commands
                    | Control::Suggestion(_)
                    | Control::Argument(_, _)
                    | Control::PinCommand(_)
                    | Control::CommandBackground
                    | Control::Send
            ))
        ) {
            chat.commands.open = false;
        }
        if !matches!(target, Some(Target::Chat(Control::Editor | Control::Popup(_) | Control::CommandBackground))) {
            chat.popups.close();
        }
        chat.drawer_focus = target == Some(Target::Terminal);
        let on_card = matches!(target, Some(Target::Chat(Control::Question(_))));
        chat.question.focus &= on_card;
        if !chat.question.focus {
            chat.question.form.active_field = None;
        }
        if !on_card {
            chat.question.focus_target = None;
            chat.question.focus_notice = false;
        }
        match target {
            Some(Target::Chat(Control::Grip)) => {
                chat.resizing = Some((y, chat.layout.drawer.h));
                chat.drawer_focus = true;
                super::terminal_card::keep(chat);
                true
            }
            Some(Target::Chat(Control::Editor)) => {
                let (x, y) = chat.editor_point(x, y);
                chat.editor_words = None;
                if clicks >= 3 {
                    // The whole draft: a drag after it has nothing more to take.
                    chat.editor.select_all();
                } else if clicks == 2 {
                    chat.editor.word_at(x, y);
                    chat.editor_words = Some(chat.editor.selection());
                    chat.editor_drag = true;
                } else {
                    chat.editor.point(x, y, mods.shift);
                    chat.editor_drag = true;
                }
                true
            }
            Some(Target::Chat(Control::CommandBackground)) => true,
            Some(Target::Chat(Control::Question(super::question::Hit::Preview(qi)))) => {
                chat.question.previews.press_for(qi, x, y);
                self.clear_session_text_focus();
                true
            }
            // The answer field places its caret and selects as the app's other fields do.
            Some(t) if Self::is_question_field(t) => {
                chat.question.expire_cooldown(now);
                if chat.question.is_cooling(now) {
                    chat.question.cooling_notice = true;
                    chat.question.focus = false;
                    chat.question.form.active_field = None;
                    self.pressed = None;
                    self.chat_press_subject = None;
                    return true;
                }
                self.field_press(x, y, mods, now);
                true
            }
            Some(Target::Chat(Control::Question(hit))) => {
                chat.question.expire_cooldown(now);
                if chat.question.press_blocked_by_cooldown(hit, now) {
                    chat.question.cooling_notice = true;
                    self.pressed = None;
                    self.chat_press_subject = None;
                    return true;
                }
                self.chat_press_subject = target.and_then(|target| self.chat_subject(target));
                self.pressed = target;
                true
            }
            Some(Target::Chat(_)) => {
                self.chat_press_subject = target.and_then(|target| self.chat_subject(target));
                self.pressed = target;
                true
            }
            _ => false,
        }
    }

    pub fn chat_move(&mut self, x: f32, y: f32) -> Option<bool> {
        if self.picture_overlay() || !self.nothing_over() {
            return None;
        }
        let chat = &mut self.tabs.shown_mut()?.pane.as_mut()?.chat;
        if let Some(changed) = chat.details.drag_to(y) {
            return Some(changed);
        }
        if !chat.enabled {
            return None;
        }
        if chat.resize_drawer(y) {
            return Some(true);
        }
        if chat.editor_drag {
            return Some(chat.editor_drag_to(x, y));
        }
        if chat.question.previews.drag_to(x, y) {
            return Some(true);
        }
        if chat.commands.open && chat.layout.suggestions.contains(x, y) {
            return Some(false);
        }
        None
    }

    pub fn chat_end_drag(&mut self, point: Option<(f32, f32)>) -> bool {
        self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()).is_some_and(|pane| pane.chat.end_drag(point))
    }

    pub fn chat_wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) else { return false };
        let chat = &mut pane.chat;
        if !chat.enabled {
            return false;
        }
        if chat.commands.open && chat.layout.suggestions.contains(x, y) {
            chat.commands.step(&chat.editor.text, &self.win_file.chat_pins, dy < 0.0);
        } else if chat.popups.open.is_some() && chat.layout.suggestions.contains(x, y) {
            let count = chat.popup_items(&pane.model).map_or(0, |(_, items)| items.len());
            chat.popups.step(count, dy < 0.0);
        } else if chat.question_wheel(x, y, dy) {
            // A permission prompt longer than its card scrolls.
        } else if chat.layout.editor.contains(x, y) && !chat.question.docked() {
            chat.editor.wheel(dy);
        } else if chat.layout.side.w > 0.0 && chat.layout.side.contains(x, y) {
            chat.details.wheel(dy);
        } else {
            return false;
        }
        true
    }

    pub(super) fn chat_subject(&self, target: Target) -> Option<(u64, Option<(u64, usize)>)> {
        self.tabs.shown().map(|tab| {
            let card = if matches!(target, Target::Chat(Control::Question(_))) {
                tab.pane.as_ref().and_then(|p| p.chat.question.painted_revision)
            } else {
                None
            };
            (tab.id, card)
        })
    }

    pub(crate) fn same_chat_press(&self, target: Target) -> bool {
        self.chat_press_subject.is_some() && self.chat_press_subject == self.chat_subject(target)
    }

    /// A sleeping tab's "Try again" or "Close tab" (`WakeNote`), for the tab shown.
    pub(crate) fn asleep_control(&mut self, control: Control, now: std::time::Instant) {
        let Some(id) = self.tabs.active else { return };
        match control {
            // The normal close: a split shell still running is asked about (review V3-N3).
            Control::CloseAsleep => self.ask_close_tab(id),
            Control::WakeAgain => self.retry_wake(id, now),
            _ => {}
        }
    }

    pub fn chat_control(&mut self, cx: &mut Cx<'_, Msg>, control: Control) {
        self.apply_chat_control(cx, control);
        self.sync_drawer_focus();
    }

    fn apply_chat_control(&mut self, cx: &mut Cx<'_, Msg>, control: Control) {
        match control {
            Control::Stop(generation, prompt) => {
                self.stop_conversation(cx, Some(crate::view::working::Turn(generation, prompt)));
                return;
            }
            Control::Detail(hit) => {
                if let Some(line) = self.detail_control(hit) {
                    self.chat_run_slash(cx, line.into(), false);
                }
                return;
            }
            Control::DrawerPane(id) => return self.pick_drawer_pane(id),
            Control::SideTab(side) => {
                if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
                    pane.chat.side = side;
                    pane.chat.side_picked = true;
                    pane.chat.details.reset_scroll();
                }
                return;
            }
            Control::Shells => {
                self.select_shell(None);
                return;
            }
            Control::Model | Control::Effort => return self.chat_choice_menu(control),
            Control::Goal => {
                // The row shows the usage limit's line in place of a missing goal's.
                if self.tabs.shown().is_some_and(|t| t.goal.is_some()) {
                    self.goal_menu();
                }
                return;
            }
            Control::GoalToggle => {
                self.goal_row_click();
                return self.arm_chat_tick(cx);
            }
            Control::Question(super::question::Hit::CopyPreview(qi)) => {
                let text = self.tabs.shown().and_then(|t| t.pane.as_ref()).and_then(|pane| {
                    let previews = &pane.chat.question.previews;
                    previews.copy_text_for(qi, true).or_else(|| previews.copy_text_for(qi, false))
                });
                if let Some(text) = text {
                    platform::set_clipboard_text(&text);
                }
                return;
            }
            Control::Question(hit) => {
                if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
                    super::question::note_user_answer(&mut pane.chat, hit);
                }
                // As Send: read the newest screen before matching the question on it.
                self.term_woke(cx);
                if let Some(tab) = self.tabs.shown_mut().filter(|tab| tab.pane.as_ref().is_some_and(|p| p.chat.enabled))
                {
                    super::question::press(tab, cx.now(), hit);
                }
                return self.arm_chat_tick(cx);
            }
            Control::OpenHandover(index) => return self.open_handover_source(index),
            Control::DismissHandover(since) => return self.dismiss_handover_card(since),
            Control::OpenStoppedHandover(since) => return self.open_stopped_handover(since),
            Control::RetryHandover(since) => {
                self.retry_stopped_handover(since);
                return self.arm_chat_tick(cx);
            }
            Control::HandoverTerminal => return self.show_handover_terminal(),
            Control::CancelHandover => {
                self.cancel_handover();
                return self.arm_chat_tick(cx);
            }
            Control::SendQueued => {
                // As Send: read the newest screen before the checks.
                self.term_woke(cx);
                if let Some(tab) = self.tabs.shown_mut().filter(|tab| tab.pane.as_ref().is_some_and(|p| p.chat.enabled))
                {
                    AppState::chat_send_queued(tab, cx.now());
                }
                return self.arm_chat_tick(cx);
            }
            Control::QueuedNow(n) | Control::QueuedCancel(n) => {
                let now = matches!(control, Control::QueuedNow(_));
                if let Some(tab) = self.tabs.shown_mut().filter(|tab| tab.stream.is_some()) {
                    super::stream::queued_action(tab, cx.now(), n, now);
                }
                return self.arm_chat_tick(cx);
            }
            Control::Mode => {
                // As Send: read the newest screen before the checks.
                self.term_woke(cx);
                if let Some(tab) = self.tabs.shown_mut().filter(|tab| tab.pane.as_ref().is_some_and(|p| p.chat.enabled))
                {
                    AppState::chat_mode(tab, cx.now());
                }
                return self.arm_chat_tick(cx);
            }
            Control::Handover if self.handover_chip_dialog() => return,
            Control::Context | Control::Compact | Control::Handover | Control::Clear => {
                let line = chip_slash(control).unwrap_or_default();
                return self.chat_run_slash(cx, line.into(), false);
            }
            Control::Own(n) => {
                let Some(line) = self.config.chat.commands.get(n).filter(|c| !c.is_empty()).cloned() else { return };
                return self.chat_run_slash(cx, line, false);
            }
            Control::Commands | Control::Suggestion(_) | Control::Argument(_, _) | Control::PinCommand(_) => {
                return self.chat_picker_action(cx, control);
            }
            Control::Popup(i) => {
                if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) {
                    pane.chat.popup_choose(&pane.model, i);
                }
                return;
            }
            Control::NextPrompt => {
                if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) {
                    pane.chat.fill_next_prompt();
                }
                return;
            }
            Control::WakeAgain | Control::CloseAsleep => {
                self.asleep_control(control, cx.now());
                return;
            }
            Control::Start(start) => {
                if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.pane.as_mut()) {
                    pane.chat.start(start);
                }
                // As after typing: a command's name opens the list of commands.
                return self.chat_editor_changed();
            }
            _ => {}
        }
        if matches!(
            control,
            Control::Send
                | Control::Override
                | Control::SendNow
                | Control::PressEnter
                | Control::SendWithoutClipboardBackup
        ) {
            self.end_chat_recall();
            // Don't let a pre-click tick submit the queue before processing an explicit Send now.
            // Stop returned above through `stop_conversation`, which wakes the terminals itself.
            self.term_woke(cx);
        }
        let Some(tab) = self.tabs.shown_mut() else { return };
        let Some(pane) = &mut tab.pane else { return };
        let chat = &mut pane.chat;
        if !chat.enabled {
            return;
        }
        // A command goes through the command's checks and confirmations; one followed by more
        // lines (a skill and pasted notes) is then sent as a message (`submit_slash_kind`).
        if control == Control::Send && !chat.editor_locked() && chat.editor.text.trim_start().starts_with('/') {
            let line = chat.editor.text.clone();
            self.chat_run_slash(cx, line, true);
            return;
        }
        // Before sending an ordinary message into a cold, large context: hold the draft while the
        // idle handover offer is active so the user can choose Hand over or Continue here without
        // paying the full cache rewrite first.
        let check_idle = control == Control::Send && !chat.editor_locked() && !chat.shell_mode;
        if check_idle && let Some(notice) = self.idle_send_notice(cx.now()) {
            self.toast(notice.into(), cx.now());
            cx.request_redraw_all();
            return;
        }
        let Some(tab) = self.tabs.shown_mut() else { return };
        let Some(pane) = &mut tab.pane else { return };
        let chat = &mut pane.chat;
        match control {
            Control::Drawer => chat.toggle_drawer(),
            Control::Open if chat.drawer == Drawer::Closed => chat.open_drawer(),
            Control::Open => {
                chat.drawer_back_to_claude();
                chat.drawer_focus = true;
            }
            Control::Screen(hit) => super::terminal_card::press(chat, hit, cx.now()),
            // A window too narrow for the panel cannot show it: the click is not taken as a choice
            // that would keep the panel closed (or open) once the window is wide again.
            Control::Panel if !chat.layout.panel_room => {}
            Control::Panel => {
                // The user's own choice: it holds whatever the panel has to show.
                chat.side_choice = Some(chat.side_hidden);
                chat.side_hidden = !chat.side_hidden;
                if chat.side_hidden {
                    chat.side_reveal = false;
                }
            }
            Control::Remove(i) if i < chat.chips.len() && !chat.editor_locked() => {
                chat.remove_chip(i);
            }
            Control::Unpaste(i) if i < chat.card_count() && !chat.editor_locked() => {
                chat.unpaste(i);
            }
            Control::RemovePaste(i) if i < chat.card_count() && !chat.editor_locked() => {
                chat.remove_card(i);
            }
            Control::OpenPaste(i) => {
                if let Some((detail, text)) = chat.card_text(i) {
                    pane.ui.open_pasted(detail, text);
                }
            }
            Control::MoreChips => chat.chip_page = (chat.chip_page + 1) % chat.attachment_pages(),
            Control::ShellMode => {
                chat.leave_shell();
            }
            Control::Attach if !chat.locked() => self.chat_attach_menu(),
            Control::CancelSend => chat.stop_waiting(),
            Control::CancelPending(id) => chat.outbox.cancel(id),
            Control::SendWithoutClipboardBackup => Self::send_without_clipboard_backup(tab, cx.now()),
            Control::DismissClipboardNotice => chat.clipboard_restore.set_failed(false),
            Control::DismissUnwatched => chat.unwatched = false,
            Control::DismissMcpWarning => chat.mcp_warning = None,
            Control::SwitchMcpToTerminal if chat.mcp_warning.is_some() => self.set_chat_layout(false),
            Control::Send | Control::Override | Control::SendNow
                if control == Control::Send
                    || (control == Control::SendNow && chat.queue.is_some())
                    || (control == Control::Override
                        && chat.queue.is_none()
                        && chat.error == Some(submission::CHECK)) =>
            {
                // A message of the user's own leaves a goal running (owner, 2026-12-02); to a blocked
                // goal it is the answer, read from the transcript (`goal::Goal::step`).
                Self::chat_send(tab, cx.now(), control != Control::Send);
            }
            Control::PressEnter => Self::retry_enter(tab, cx.now()),
            _ => {}
        }
        self.arm_chat_tick(cx);
    }

    pub(super) fn end_chat_recall(&mut self) {
        // A pre-send tick can finish an older-history load; disarm it before refreshing the terminal.
        if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
            pane.chat.recall.end();
        }
    }

    pub(in crate::view) fn stop_conversation(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        expected: Option<crate::view::working::Turn>,
    ) {
        self.term_woke(cx);
        if !self.nothing_over() || self.picture_overlay() || self.usage.popup.open {
            return;
        }
        let Some(tab) = self.tabs.shown_mut() else { return };
        let Some(pane) = &mut tab.pane else { return };
        let info = &pane.model.chat;
        if pane.model.error.is_none()
            && expected.is_none_or(|key| key.0 == info.generation && Some(key.1) == info.prompt)
            && pane.chat.stop_ready(info, &tab.term, &tab.program_title, cx.now())
        {
            // One Stop path for the button and the working line: it also lets a queued draft
            // learn that the turn was interrupted (submission.rs).
            Self::chat_stop(tab, cx.now());
            self.update_working(cx);
        }
    }

    pub fn chat_attach(&mut self, id: u64, files: &[PathBuf]) {
        if let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
            pane.attach_pictures(files);
            return;
        }
        if let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.pane.as_mut()) {
            let chat = &mut pane.chat;
            if chat.locked() {
                chat.error = Some("Cancel the queued or pending send before adding files.");
                chat.retry = None;
                return;
            }
            for path in files {
                if super::super::attach::paths(std::slice::from_ref(path)).is_empty() {
                    chat.error = Some("A file path could not be attached.");
                    continue;
                }
                let chip = Chip::Path(path.clone());
                if !chat.chips.contains(&chip) {
                    chat.recall.end();
                    chat.clear_clipboard_offer();
                    chat.chips.push(chip);
                }
            }
            chat.chip_page = chat.attachment_pages() - 1;
        }
    }
}

impl crate::view::Pane {
    /// Ctrl+C in Chat copies the conversation's selection when there is one and the message box
    /// has none of its own (a hidden box, behind a card, has none): Chat's keys go to the box, so
    /// the conversation's own Ctrl+C (`Ui::key`) is not reached. True when it copied; otherwise
    /// the key goes on to the box as before.
    pub(in crate::view) fn copy_conversation(
        &self,
        name: &KeyName,
        mods: Mods,
        set_clipboard: impl FnOnce(&str) -> bool,
    ) -> bool {
        let box_selection = !self.chat.question.docked() && !self.chat.editor.selection().is_empty();
        matches!(name, KeyName::Char('c' | 'C'))
            && mods.ctrl
            && !mods.alt
            && !box_selection
            && self.ui.copy_selection_to(set_clipboard)
    }
}

impl Chat {
    /// A key for the message box itself, once the popups, the cards and the shortcuts passed it
    /// on (`AppState::chat_key`). A held Enter's repeats never send, as in the OpenCode chat: the
    /// press before them may have chosen a menu item (Quote reply puts a quote in the box, and
    /// the next repeat would send it with the draft).
    pub(super) fn box_key(&mut self, model: &Model, k: &KeyPress) -> BoxKey {
        let mods = k.mods;
        match k.name.as_ref() {
            Some(KeyName::Backspace) if mods.none() && self.editor.text.is_empty() && self.leave_shell() => {
                BoxKey::Other
            }
            Some(KeyName::Enter) if !mods.shift && !mods.ctrl && !mods.alt => {
                if k.repeat {
                    BoxKey::Other
                } else {
                    BoxKey::Send
                }
            }
            name => {
                // The same keys `editor_key` undoes and redoes with.
                let restore = mods.ctrl && !mods.alt && matches!(name, Some(KeyName::Char('z' | 'Z' | 'y' | 'Y')));
                let changed = self.editor_key(model, name, mods, k.text.as_deref());
                if restore { BoxKey::Restored(changed) } else { BoxKey::Field(changed) }
            }
        }
    }

    /// A key for the message box (Enter to send is the caller's). Modifiers reach the editor
    /// whole: Shift extends, Ctrl moves and deletes by word. Up and Down recall earlier prompts
    /// only without modifiers. Returns whether the draft changed.
    pub(super) fn editor_key(&mut self, model: &Model, name: Option<&KeyName>, mods: Mods, text: Option<&str>) -> bool {
        let shortcut = mods.ctrl && !mods.alt;
        // Over a subagent's conversation the box sends to that agent, which takes text only.
        self.agent_box = model.agent.is_some();
        match name {
            Some(KeyName::Char('c' | 'C')) if shortcut => {
                self.editor_copy(false);
                false
            }
            Some(KeyName::Char('a' | 'A')) if shortcut => {
                self.recall.cancel_load();
                self.editor.select_all();
                false
            }
            _ if self.editor_locked() => false,
            Some(KeyName::Char(c @ ('z' | 'Z' | 'y' | 'Y'))) if shortcut => {
                // Ctrl+Z undoes; Ctrl+Y and Ctrl+Shift+Z redo, as in Windows text boxes.
                self.undo_or_redo(matches!(c, 'y' | 'Y') || mods.shift)
            }
            Some(KeyName::Char('x' | 'X')) if shortcut => {
                self.editor_copy(true);
                true
            }
            Some(KeyName::Char('v' | 'V')) if shortcut => {
                // Ctrl+Shift+V pastes the plain text, as most apps do (owner, 2026-12-02); a
                // picture is Ctrl+V's when the clipboard holds no text, or Attach… → Paste picture.
                if mods.shift {
                    self.paste_plain()
                } else {
                    self.paste_clipboard(false)
                }
                true
            }
            Some(key @ (KeyName::Up | KeyName::Down | KeyName::Escape))
                if mods.none() && self.recall_key(model, key) =>
            {
                false
            }
            Some(name) => self.edit_key(name, mods, text),
            None => text.is_some_and(|text| {
                self.insert_text(text);
                true
            }),
        }
    }

    pub(super) fn edit_key(&mut self, key: &KeyName, mods: Mods, text: Option<&str>) -> bool {
        self.recall.cancel_load();
        let edited = self.editor.key(key, mods, text);
        if edited {
            self.recall.end();
        }
        edited
    }

    pub(super) fn insert_text(&mut self, text: &str) {
        self.recall.end();
        self.editor.insert(text);
    }

    pub(super) fn resize_drawer(&mut self, y: f32) -> bool {
        let Some((start, height)) = self.resizing else { return false };
        self.drawer_height = Some((height + start - y).max(52.0));
        true
    }

    pub(crate) fn end_drag(&mut self, point: Option<(f32, f32)>) -> bool {
        let details = self.details.end_drag(point);
        if let Some((x, y)) = point {
            self.resize_drawer(y);
            if self.editor_drag {
                self.editor_drag_to(x, y);
            }
        }
        self.editor_words = None;
        let preview = self.question.previews.release(point);
        details | self.resizing.take().is_some() | std::mem::take(&mut self.editor_drag) | preview
    }

    /// A drag in the message box: by characters, or by whole words after a double click.
    fn editor_drag_to(&mut self, x: f32, y: f32) -> bool {
        let (x, y) = self.editor_point(x, y);
        match self.editor_words.clone() {
            Some(first) => self.editor.extend_words(&first, x, y),
            None => self.editor.point(x, y, true),
        }
    }

    pub(super) fn paste_clipboard(&mut self, picture_only: bool) {
        let plain = self.takes_plain_paste();
        self.paste_clipboard_as(picture_only, plain);
    }

    /// Ctrl+Shift+V and the context menu's "Paste as plain text": the clipboard's text as copied,
    /// whatever its HTML holds (review of 2026-12-01, F12). Text only: with no text on the
    /// clipboard nothing is pasted and the box says where a picture is pasted from.
    pub(super) fn paste_plain(&mut self) {
        self.paste_plain_from(|| clipboard::text(false));
    }

    pub(super) fn paste_plain_from(&mut self, text: impl FnOnce() -> Result<Option<String>, &'static str>) {
        match text() {
            Ok(Some(text)) if !text.is_empty() => self.paste_text(&text),
            Ok(_) => self.refused(NO_TEXT, None),
            Err(error) => self.refused(error, None),
        }
        self.recall.cancel_load();
    }

    fn paste_clipboard_as(&mut self, picture_only: bool, plain: bool) {
        let wake = self.clipboard_wake.clone();
        let picture_only = picture_only || crate::view::attach::picture_first();
        self.paste_from(
            picture_only,
            move || clipboard::text(!plain),
            |room| clipboard::picture(room, wake).map(|picture| picture.map(Chip::Loading)),
        );
    }

    /// A shell line or a command (`/model`, `!`) is pasted as copied: Markdown around it would
    /// run as command substitution or hide the slash (review of 2026-12-01, F13).
    pub(super) fn takes_plain_paste(&self) -> bool {
        self.shell_mode || crate::view::pasted::command(&self.editor.text)
    }

    pub(super) fn paste_from(
        &mut self,
        picture_only: bool,
        text: impl FnOnce() -> Result<Option<String>, &'static str>,
        picture: impl FnOnce(usize) -> Result<Option<Chip>, &'static str>,
    ) {
        let text = if picture_only { Ok(None) } else { text() };
        match text {
            Ok(Some(text)) if !text.is_empty() => self.paste_text(&text),
            Err(error) => self.refused(error, None),
            Ok(_) => {
                let result = crate::view::draft_pictures::read(
                    self.chips.iter().filter_map(Chip::picture_bytes),
                    picture_only,
                    picture,
                    |chip| chip.picture_bytes().unwrap(),
                );
                match result {
                    Ok(Some(picture)) => self.add_picture(picture),
                    Ok(None) => (),
                    Err(error) => self.refused(error, None),
                }
            }
        }
        self.recall.cancel_load();
    }

    /// Pasted text into the box: a long one as a card where it is pasted, in place of the
    /// selection (`pasted.rs`), as Claude Code would show it as its marker; a command, a shell
    /// line or a subagent's box keep it as text.
    fn paste_text(&mut self, text: &str) {
        self.recall.end();
        if self.error == Some(clipboard::BUSY) {
            self.error = None;
        }
        if self.takes_plain_paste() || self.agent_box || !super::pasted::long(text) {
            self.editor.paste(text);
            return;
        }
        self.paste_card(text.to_owned());
        self.clear_clipboard_offer();
        self.chip_page = self.attachment_pages() - 1;
        self.error = None;
        self.retry = None;
    }

    /// The message box can take a Quote reply now: Chat is on and its draft is shown and editable
    /// (no card in its place, no turn holding it). Not a shell line either, where the quote's `>`
    /// would send the rest of the line into a file.
    pub(in crate::view) fn takes_quote(&self) -> bool {
        self.enabled && !self.editor_locked() && !self.question.docked() && !self.shell_mode
    }

    /// Quote reply (`view::quote`): the selection as a quote at the end of the draft, kept as one
    /// undo step, with the caret below it and the keyboard in the box. False when the box cannot
    /// take it.
    pub(super) fn quote(&mut self, selection: &str) -> bool {
        if !self.takes_quote() || selection.is_empty() {
            return false;
        }
        self.recall.end();
        self.release_shell_keys();
        self.commands.open = false;
        self.popups.close();
        self.drawer_focus = false;
        self.question.focus = false;
        self.question.focus_target = None;
        self.question.form.active_field = None;
        let added = crate::view::quote::addition(&self.editor.text, selection);
        self.editor.append(&added);
        true
    }

    fn add_picture(&mut self, picture: Chip) {
        self.recall.end();
        self.clear_clipboard_offer();
        self.chips.push(picture);
        self.chip_page = self.attachment_pages() - 1;
        self.error = None;
        self.retry = None;
    }

    pub(super) fn collect_pictures(&mut self) -> bool {
        let mut changed = false;
        for chip in &mut self.chips {
            let Chip::Loading(picture) = chip else { continue };
            let Some(result) = picture.task.take() else { continue };
            changed = true;
            *chip = match result {
                Ok(picture) => Chip::Clipboard(picture),
                Err(error) => {
                    self.error = Some(error);
                    self.retry = None;
                    // Never submit just the remaining pictures and caption.
                    self.queue = None;
                    Chip::PictureFailed
                }
            };
        }
        changed
    }

    pub(super) fn pictures_loading(&self) -> bool {
        self.chips.iter().any(|chip| matches!(chip, Chip::Loading(_)))
    }

    pub(super) fn remove_chip(&mut self, i: usize) {
        self.recall.end();
        self.clear_clipboard_offer();
        self.chips.remove(i);
        self.chip_page = self.chip_page.min(self.attachment_pages() - 1);
        if self.chips.is_empty() && !self.pasted() && self.error.is_some_and(submission::attachment_error) {
            self.error = None;
        }
    }

    /// Ctrl+Z, or redo. The restored draft is the one to send, so prompt browsing ends.
    pub(super) fn undo_or_redo(&mut self, redo: bool) -> bool {
        self.recall.cancel_load();
        let changed = if redo { self.editor.redo() } else { self.editor.undo() };
        if changed {
            self.recall.end();
            self.chip_page = self.chip_page.min(self.attachment_pages() - 1);
            if self.chips.is_empty() && !self.pasted() && self.error.is_some_and(submission::attachment_error) {
                self.error = None;
            }
        }
        changed
    }

    pub(super) fn editor_copy(&mut self, cut: bool) {
        self.editor_copy_to(cut, clipboard::copy_text);
    }

    /// Copy or Cut through `set_clipboard`; Cut removes the selection only once the clipboard took
    /// it. Returns whether the draft changed.
    pub(super) fn editor_copy_to(
        &mut self,
        cut: bool,
        set_clipboard: impl FnOnce(&str) -> Result<(), &'static str>,
    ) -> bool {
        let selection = self.editor.selection();
        if selection.is_empty() {
            return false;
        }
        if let Err(error) = set_clipboard(&self.selected_text()) {
            self.refused(error, None);
            return false;
        }
        if self.error == Some(clipboard::BUSY) {
            self.error = None;
        }
        if !cut {
            return false;
        }
        self.recall.end();
        self.editor.delete_selection()
    }

    /// What the box's selection copies: its text, each card's paste in place of its mark.
    pub(super) fn selected_text(&self) -> String {
        crate::view::pasted::expand(
            &self.editor.text,
            &self.editor.pastes,
            self.editor.selection(),
            super::pasted::SLOT,
        )
        .0
    }

    pub(super) fn editor_point(&self, x: f32, y: f32) -> (f32, f32) {
        let rect = self.layout.editor;
        (x - rect.x - super::composer::editor_left(self.shell_mode), y - rect.y)
    }
}

/// Ctrl+Shift+V or "Paste as plain text" with no text on the clipboard.
pub(super) const NO_TEXT: &str = "The clipboard holds no text. Ctrl+V or Attach… → Paste picture pastes a picture.";
