//! The terminal tabs' side of the window: a tab opened for a launch, the loop's wake that feeds
//! every terminal, keys and text for the program, the mouse (reports, selection, the wheel),
//! the focus, closing with the safeguard, and the frame of the tab shown.

use std::io;
use std::time::Instant;

use claude_switch_core::Launch;
use mdshared_term::{MouseButton, MouseEvent, MouseKind, Selection, SelectionKind, input};
use mdshared_ui::chrome::TITLE_H;
use mdshared_ui::gfx::Rect;
use mdshared_ui::host::{Button, Cx, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::platform;
use mdshared_ui::termview::Scheme;

use crate::dialogs::{Dialog, Pending};
use crate::state::{AppState, Msg, Target};
use crate::tabs::{NewTab, SESSIONS};
use crate::term::{self, Term};
use crate::termkeys::{self, KeyAction, Wheel};

/// Space between the terminal's grid and the edges of its area.
pub const PAD: f32 = 6.0;
/// The animator's name for the cursor's blink.
const CURSOR: &str = "term-cursor";

/// What a wake found for the window to redraw.
#[derive(Default)]
pub struct Woken {
    /// Rectangles of the tab shown that changed; `all` when the whole terminal did.
    pub rects: Vec<Rect>,
    pub all: bool,
    pub strip: bool,
    /// A tab's program ended: the session list (which shows what runs) is projected again. A
    /// title alone does not (Claude Code's spinner changes it several times a second).
    pub list: bool,
    pub output: bool,
    /// The shown tab's cursor moved or changed: its blink starts again, on.
    pub cursor: bool,
}

/// The variable that makes Claude Code draw with its classic main-screen renderer. Per the docs
/// (code.claude.com/docs/en/fullscreen), `1` wins over the saved `tui` setting and over
/// `CLAUDE_CODE_NO_FLICKER`, for this process only.
pub(crate) const CLASSIC_RENDERER: &str = "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN";

/// Asks a Claude tab for the classic renderer: the Chat view refuses to send to the alternate
/// screen, where the CLI's fullscreen renderer draws. Other programs are left as they are.
/// Handover tabs name Claude Code by its absolute path (`…\claude.exe`), so the file stem counts.
pub(crate) fn classic_renderer(launch: &mut Launch, enabled: bool) {
    if enabled && term::is_claude_program(&launch.program) {
        launch.env.insert(CLASSIC_RENDERER.into(), "1".into());
    }
}

/// What the terminal tabs' screen understands, as the toolkit's PTY names it on other systems.
pub(crate) const TERM_NAME: (&str, &str) = ("TERM", "xterm-256color");

/// Names the terminal for a Claude tab. On Windows nothing sets `TERM` for a program started from
/// the Start menu, and Claude Code then takes the terminal for one without Unicode: it draws its
/// input mark as `>`, check boxes as `[ ]` and so on (Claude Code 2.1.332), not the screens Chat
/// was recorded against. With `TERM=xterm-256color` it draws them as in any modern terminal. A
/// launch that sets `TERM` itself keeps its own; other programs are left as they are.
pub(crate) fn terminal_name(launch: &mut Launch) {
    if term::is_claude_program(&launch.program) {
        launch.env.entry(TERM_NAME.0.into()).or_insert_with(|| TERM_NAME.1.into());
    }
}

/// The grid's place in a terminal's area, inside its padding.
pub fn inner(area: Rect) -> Rect {
    Rect::new(area.x + PAD, area.y + PAD, (area.w - 2.0 * PAD).max(0.0), (area.h - 2.0 * PAD).max(0.0))
}

fn button_of(b: Button) -> Option<MouseButton> {
    match b {
        Button::Left => Some(MouseButton::Left),
        Button::Middle => Some(MouseButton::Middle),
        Button::Right => Some(MouseButton::Right),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum MouseClipboard {
    Copy(String),
    Paste,
}

impl AppState {
    pub fn terminal_shown(&self) -> bool {
        self.tabs.shown().is_some()
    }

    /// No popup, menu, palette or dialog is over the window.
    pub fn nothing_over(&self) -> bool {
        !self.oc_history.pending()
            && self.dialog.is_none()
            && self.palette.is_none()
            && self.menu.is_none()
            && !self.accounts_dd.is_open()
            && !self.usage.popup.takes_keyboard()
    }

    /// Whether the terminal shown has the keyboard: the window has it and nothing is over it.
    pub fn terminal_focused(&self) -> bool {
        self.window_focused
            && self.nothing_over()
            && self.terminal_shown()
            && !self.opencode_chat_active()
            && !self.chat_takes_input()
            && !self.tabs.shown().is_some_and(|tab| tab.focused_term().find.as_ref().is_some_and(|find| find.focused))
    }

    pub(crate) fn term_wake(&self) -> impl Fn() + Send + Sync + 'static {
        let proxy = self.proxy.clone();
        move || {
            if let Some(p) = &proxy
                && let Ok(p) = p.lock()
            {
                p.send(Msg::Term);
            }
        }
    }

    /// What a Claude tab's launch `l` runs as, its pane, whether automatic handover watches it and
    /// whether it has the rollover hooks (`rollover_hook`): the launch as [`open_tab`](Self::open_tab)
    /// and [`relaunch_terminal_tab`](Self::relaunch_terminal_tab) start it.
    pub(crate) fn tab_launch(
        &self,
        l: &Launch,
        session: Option<&str>,
        account: Option<&str>,
        restoring: bool,
    ) -> io::Result<(Launch, Option<crate::view::Pane>, bool, bool)> {
        let mut pane = self.pane_for_launch(l, session, account);
        let signing_in = claude_switch_core::launch::is_login(l);
        let mut l = l.clone();
        classic_renderer(&mut l, self.config.classic_terminal_view);
        terminal_name(&mut l);
        if let Some(pane) = &mut pane {
            pane.chat.classic_renderer = l.env.contains_key(CLASSIC_RENDERER);
            if !self.source.is_demo() {
                pane.chat.set_starting_effort(crate::view::chat::effort::starting(&l, &self.source.home()));
                pane.chat.set_starting_model(crate::view::chat::effort::starting_model(&l, &self.source.home()));
            }
        }
        let batch_timeouts = restoring.then_some(&self.restore.timed_out_programs);
        let selected = crate::cc_update::own::program_for_with_wake(
            &l.program,
            Some(Box::new(self.stream_wake())),
            batch_timeouts,
        );
        if let Some(program) = selected {
            l.program = program?;
        }
        #[cfg(all(test, windows))]
        let substitute = RESTORE_TEST_PROCESS.with(|flag| flag.replace(false));
        #[cfg(not(all(test, windows)))]
        let substitute = false;
        if substitute {
            // Everything up to the spawn describes a real fresh Claude tab. Substitute
            // only the child; no Claude installation or user profile is needed.
            l.program =
                std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
            l.args = vec!["/d".into(), "/c".into(), "exit".into(), "0".into()];
            #[cfg(all(test, windows))]
            RESTORE_TEST_CWD.with(|cwd| cwd.replace(l.cwd.clone()));
        }
        if substitute || !crate::cc_update::own::is_own(&l.program) {
            l.program = crate::run::native_program(&l.program)?;
        }
        let managed = pane.is_some() && !signing_in && self.auto_handover_env(&mut l);
        let hooks = managed && self.rollover_hooks_env(&mut l);
        if hooks && let Some(session) = session {
            // A hint left for an earlier process of this session would stop or ask this one (F67).
            self.forget_rollover_hints(session);
        }
        Ok((l, pane, managed, hooks))
    }

    /// Starts a sleeping terminal tab's session again in that tab (`tab_memory`): a new Claude Code for
    /// `session` with `--resume`, and a new pane as a reopened tab gets, with what the old pane's
    /// message box held and its layout. The tab keeps its place, name, goal and split panes.
    pub(crate) fn relaunch_terminal_tab(
        &mut self,
        id: u64,
        l: &Launch,
        session: &str,
        account: &str,
        fresh: bool,
    ) -> Result<(), claude_switch_core::Refusal> {
        use claude_switch_core::Refusal;
        let mut l = l.clone();
        if l.cwd.is_none() {
            // The demo's launches name no folder; the session ran in the tab's.
            l.cwd = self.tabs.get(id).and_then(|tab| tab.cwd.clone());
        }
        let (l, pane, managed, hooks) =
            self.tab_launch(&l, Some(session), Some(account), false).map_err(|e| Refusal::Io(e.to_string()))?;
        let Some(mut pane) = pane else {
            return Err(Refusal::Invalid("The session's transcript was not found.".into()));
        };
        let offset = pane.launch_transcript_offset();
        pane.launched_at(session, offset);
        let Some(tab) = self.tabs.get(id) else { return Ok(()) };
        let reservation = self.reserve_tab_resume(tab, session, Some(account), !fresh)?;
        let term = Term::spawn_launch(&l, self.grid, self.term_wake());
        if let Some(reservation) = reservation
            && let Err(error) = reservation.finish(term.is_ok())
        {
            self.error("Could not finish the launch record", error.to_string());
        }
        let term = term.map_err(|e| Refusal::Io(e.to_string()))?;
        let Some(tab) = self.tabs.get_mut(id) else { return Ok(()) };
        if let Some(old) = &mut tab.pane {
            pane.restore_chat_layout(old.chat.enabled);
            pane.chat.take_composer_from(&mut old.chat);
        }
        tab.term = term;
        if let Some(approval) = &mut tab.resume_approval {
            approval.copy_started();
        }
        tab.program_title.clear();
        tab.auto = tab.auto.relaunched(managed, hooks);
        tab.auto.attach(session, || offset, None, false);
        tab.session = Some(session.to_owned());
        tab.resume_id = Some(session.to_owned());
        tab.attention.clear_transcript();
        tab.pane = Some(pane);
        if let Some(folders) = tab.open_folders.take() {
            self.finish_open_folders(account, folders);
        }
        self.show_closed_request(id);
        Ok(())
    }

    /// Opens a tab that runs `l` and shows it.
    pub fn open_tab(&mut self, l: &Launch, session: Option<&str>, account: Option<&str>) -> io::Result<u64> {
        // Settings › Chat on JSON: a Chat-layout session opens as a stream tab (`stream_tab`).
        let restoring = self.streams.restoring.is_some();
        if let Some(opened) = self.try_open_stream_tab(l, session, account, None) {
            return opened;
        }
        self.open_terminal_tab(l, session, account, None, restoring)
    }

    pub(crate) fn open_terminal_tab(
        &mut self,
        l: &Launch,
        session: Option<&str>,
        account: Option<&str>,
        approval: Option<crate::resume_tabs::ResumeApproval>,
        restoring: bool,
    ) -> io::Result<u64> {
        let signing_in = claude_switch_core::launch::is_login(l);
        let mut approval = approval.or_else(|| {
            account
                .filter(|_| !signing_in && term::is_claude_program(&l.program))
                .map(|account| self.resume_approval(session.unwrap_or_default(), account, None))
        });
        let (l, mut pane, managed, hooks) = self.tab_launch(l, session, account, restoring)?;
        let offset = pane.as_ref().filter(|_| session.is_some()).map_or(0, |p| p.launch_transcript_offset());
        match (pane.as_mut(), session) {
            (Some(pane), Some(session)) => pane.launched_at(session, offset),
            (Some(pane), None) => pane.launched_new(),
            (None, _) => {}
        }
        if let Some(approval) = &approval {
            self.check_resume_approval(approval).map_err(io::Error::other)?;
        }
        let id = self.open_launch(&l, l.label.clone(), session, account)?;
        if let Some(approval) = &mut approval {
            approval.copy_started();
        }
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.auto.managed = managed;
            tab.auto.hooks = hooks;
            if pane.is_some()
                && let Some(session) = session
            {
                tab.auto.attach(session, || offset, None, false);
            }
            tab.cwd = pane.as_ref().and(l.cwd.clone());
            tab.folder = l.cwd.clone();
            tab.pane = pane;
            tab.signing_in = signing_in;
            tab.expected_owner = approval.as_ref().and_then(|a| a.owner.clone());
            tab.resume_approval = approval;
        }
        self.show_closed_request(id);
        self.see_shown();
        self.sync_duplicates_dialog();
        Ok(id)
    }

    /// Opens a tab that runs `launch` (executing any pinned private binary) and shows it.
    fn open_launch(
        &mut self,
        launch: &Launch,
        label: String,
        session: Option<&str>,
        account: Option<&str>,
    ) -> io::Result<u64> {
        let t = Term::spawn_launch(launch, self.grid, self.term_wake())?;
        let color = account.map_or(self.pal().muted, |a| self.account_color(a));
        let new = NewTab { label, color, session: session.map(str::to_string), account: account.map(str::to_string) };
        let before = self.tabs.active;
        let id = self.tabs.open(new, t);
        self.report_switch(before);
        Ok(id)
    }

    /// Attaches a tab for a terminal already started elsewhere (off the window's thread): not a
    /// Claude session, so no account, session id or pane. Shows it when `focus` is true, else
    /// opens it in the background without stealing focus.
    pub(crate) fn open_started(&mut self, label: String, color: [u8; 3], term: Term, focus: bool) -> u64 {
        let new = NewTab { label, color, session: None, account: None };
        let before = self.tabs.active;
        let id = if focus { self.tabs.open(new, term) } else { self.tabs.open_background(new, term) };
        if focus {
            self.report_switch(before);
            self.see_shown();
        }
        id
    }

    /// Tells the programs of the tab left and the tab shown that the keyboard moved, when they
    /// asked to be told.
    pub(crate) fn report_switch(&mut self, before: Option<u64>) {
        let now = self.tabs.active;
        if before == now {
            return;
        }
        self.clear_session_text_focus();
        let at = Instant::now();
        self.tab_pointer_lost(before);
        if let Some(tab) = before.and_then(|id| self.tabs.get_mut(id)) {
            if let Some(pane) = &mut tab.pane {
                pane.ui.suspend_motion();
            }
            if let Some(chat) = &mut tab.opencode_chat {
                chat.leave_tab();
            }
        }
        // A hidden OpenCode chat suppresses paint timers while away; catch up overdue ones when shown.
        if let Some(tab) = now.and_then(|id| self.tabs.get_mut(id))
            && let Some(chat) = &mut tab.opencode_chat
            && chat.deadline().is_some_and(|due| due <= at)
        {
            chat.tick(at);
        }
        if !self.window_focused {
            return;
        }
        for (id, on) in [(before, false), (now, true)] {
            if let Some(tab) = id.and_then(|id| self.tabs.get_mut(id)) {
                if let Some(chat) = &mut tab.opencode_chat {
                    chat.focus(at, on);
                } else if let Some(b) = input::encode_focus(on, &tab.focused_term().screen.modes()) {
                    tab.focused_term().write(&b);
                }
            }
        }
    }

    /// Shows a tab ([`SESSIONS`] for the list).
    pub fn show_tab(&mut self, id: u64) {
        let (before, shown) = (self.tabs.active, self.tabs.shown_id());
        if self.tabs.activate(id) {
            if self.tabs.shown_id() != shown {
                self.tab_pointer_lost(before);
            }
            self.report_switch(before);
            self.see_shown();
            if !self.terminal_shown() {
                self.rebuild_view();
            }
            self.poll_workers();
        }
    }

    pub fn step_tab(&mut self, forward: bool) {
        let (before, shown) = (self.tabs.active, self.tabs.shown_id());
        self.tabs.step(forward);
        if self.tabs.shown_id() != shown {
            self.tab_pointer_lost(before);
        }
        self.report_switch(before);
        self.see_shown();
        if !self.terminal_shown() {
            self.rebuild_view();
        }
        self.poll_workers();
    }

    /// Closes a tab, asking first while its program runs, or while a JSON tab holds messages the
    /// user sent that Claude Code has not taken yet (held while starting, queued): closing cancels
    /// them, and the question says so rather than losing them unseen (review 2, 2026-12-03).
    pub fn ask_close_tab(&mut self, id: u64) {
        let Some(tab) = self.tabs.get(id) else { return };
        if tab.native.is_some() {
            let live = self.native_work(tab);
            let work = tab.opencode_work();
            if live.any() || work.any() || tab.any_running() {
                let mut parts = Vec::new();
                if live.any() {
                    parts.push(live.close_tab_warning());
                }
                if work.any() {
                    parts.push(work.native_close_warning());
                }
                if tab.any_running() {
                    parts.push("The terminal and its split shells will close.".into());
                }
                self.dialog = Some(Dialog::Confirm {
                    title: "Close this tab?".into(),
                    text: parts.join(" "),
                    ok: "Close".into(),
                    then: Pending::CloseTab(id),
                });
            } else {
                self.close_tab_now(id);
            }
            return;
        }
        let work = tab.opencode_work();
        if tab.is_opencode_chat() || work.any() {
            if work.any() || tab.any_running() {
                let mut parts = Vec::new();
                if work.any() {
                    parts.push(work.close_warning());
                }
                if tab.any_running() {
                    parts.push("The terminal and its split shells will close.".into());
                } else {
                    parts.push("The session keeps running in OpenCode.".to_owned());
                }
                self.dialog = Some(Dialog::Confirm {
                    title: "Close this tab?".into(),
                    text: parts.join(" "),
                    ok: "Close".into(),
                    then: Pending::CloseTab(id),
                });
            } else {
                self.close_tab_now(id);
            }
            return;
        }
        let untaken = tab.stream.as_ref().map_or(0, |st| st.session.untaken().len());
        if tab.any_running() || untaken > 0 {
            let ends = tab.any_running().then(|| "The session ends.".to_owned());
            let lost = match untaken {
                0 => None,
                1 => Some("Your message Claude Code has not taken yet is not sent.".to_owned()),
                n => Some(format!("Your {n} messages Claude Code has not taken yet are not sent.")),
            };
            // A handover continuing in this tab ends with it: say what becomes of it.
            let text = ends.into_iter().chain(lost).chain(self.in_place_close_notes(Some(id)));
            self.dialog = Some(Dialog::Confirm {
                title: "Close this tab?".into(),
                text: text.collect::<Vec<_>>().join(" "),
                ok: "Close".into(),
                then: Pending::CloseTab(id),
            });
        } else {
            self.close_tab_now(id);
        }
    }

    /// Closes a tab; dropping its terminal ends the program.
    pub fn close_tab_now(&mut self, id: u64) {
        if let Err(why) = self.flush_native_history(id) {
            self.error("The tab was not closed", why);
            return;
        }
        if let Some(tab) = self.tabs.get_mut(id)
            && let Some(session) = tab.native.as_ref().map(|n| n.session.clone())
        {
            if let Some(pane) = tab.opencode_chat.as_mut() {
                pane.cancel_side_question();
            }
            if let Some(mut ui_state) = tab.opencode_chat.as_mut().and_then(|p| p.take_ui_state()) {
                if ui_state.anchor.is_none() {
                    ui_state.anchor = tab.chat_anchor.take();
                }
                if self.native_ui_memory.len() >= 64
                    && let Some(evict) = self.native_ui_memory.keys().next().cloned()
                {
                    self.native_ui_memory.remove(&evict);
                }
                self.native_ui_memory.insert(session, ui_state);
            }
        }
        self.close_native_tab(id);
        // A handover that ends with its tab was not opened, and the window goes on: its file is no
        // longer one for the next start to offer (the closing question named it).
        self.in_place_failed(id, crate::handover_in_place::TAB_CLOSED);
        if let Some(session) = self.tabs.get(id).filter(|t| t.auto.hooks).and_then(|t| t.resume_id.clone()) {
            self.forget_rollover_hints(&session);
        }
        // Nor can a handover's "Delete the original afterwards" still wait for it to follow.
        self.delete_after_dropped(id);
        let before = self.tabs.active;
        if before == Some(id) {
            self.tab_pointer_lost(before);
            self.tabs.close(id);
            let now = self.tabs.active;
            if let Some(tab) = now.and_then(|n| self.tabs.get_mut(n)) {
                if let Some(chat) = &mut tab.opencode_chat {
                    let at = Instant::now();
                    if chat.deadline().is_some_and(|due| due <= at) {
                        chat.tick(at);
                    }
                    if self.window_focused {
                        chat.focus(at, true);
                    }
                } else if self.window_focused
                    && let Some(b) = input::encode_focus(true, &tab.focused_term().screen.modes())
                {
                    tab.focused_term().write(&b);
                }
            }
        } else {
            self.tabs.close(id);
        }
        self.see_shown();
        self.rebuild_view();
        self.sync_duplicates_dialog();
        self.publish_remote();
    }

    /// The window is asked to close: true when it can at once; otherwise the question is open.
    pub fn ask_quit(&mut self) -> bool {
        // Closing in the middle of an MCP change would leave it for the user to finish by hand.
        if self.mcp_servers.changing() {
            self.error(
                "Not closed yet",
                "An MCP server is still being changed in Settings › Claude Code › Status. Close again once it is done."
                    .into(),
            );
            return false;
        }
        if self.duplicates.changing() {
            self.error(
                "Not closed yet",
                "A duplicate hide or restore is still running. Close again once it finishes.".into(),
            );
            return false;
        }
        if self.housekeeping_holds_close(std::time::Instant::now()) {
            self.error(
                "Not closed yet",
                "Housekeeping was moving something to the Recycle Bin. It stops now, and what did not go yet stays. \
                 Close again in a moment."
                    .into(),
            );
            return false;
        }
        let n = self.tabs.running();
        let (native_live, native_active_tabs) = self.native_work_total(self.tabs.list.iter());
        let mut work = crate::tabs::OpenCodeWork::total(self.tabs.list.iter().filter(|t| t.native.is_none()));
        let mut native_work = crate::tabs::OpenCodeWork::total(self.tabs.list.iter().filter(|t| t.native.is_some()));
        let saved = self.win_file.restore_tabs != crate::winfile::RestoreTabs::Never;
        if saved {
            // Still-loading pictures are absent from the saved tab row.
            work.drafts = work.unsaved_drafts;
            native_work.drafts = native_work.unsaved_drafts;
        }
        let handovers = self.handover_close_note();
        if n == 0 && !work.any() && !native_live.any() && !native_work.any() && handovers.is_none() {
            return true;
        }
        // The confirmation replaces the dialog: an open review waits in the strip if you stay.
        self.park_open_review(std::time::Instant::now());
        let mut parts = Vec::new();
        match n {
            0 => {}
            1 => parts.push("A terminal tab is still running. Its program ends.".to_string()),
            n => parts.push(format!("{n} terminal tabs are still running. Their programs end.")),
        }
        if native_live.any() {
            parts.push(native_live.quit_warning(native_active_tabs));
        }
        match (work.unsent, saved) {
            (0, _) => {}
            (1, true) => parts.push("This message may not have reached OpenCode. It is kept in the saved tab.".into()),
            (1, false) => parts.push("This message may not have reached OpenCode.".into()),
            (m, true) => {
                parts.push(format!("{m} messages may not have reached OpenCode. They are kept in the saved tabs."));
            }
            (m, false) => parts.push(format!("{m} messages may not have reached OpenCode.")),
        }
        if work.answers {
            parts.push("Closing the window discards unfinished OpenCode answers or rejection reasons.".into());
        }
        match work.drafts {
            0 => {}
            1 => parts.push("An OpenCode chat tab holds an unsent draft. Closing the window discards it.".into()),
            m => parts.push(format!("{m} OpenCode chat tabs hold unsent drafts. Closing the window discards them.")),
        }
        parts.extend(native_work.native_quit_warning(saved));
        if let Some(note) = handovers {
            parts.push(note);
        }
        self.dialog = Some(Dialog::Confirm {
            title: "Close the window?".into(),
            text: parts.join(" "),
            ok: "Close".into(),
            then: Pending::Quit,
        });
        false
    }

    /// Feeds every terminal what its program wrote, answers its queries, notes titles and
    /// ends. What the tab shown needs redrawn.
    pub fn pump_terms(&mut self) -> Woken {
        let mut w = Woken::default();
        let mut sign_ins = Vec::new();
        let shown = self.tabs.active;
        let focused = self.window_focused && !self.notifications.hidden;
        let (area, metrics) = (self.term_area, self.metrics);
        for tab in &mut self.tabs.list {
            let had_selection = tab.term.selection.is_some();
            let r = tab.term.pump();
            if r.ended
                && tab.signing_in
                && let Some(slug) = &tab.account
            {
                sign_ins.push(slug.clone());
            }
            let dirty = tab.term.screen.take_dirty();
            if let Some(pane) = &mut tab.pane {
                // Output that changed no row (Claude Code's spinner in the title) cannot have
                // changed what either reads from the screen.
                let rows = !dirty.is_empty();
                let bell =
                    tab.attention.terminal(&mut tab.term.screen, r.output && rows, focused && shown == Some(tab.id));
                pane.chat.output_rows(Instant::now(), r.output, rows, bell, &tab.term.screen);
            } else if tab.opencode.is_some() && !tab.is_opencode_chat() && tab.term.screen.take_bell() {
                tab.attention.signal(focused && shown == Some(tab.id));
            }
            w.strip |= r.ended;
            w.list |= r.ended;
            let mut panes_output = false;
            for (_, t) in &mut tab.panes.extra {
                let r = t.pump();
                t.screen.take_dirty();
                if r.output && shown == Some(tab.id) {
                    t.refresh_find();
                }
                panes_output |= r.output;
            }
            if shown == Some(tab.id) && panes_output && (tab.shows_panes() || tab.drawer_shell().is_some()) {
                w.output = true;
                w.all = true;
            }
            if let Some(title) = r.title {
                w.strip |= title != tab.program_title;
                tab.program_title = title;
            }
            if shown != Some(tab.id) || !r.output {
                continue;
            }
            // Find marks follow the output here, at the wake, not while painting.
            tab.term.refresh_find();
            w.output = true;
            w.cursor |= r.cursor_moved;
            if tab.term.scroll > 0 || tab.term.find.is_some() || tab.shows_panes() || tab.drawer_shell().is_some() {
                // Find marks move with the text, wherever it changed.
                // Scrollback growth can move the overlaid thumb outside the dirty grid rows.
                w.all = true;
                continue;
            }
            match metrics {
                Some(m) if had_selection == tab.term.selection.is_some() => {
                    let view = tab.term.view(true);
                    for rows in view.damage(&tab.term.screen, &dirty) {
                        for row in rows {
                            w.rects.push(m.row_rect(area, row));
                        }
                    }
                }
                _ => w.all = true,
            }
        }
        if w.list {
            self.sync_duplicates_dialog();
        }
        if !sign_ins.is_empty() {
            let now = Instant::now();
            self.refresh(now);
            for slug in sign_ins {
                self.request_usage(now, claude_switch_core::usage::Demand::SignIn, Some(&slug));
            }
            w.all = true;
        }
        w
    }

    /// A key press while a terminal tab is shown and nothing is over it.
    pub fn term_key(&mut self, now: Instant, k: &KeyPress) {
        if let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut())
            && pane.chat.drops_held_key(k.repeat)
        {
            return;
        }
        let Some(tab) = self.tabs.shown() else { return };
        let id = tab.id;
        let pane = tab.focused_pane();
        let term = tab.focused_term();
        if matches!(
            tab.opencode_lookup,
            Some(
                crate::resume_tabs::TerminalLookup::Retry
                    | crate::resume_tabs::TerminalLookup::Confirm
                    | crate::resume_tabs::TerminalLookup::Chat
            )
        ) && k.name == Some(KeyName::Enter)
        {
            if !k.repeat && k.mods == Default::default() {
                self.retry_opencode_lookup(id);
            }
            return;
        }
        let ended = term.ended.is_some();
        if ended && k.name == Some(KeyName::Enter) {
            if pane == crate::panes::MAIN {
                // Running split panes end with the tab: ask about them as Close does.
                self.ask_close_tab(id);
            } else {
                self.close_pane_now(id, pane);
            }
            return;
        }
        let modes = term.screen.modes();
        let selected = term.selected_text().is_some();
        let keyboard = termkeys::keyboard_now(term.keyboard, &term.screen);
        let action = termkeys::key(k.name.as_ref(), k.mods, k.text.as_deref(), &modes, selected, keyboard);
        if pane == crate::panes::MAIN {
            self.disarm_shown_handover_read();
        }
        match action {
            KeyAction::Command(c) => self.command(now, c, None),
            KeyAction::Find => self.open_find(),
            KeyAction::Copy => self.copy_selection(),
            KeyAction::Paste if !ended => self.paste(),
            KeyAction::Page(n) => {
                if let Some(tab) = self.tabs.shown_mut() {
                    let t = tab.focused_term_mut();
                    let rows = t.screen.rows() as i32;
                    t.scroll_by(n * (rows - 1).max(1));
                }
            }
            KeyAction::Send(bytes) if !ended => {
                if k.name != Some(KeyName::Escape) {
                    self.typing.frame = crate::typing::KeyFrame::Terminal;
                }
                crate::keytrace::to_terminal();
                self.note_chat_terminal_input();
                let demo_echo = self.source.is_demo() && self.usage.demo_echo;
                if let Some(tab) = self.tabs.shown_mut() {
                    let t = tab.focused_term_mut();
                    t.scroll = 0;
                    t.selection = None;
                    if demo_echo && t.pty.is_none() {
                        #[cfg(test)]
                        self.usage.demo_keys.extend_from_slice(&bytes);
                        t.feed(if k.name == Some(KeyName::Enter) { b"\r\n" } else { &bytes });
                    } else {
                        t.write(&bytes);
                    }
                }
            }
            _ => {}
        }
    }

    /// Text an input method committed, or a key typed beside its press.
    pub fn term_text(&mut self, text: &str) {
        if self.tabs.shown().and_then(|tab| tab.pane.as_ref()).is_some_and(|pane| pane.chat.drops_held_text(text)) {
            return;
        }
        self.typing.frame = crate::typing::KeyFrame::Terminal;
        crate::keytrace::to_terminal();
        self.note_chat_terminal_input();
        let demo_echo = self.source.is_demo() && self.usage.demo_echo;
        if let Some(tab) = self.tabs.shown_mut() {
            let t = tab.focused_term_mut();
            t.scroll = 0;
            if demo_echo && t.pty.is_none() {
                t.feed(text.as_bytes());
            } else {
                t.write(text.as_bytes());
            }
        }
    }

    fn copy_selection(&mut self) {
        let Some(tab) = self.tabs.shown_mut().filter(|t| !t.is_opencode_chat()) else { return };
        if let Some(text) = tab.focused_term_mut().take_selected_text(false).filter(|t| !t.is_empty()) {
            platform::set_clipboard_text(&text);
        }
    }

    pub fn paste(&mut self) {
        if self.oc_history.pending() {
            return;
        }
        if self.opencode_chat_paste(Instant::now()) {
            return;
        }
        if !self.chat_paste() {
            self.paste_terminal(platform::clipboard_text);
        }
    }

    fn paste_terminal(&mut self, clipboard_text: impl FnOnce() -> Option<String>) {
        if self.tabs.shown().is_none_or(|tab| tab.focused_term().ended.is_some()) {
            return;
        }
        self.note_chat_terminal_input();
        // A copied image with only HTML beside it goes to Claude Code as a picture.
        let text = if crate::view::attach::picture_first() { None } else { clipboard_text() };
        if let Some(tab) = self.tabs.shown_mut() {
            let t = tab.focused_term_mut();
            if !t.screen.modes().bracketed_paste && text.as_ref().is_some_and(|s| s.contains(['\r', '\n'])) {
                self.warn(
                    "Paste not sent",
                    "Use the Chat composer for multiline input when bracketed paste is off.".into(),
                );
                return;
            }
            let bytes = crate::view::attach::clipboard(text.as_deref(), &t.screen.modes());
            t.scroll = 0;
            t.write(&bytes);
        }
    }

    /// A press on the terminal shown, including clipboard actions targeted at the drawer itself.
    pub fn term_press(&mut self, x: f32, y: f32, button: Button, clicks: u32, mods: Mods) {
        match self.term_pointer_press(x, y, button, clicks, mods) {
            Some(MouseClipboard::Copy(text)) => {
                platform::set_clipboard_text(&text);
            }
            Some(MouseClipboard::Paste) => self.paste_terminal(platform::clipboard_text),
            None => {}
        }
    }

    fn term_pointer_press(
        &mut self,
        x: f32,
        y: f32,
        button: Button,
        clicks: u32,
        mods: Mods,
    ) -> Option<MouseClipboard> {
        self.press_pane(x, y);
        let (area, m) = (self.term_area, self.metrics?);
        let tab = self.tabs.shown_mut()?;
        let (t, mut chat_pane) = tab.focused_parts();
        if let Some(find) = &mut t.find {
            find.focused = false;
        }
        let modes = t.screen.modes();
        let b = button_of(button)?;
        // Windows Terminal passes mouse input to a tracking program before trying local
        // selection or clipboard actions. Shift suppresses those reports.
        if t.ended.is_none() && termkeys::mouse_to_program(&modes, mods.shift) {
            if let Some((row, col)) = m.cell_at(area, x, y) {
                let ev =
                    MouseEvent { kind: MouseKind::Press, button: Some(b), col, row, mods: termkeys::term_mods(mods) };
                if let Some(bytes) = input::encode_mouse(ev, &modes) {
                    if let Some(pane) = &mut chat_pane {
                        pane.note_terminal_input();
                    }
                    t.write(&bytes);
                }
                t.reported = Some(b);
                t.last_cell = Some((row, col));
            }
            return None;
        }
        match b {
            MouseButton::Left => {
                let at = t.view(true).point_at(&t.screen, &m, area, x, y);
                let kind = if mods.alt { SelectionKind::Block } else { SelectionKind::Stream };
                t.selection = Some(Selection::start(&t.screen, at, kind, clicks.clamp(1, 3) as u8));
                t.selecting = true;
                None
            }
            MouseButton::Right => match t.take_selected_text(mods.shift) {
                Some(text) if !text.is_empty() => Some(MouseClipboard::Copy(text)),
                Some(_) => None,
                None => t.ended.is_none().then_some(MouseClipboard::Paste),
            },
            _ => None,
        }
    }

    /// The pointer moved over (or, dragging, past) the terminal shown. True when it shows.
    pub fn term_move(&mut self, x: f32, y: f32, mods: Mods) -> bool {
        let (area, Some(m)) = (self.term_area, self.metrics) else { return false };
        let Some(tab) = self.tabs.shown_mut() else { return false };
        let (t, mut chat_pane) = tab.focused_parts();
        if t.selecting {
            let at = t.view(true).point_at(&t.screen, &m, area, x, y);
            return t.extend_selection(at);
        }
        let modes = t.screen.modes();
        if t.ended.is_some() || !termkeys::mouse_to_program(&modes, mods.shift) {
            return false;
        }
        let cell = match t.reported {
            Some(_) => Some(m.cell_clamped(area, x, y, t.screen.cols(), t.screen.rows())),
            None => m.cell_at(area, x, y),
        };
        if let Some((row, col)) = cell
            && t.last_cell != Some((row, col))
        {
            t.last_cell = Some((row, col));
            let ev =
                MouseEvent { kind: MouseKind::Move, button: t.reported, col, row, mods: termkeys::term_mods(mods) };
            if let Some(bytes) = input::encode_mouse(ev, &modes) {
                // A drag belongs to its press, which counted as input; a hover is no input at
                // all: it must not stop a send or a card's keys halfway.
                if t.reported.is_some()
                    && let Some(pane) = &mut chat_pane
                {
                    pane.note_terminal_input();
                }
                t.write(&bytes);
            }
        }
        false
    }

    /// A release after a press on the terminal shown. True when it was the terminal's.
    pub fn term_release(&mut self, x: f32, y: f32, button: Button, mods: Mods) -> bool {
        let (area, Some(m)) = (self.term_area, self.metrics) else { return false };
        let Some(tab) = self.tabs.shown_mut() else { return false };
        let (t, mut chat_pane) = tab.focused_parts();
        let b = button_of(button);
        if t.reported.is_some() && t.reported == b {
            let modes = t.screen.modes();
            let (row, col) = m.cell_clamped(area, x, y, t.screen.cols(), t.screen.rows());
            let ev = MouseEvent { kind: MouseKind::Release, button: b, col, row, mods: termkeys::term_mods(mods) };
            if let Some(bytes) = input::encode_mouse(ev, &modes) {
                if let Some(pane) = &mut chat_pane {
                    pane.note_terminal_input();
                }
                t.write(&bytes);
            }
            t.reported = None;
            return true;
        }
        if t.selecting && b == Some(MouseButton::Left) {
            t.selecting = false;
            if t.selection.is_some_and(|s| s.is_empty()) {
                t.selection = None;
            }
            return true;
        }
        false
    }

    /// The wheel over the terminal shown.
    pub fn term_wheel(&mut self, dy: f32, mods: Mods) {
        let (area, metrics) = (self.term_area, self.metrics);
        let (x, y) = self.mouse;
        let Some(tab) = self.tabs.shown_mut() else { return };
        let (t, mut chat_pane) = tab.focused_parts();
        let lines = termkeys::wheel_lines(dy, &mut t.wheel_rest);
        if lines == 0 {
            return;
        }
        if t.ended.is_some() {
            t.scroll_by(lines);
            return;
        }
        let modes = t.screen.modes();
        match termkeys::wheel(&modes, mods.shift) {
            Wheel::Scroll => t.scroll_by(lines),
            Wheel::Arrows => {
                if let Some(pane) = &mut chat_pane {
                    pane.note_terminal_input();
                }
                let key = if lines > 0 { mdshared_term::Key::Up } else { mdshared_term::Key::Down };
                let one = input::encode_key(key, mdshared_term::Mods::NONE, &modes);
                t.write(&one.repeat(lines.unsigned_abs() as usize));
            }
            Wheel::Report => {
                let Some(m) = metrics else { return };
                // The program scrolls; card keys go on, each checking the screen first.
                if let Some(pane) = &mut chat_pane {
                    pane.note_terminal_wheel();
                }
                let (row, col) = m.cell_clamped(area, x, y, t.screen.cols(), t.screen.rows());
                let button = if lines > 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
                let notches = ((lines.unsigned_abs() as f32) / termkeys::WHEEL_LINES).round().max(1.0) as usize;
                let ev = MouseEvent {
                    kind: MouseKind::Press,
                    button: Some(button),
                    col,
                    row,
                    mods: termkeys::term_mods(mods),
                };
                if let Some(bytes) = input::encode_mouse(ev, &modes) {
                    t.write(&bytes.repeat(notches));
                }
            }
        }
    }

    /// The window got or lost the keyboard.
    pub fn term_focus(&mut self, on: bool) {
        self.window_focused = on;
        if !on && let Some(pane) = self.tabs.shown_mut().and_then(|tab| tab.pane.as_mut()) {
            pane.ui.suspend_motion();
        }
        if self.opencode_chat_active() {
            self.opencode_chat_focus(Instant::now(), on);
            return;
        }
        if let Some(tab) = self.tabs.shown()
            && let Some(b) = input::encode_focus(on, &tab.focused_term().screen.modes())
        {
            tab.focused_term().write(&b);
        }
    }

    pub fn terminal_scheme(&self) -> Scheme {
        self.term_colours.0
    }

    /// Fits each tab to its own area, so switching to a shell doesn't reflow a hidden session.
    pub fn layout_terminals(&mut self, shown: Rect, full: Rect, scale: f32) {
        let metrics = self.cell_font.metrics(f32::from(self.config.terminal_font_size), scale);
        let grid = |area| {
            let (cols, rows) = metrics.grid_size(inner(area));
            (cols.clamp(1, u16::MAX as usize), rows.clamp(1, u16::MAX as usize))
        };
        let open = self.session_width_enabled(full.w);
        let split = self.session_view.splitter.rects(full, mdshared_ui::splitter::Axis::Horizontal).0;
        let full_grid = grid(full);
        let mut focused_area = None;
        for tab in &mut self.tabs.list {
            if tab.is_opencode_chat() {
                continue;
            }
            let active = self.tabs.active == Some(tab.id);
            let area = if tab.pane.as_ref().is_some_and(|p| p.chat.enabled) {
                if !active || shown.h <= 0.0 {
                    continue;
                }
                shown
            } else if active && shown.h > 0.0 {
                shown
            } else if open && tab.pane.is_some() {
                split
            } else {
                full
            };
            if tab.shows_panes() {
                // Each pane its own size: a split resizes only the programs it divides.
                for (id, r) in tab.panes.layout(area) {
                    let (cols, rows) = grid(r);
                    if let Some(t) = tab.term_of_mut(id) {
                        t.resize(cols, rows);
                    }
                    if active && id == tab.panes.focus {
                        focused_area = Some(inner(r));
                    }
                }
            } else {
                let (cols, rows) = grid(area);
                tab.term.resize(cols, rows);
                // A shell in Chat's drawer keeps its own size: the drawer is a window on it.
                if active
                    && let Some(id) = tab.drawer_shell()
                    && let Some(t) = tab.panes.get(id)
                {
                    let scroll_x = tab.pane.as_ref().and_then(|p| p.chat.drawer_scroll_x());
                    focused_area = Some(crate::view::chat::shell_grid(&metrics, inner(area), &t.screen, scroll_x));
                }
            }
        }
        self.grid = (full_grid.0 as u16, full_grid.1 as u16);
        self.term_area = focused_area.unwrap_or_else(|| inner(shown));
        self.term_region = shown;
        self.metrics = Some(metrics);
    }

    /// A terminal's program wrote or ended: feeds them all and redraws what changed.
    pub fn term_woke(&mut self, cx: &mut Cx<'_, Msg>) {
        let w = crate::keytrace::time("pump_terms", || self.pump_terms());
        // While typing, the bells wait for the tick after the frame like the rest (`typing`).
        if self.typing.recent(cx.now()) {
            self.defer_tick(cx, w.output);
        } else {
            crate::keytrace::time("attention_tick", || self.attention_tick(cx));
        }
        // Output of the tab shown, or a title or end that redraws the strip: the tick a frame used
        // to run, now after the frame that draws the output. A hidden tab's output alone ticks at
        // the wakes, as it did.
        if w.output || w.strip || w.all {
            self.defer_tick(cx, w.output);
        }
        // Only a cursor that changed starts its blink again. A program that repaints around a
        // parked cursor (Claude Code's counter while it works) would otherwise cut every off
        // phase short, about once a second.
        if w.cursor {
            Self::cursor_moved(cx);
        }
        if w.all || self.metrics.is_none() {
            cx.request_redraw(self.term_region);
        } else {
            for r in w.rects {
                cx.request_redraw(r);
            }
        }
        if w.strip {
            cx.request_redraw(crate::tabs::strip_rect(TITLE_H, cx.size().0));
        }
        if w.list && !self.terminal_shown() {
            self.rebuild_view();
            cx.request_redraw(self.list_area);
        }
    }

    /// `--shell`, `--type` and `--sessions-tab` (see `main.rs`): a tab opened at the start.
    pub fn start_debug(&mut self, cx: &mut Cx<'_, Msg>) {
        if let Some(program) = self.debug_shell.take() {
            let account = self.current().slug.clone();
            let demo = self.source.is_demo();
            let cwd = if demo { std::env::temp_dir() } else { self.source.home() };
            let mut launch = claude_switch_core::launch::shell(&cwd);
            launch.program = program.clone().into();
            launch.label = program.clone();
            if demo
                && launch
                    .program
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case("cmd.exe"))
            {
                launch.args.push("/d".into()); // No user-defined cmd AutoRun commands in the demo.
            }
            match self.open_tab(&launch, None, Some(&account)) {
                Ok(tab) => self.debug_tab = Some(tab),
                Err(e) => self.error("Could not start it", format!("{program}: {e}")),
            }
            if self.debug_list {
                self.show_sessions();
            }
        }
        if let Some(at) = self.typed_due(cx.now()) {
            cx.wake_at(at);
        }
    }

    /// Restarts the cursor's blink, after a key or output that moved or changed the cursor.
    pub fn cursor_moved(cx: &mut Cx<'_, Msg>) {
        cx.anim().forget(CURSOR);
    }

    /// The text of the `--type` flag, sent only to the tab opened by `--shell`.
    pub fn typed_due(&mut self, now: Instant) -> Option<Instant> {
        while let Some((at, _)) = self.debug_type.first() {
            if *at > now {
                return Some(*at);
            }
            let (_, bytes) = self.debug_type.remove(0);
            if let Some(tab) = self.debug_input_tab().and_then(|id| self.tabs.list.iter().find(|tab| tab.id == id)) {
                tab.term.write(&bytes);
            }
        }
        None
    }

    fn debug_input_tab(&self) -> Option<u64> {
        self.debug_tab.filter(|id| self.tabs.list.iter().any(|tab| tab.id == *id))
    }

    /// The tab a session is open in, as the safeguard sees it.
    pub fn tab_of_session(&self, session: &str) -> Option<u64> {
        self.tabs
            // Sleeping and waiting tabs hold their session while its process is stopped.
            .by_session(session, |t| {
                t.term.running()
                    || t.memory.asleep().is_some()
                    || t.stream.as_ref().is_some_and(|stream| stream.waiting.is_some())
                    || self.source.is_demo() && t.term.ended.is_none()
            })
            .map(|t| t.id)
    }

    /// The account of the tab a session is open in.
    pub fn tab_account(&self, session: &str) -> Option<String> {
        let tab = self.tab_of_session(session)?;
        self.tabs
            .list
            .iter()
            .find(|t| t.id == tab)
            .map(|t| t.account.clone().unwrap_or_else(|| self.current().slug.clone()))
    }

    /// Shows the list again (from the top bar's controls that work on it).
    pub fn show_sessions(&mut self) {
        self.show_tab(SESSIONS);
    }
}

#[cfg(all(test, windows))]
thread_local! {
    pub(crate) static RESTORE_TEST_PROCESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static RESTORE_TEST_CWD: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

mod paint;

#[cfg(test)]
mod tests;
