//! Native OpenCode chat tabs: the small boundary (`ChatPane`) between the window/tab host and
//! the chat pane, plus tab opening, drawing/input routing, and the companion terminal launch.
//!
//! The real pane (`view::opencode::OpenCodePane`) plugs into [`make_pane`] in the joining stage;
//! until then (and always in demo mode), [`StubPane`] stands in without starting any server or
//! subprocess.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdshared_ui::chrome::TITLE_H;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::{Button, Cx, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::platform;
use mdshared_ui::termview::Scheme;
use mdshared_ui::textfield::Preedit;
use mdshared_ui::theme::Palette;

use crate::dialogs::{Dialog, Pending};
use crate::opencode_chat::types::{Attach, Unsent};
use crate::state::{AppState, Msg};
use crate::tabs::NewTab;
use crate::term::Term;
use crate::view::{Reading, look};

/// Maximum byte length of an OpenCode session, project, or message id we persist or pass to CLI.
pub const MAX_ID_LEN: usize = 256;

/// Confirmation text shown once before the first `opencode --session` terminal launch.
pub const TERMINAL_WARNING: &str = "Opening the terminal can restart OpenCode's background server if its version differs. Anything OpenCode is doing could be interrupted.";

/// Wake callback that notifies the window loop via [`Msg::OpenCode`].
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Test/joining hook that constructs a [`ChatPane`] for a newly opened or restored chat tab.
pub type PaneFactory = Box<dyn FnMut(Attach, Option<String>, Wake) -> Box<dyn ChatPane>>;

/// Frame context passed when drawing a [`ChatPane`], matching what `view::Pane` reads from the host.
#[derive(Clone, Copy)]
pub struct DrawCtx {
    pub now: Instant,
    pub mouse: (f32, f32),
    pub focused: bool,
    pub motion: bool,
    pub blink: Option<Duration>,
    pub diff: look::Diff,
    pub scheme: Scheme,
    pub reading: Reading,
    pub high_contrast: bool,
}

/// Actions a [`ChatPane`] can ask the window host to perform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostAction {
    /// Open this session in an OpenCode terminal tab beside the chat tab.
    OpenTerminal,
    /// Put text on the system clipboard.
    Copy(String),
    /// Open an external `http://` or `https://` link.
    OpenLink(String),
}

/// Result of routing a user input event or timer tick into a [`ChatPane`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputOutcome {
    pub handled: bool,
    pub redraw: bool,
    /// Saved-tab state (draft, unsent, session) may have changed.
    pub save: bool,
    /// A new message send has been staged in `attach()` and must be checkpointed to disk before
    /// [`ChatPane::dispatch_staged_send`] sends `Command::Send` over the port.
    pub checkpoint_send: bool,
    pub actions: Vec<HostAction>,
}

impl InputOutcome {
    pub fn ignored() -> Self {
        Self::default()
    }

    pub fn handled(redraw: bool) -> Self {
        Self { handled: true, redraw, save: false, checkpoint_send: false, actions: Vec::new() }
    }
}

/// Result of draining background updates for a [`ChatPane`] (called for hidden tabs too).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drained {
    /// The pane content changed and should redraw if shown.
    pub changed: bool,
    /// Tab strip state (title, running indicator) changed.
    pub strip: bool,
    /// Saved-tab metadata (session id, project, unsent messages, draft) changed.
    pub save: bool,
    pub actions: Vec<HostAction>,
}

/// Host-facing interface of a native OpenCode chat pane.
///
/// Method shapes mirror how `view::Pane` receives draw, keys, IME text, pointer, wheel, focus,
/// lost press, and timer deadlines so `view::opencode::OpenCodePane` drops in without host rewrites.
pub trait ChatPane {
    /// Draws the pane in `area` (including any pane-local context menu drawn last).
    /// Returns true while animating (requests another frame).
    fn draw(&mut self, p: &mut Painter, pal: &Palette, area: Rect, ctx: DrawCtx) -> bool;

    fn key(&mut self, now: Instant, key: &KeyPress) -> InputOutcome;
    fn text(&mut self, now: Instant, text: &str) -> InputOutcome;
    fn preedit(&mut self, _preedit: Option<Preedit>) -> InputOutcome {
        InputOutcome::ignored()
    }
    fn ime_disabled(&mut self) -> InputOutcome {
        InputOutcome::ignored()
    }
    fn has_preedit(&self) -> bool {
        false
    }
    fn clear_preedit(&mut self) -> bool {
        self.ime_disabled().redraw
    }
    fn take_ime_cancel(&mut self) -> bool {
        false
    }
    fn ime_caret(&self) -> Option<Rect> {
        None
    }
    fn paste(&mut self, now: Instant, text: &str, html: Option<&str>) -> InputOutcome;
    fn pointer_press(&mut self, now: Instant, x: f32, y: f32, button: Button, clicks: u32, mods: Mods) -> InputOutcome;
    fn pointer_move(&mut self, now: Instant, x: f32, y: f32, mods: Mods) -> InputOutcome;
    fn pointer_release(&mut self, now: Instant, x: f32, y: f32, button: Button, mods: Mods) -> InputOutcome;

    fn pointer_leave(&mut self) -> bool {
        false
    }

    fn wheel(&mut self, now: Instant, x: f32, y: f32, dx: f32, dy: f32, mods: Mods) -> bool;
    fn focus(&mut self, now: Instant, focused: bool) -> bool;

    /// Cancels every held drag or press when the window loses focus or switches tabs.
    fn press_lost(&mut self);

    /// Handles Menu / Shift+F10 when this pane has keyboard focus.
    fn context_menu_key(&mut self, _now: Instant) -> bool {
        false
    }

    /// Runs time-based work (caret blink, drag edge-scroll, scrollbar paging) when `deadline` fires.
    fn tick(&mut self, now: Instant) -> InputOutcome;

    /// Next instant the host should wake this pane.
    fn deadline(&self) -> Option<Instant>;

    /// Drains updates from the background worker; called for both shown and hidden tabs.
    fn drain(&mut self, now: Instant) -> Drained;

    fn cursor(&self, _x: f32, _y: f32) -> Cursor {
        Cursor::Default
    }

    /// Session title from OpenCode, if known; the tab strip falls back to the launch label when None.
    fn title(&self) -> Option<&str>;

    /// Non-empty draft text in the message box, kept across restarts.
    fn draft(&self) -> Option<String>;

    /// Session identity and unsent/uncertain messages kept in the saved tab row.
    fn attach(&self) -> Attach;

    /// True while a turn is currently running in OpenCode.
    fn running(&self) -> bool;

    /// Number of unsent or uncertain messages whose loss closing this tab should warn about.
    fn unsent_count(&self) -> usize {
        self.attach().unsent.len()
    }

    /// Merges a saved draft and unsent messages from a duplicate tab row for this session
    /// without sending anything automatically.
    fn merge_saved(&mut self, _draft: Option<&str>, _unsent: &[Unsent]) {}

    /// Tags newly staged Send/TakeBack operations with the host checkpoint generation that must
    /// complete on disk before dispatch.
    fn tag_staged_ops(&mut self, _seq: u64) {}

    /// Dispatches staged Send/TakeBack operations whose checkpoint generation `<= up_to_gen`.
    fn dispatch_staged_ops(&mut self, _up_to_gen: u64) -> bool {
        false
    }

    /// Rolls back staged Send/TakeBack operations whose checkpoint write failed (`<= up_to_gen`).
    fn rollback_staged_ops(&mut self, _up_to_gen: u64, _notice: &str) -> bool {
        false
    }
}

/// Validates an OpenCode session/project/message id: non-empty, bounded, printable, and never
/// option-like (so CLI `--session <id>` cannot misread it as a flag).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LEN && !id.starts_with('-') && !id.chars().any(char::is_control)
}

/// Plain stand-in [`ChatPane`] used in demo mode and until the real pane joins.
pub struct StubPane {
    pub attach: Attach,
    pub draft: String,
    pub title: Option<String>,
    pub running: bool,
    pub demo: bool,
    pub focused: bool,
    pub pressed: bool,
}

impl StubPane {
    pub fn new(attach: Attach, draft: Option<String>, demo: bool) -> Self {
        Self {
            attach,
            draft: draft.unwrap_or_default(),
            title: None,
            running: false,
            demo,
            focused: false,
            pressed: false,
        }
    }
}

impl ChatPane for StubPane {
    fn draw(&mut self, p: &mut Painter, pal: &Palette, area: Rect, _ctx: DrawCtx) -> bool {
        p.fill(area, pal.page);
        let pad = 20.0;
        let width = (area.w - 2.0 * pad).max(0.0);
        let heading = self.title.as_deref().unwrap_or("OpenCode chat");
        p.text(Face::Semibold, 15.0, area.x + pad, area.y + pad + 10.0, heading, pal.text, width);
        let sub = if self.demo {
            format!("Demo OpenCode chat in {} — nothing started", self.attach.folder.display())
        } else {
            format!("OpenCode chat in {}", self.attach.folder.display())
        };
        p.text(Face::Ui, 12.5, area.x + pad, area.y + pad + 34.0, &sub, pal.muted, width);
        if let Some(session) = &self.attach.session {
            let line = format!("Session: {session}");
            p.text(Face::Ui, 12.0, area.x + pad, area.y + pad + 56.0, &line, pal.muted, width);
        }
        if !self.draft.is_empty() {
            let line = format!("Draft: {}", self.draft);
            p.text(Face::Ui, 13.0, area.x + pad, area.y + pad + 82.0, &line, pal.text, width);
        }
        false
    }

    fn key(&mut self, _now: Instant, key: &KeyPress) -> InputOutcome {
        let mut out = InputOutcome::handled(false);
        match key.name {
            Some(KeyName::Backspace) if !key.mods.ctrl && !key.mods.alt => {
                if self.draft.pop().is_some() {
                    out.redraw = true;
                    out.save = true;
                }
            }
            Some(KeyName::Enter) if key.mods.shift => {
                self.draft.push('\n');
                out.redraw = true;
                out.save = true;
            }
            _ if !key.mods.ctrl && !key.mods.alt => {
                if let Some(text) = key.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
                    self.draft.push_str(text);
                    out.redraw = true;
                    out.save = true;
                }
            }
            _ => {}
        }
        out
    }

    fn text(&mut self, _now: Instant, text: &str) -> InputOutcome {
        if text.is_empty() {
            return InputOutcome::handled(false);
        }
        self.draft.push_str(text);
        InputOutcome { handled: true, redraw: true, save: true, checkpoint_send: false, actions: Vec::new() }
    }

    fn paste(&mut self, now: Instant, text: &str, _html: Option<&str>) -> InputOutcome {
        self.text(now, text)
    }

    fn pointer_press(
        &mut self,
        _now: Instant,
        _x: f32,
        _y: f32,
        button: Button,
        _clicks: u32,
        _mods: Mods,
    ) -> InputOutcome {
        if button == Button::Left {
            self.pressed = true;
        }
        InputOutcome::handled(false)
    }

    fn pointer_move(&mut self, _now: Instant, _x: f32, _y: f32, _mods: Mods) -> InputOutcome {
        InputOutcome::ignored()
    }

    fn pointer_release(&mut self, _now: Instant, _x: f32, _y: f32, button: Button, _mods: Mods) -> InputOutcome {
        if button == Button::Left && self.pressed {
            self.pressed = false;
            return InputOutcome::handled(false);
        }
        InputOutcome::ignored()
    }

    fn wheel(&mut self, _now: Instant, _x: f32, _y: f32, _dx: f32, _dy: f32, _mods: Mods) -> bool {
        true
    }

    fn focus(&mut self, _now: Instant, focused: bool) -> bool {
        let changed = self.focused != focused;
        self.focused = focused;
        changed
    }

    fn press_lost(&mut self) {
        self.pressed = false;
    }

    fn tick(&mut self, _now: Instant) -> InputOutcome {
        InputOutcome::ignored()
    }

    fn deadline(&self) -> Option<Instant> {
        None
    }

    fn drain(&mut self, _now: Instant) -> Drained {
        Drained::default()
    }

    fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    fn draft(&self) -> Option<String> {
        (!self.draft.is_empty()).then(|| self.draft.clone())
    }

    fn attach(&self) -> Attach {
        self.attach.clone()
    }

    fn running(&self) -> bool {
        self.running
    }

    fn merge_saved(&mut self, draft: Option<&str>, unsent: &[Unsent]) {
        if let Some(d) = draft.filter(|s| !s.trim().is_empty())
            && self.draft.trim() != d.trim()
        {
            if self.draft.is_empty() {
                self.draft = d.to_owned();
            } else {
                self.draft.push_str("\n\n");
                self.draft.push_str(d);
            }
        }
        for u in unsent {
            if u.id.is_empty() || u.text.is_empty() {
                continue;
            }
            if let Some(existing) = self.attach.unsent.iter_mut().find(|x| x.id == u.id) {
                existing.cancelling |= u.cancelling;
            } else {
                self.attach.unsent.push(u.clone());
            }
        }
    }
}

/// Constructs the pane for an OpenCode chat tab. Demo mode starts nothing and never touches the hub.
pub fn make_pane(mut attach: Attach, draft: Option<String>, wake: Wake, demo: bool) -> Box<dyn ChatPane> {
    if attach.session.is_none() && attach.planned_session.is_none() {
        attach.planned_session = Some(crate::opencode_chat::new_session_id());
    }
    if demo {
        return Box::new(StubPane::new(attach, draft, true));
    }
    let pane_attach = attach.clone();
    let port = crate::opencode_chat::hub::open(
        attach.clone(),
        Box::new(crate::opencode_chat::session::Chat::new(attach)),
        move || wake(),
    );
    Box::new(crate::view::opencode::OpenCodePane::with_attach(port, pane_attach, draft.unwrap_or_default()))
}

impl AppState {
    pub(crate) fn opencode_chat_wake(&self) -> Wake {
        let proxy = self.proxy.clone();
        Arc::new(move || {
            if let Some(proxy) = &proxy
                && let Ok(proxy) = proxy.lock()
            {
                proxy.send(Msg::OpenCode);
            }
        })
    }

    /// True when the currently shown tab is an OpenCode chat tab.
    pub fn opencode_chat_active(&self) -> bool {
        self.tabs.shown().is_some_and(crate::tabs::Tab::is_opencode_chat)
    }

    /// Opens an OpenCode chat tab for `attach` (with optional restored `draft`) and shows it.
    /// Uses an empty terminal (no subprocess); demo mode starts nothing.
    pub fn open_opencode_chat_tab(&mut self, mut attach: Attach, draft: Option<String>) -> Result<u64, String> {
        if !self.source.is_demo() && !attach.folder.is_dir() {
            return Err(format!("{} is not an available folder.", attach.folder.display()));
        }
        if attach.session.is_none() && attach.planned_session.is_none() {
            attach.planned_session = Some(crate::opencode_chat::new_session_id());
        }
        let folder = attach.folder.clone();
        let label = crate::opencode_tab::label(&folder);
        let color = self.pal().muted;
        let wake = self.opencode_chat_wake();
        let demo = self.source.is_demo();
        let mut pane = match self.opencode_pane_factory.as_mut() {
            Some(factory) => factory(attach, draft, wake),
            None => make_pane(attach, draft, wake, demo),
        };
        if self.window_focused {
            pane.focus(Instant::now(), true);
        }
        let before = self.tabs.active;
        let id = self.tabs.open(NewTab { label, color, session: None, account: None }, Term::empty(self.grid));
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.opencode = Some(folder.clone());
            tab.folder = Some(folder);
            tab.opencode_chat = Some(pane);
        }
        self.report_switch(before);
        self.see_shown();
        Ok(id)
    }

    /// "Open in terminal" for an OpenCode chat tab: off without a session, asks once before the
    /// first launch because `opencode --session` can replace a running server of another version.
    pub fn ask_open_opencode_terminal(&mut self, id: u64) {
        let Some((session, folder)) = self.tabs.get(id).and_then(|tab| {
            let pane = tab.opencode_chat.as_ref()?;
            let attach = pane.attach();
            let session = attach.session.filter(|s| valid_id(s))?;
            Some((session, attach.folder))
        }) else {
            return;
        };
        if !self.opencode_terminal_warned {
            self.dialog = Some(Dialog::Confirm {
                title: "Open in terminal?".into(),
                text: TERMINAL_WARNING.into(),
                ok: "Open".into(),
                then: Pending::OpenOpencodeTerminal { tab: id, session, folder },
            });
            return;
        }
        self.open_opencode_terminal_now(id, &session, &folder);
    }

    /// Called when the user confirms the one-time server-restart warning.
    pub(crate) fn confirm_open_opencode_terminal(&mut self, tab: u64, session: String, folder: PathBuf) {
        self.opencode_terminal_warned = true;
        self.open_opencode_terminal_now(tab, &session, &folder);
    }

    /// Opens a companion `opencode --session <id> <folder>` terminal tab beside `chat_tab`.
    pub(crate) fn open_opencode_terminal_now(&mut self, chat_tab: u64, session: &str, folder: &Path) {
        if !valid_id(session) {
            self.error("Could not open OpenCode in terminal", "The session id is not valid.".into());
            return;
        }
        match self.open_opencode_tab(folder, crate::opencode_tab::Start::Session(session.to_owned())) {
            Ok(new_id) => {
                if let Some(tab) = self.tabs.get_mut(new_id) {
                    tab.opencode_companion = Some(session.to_owned());
                }
                self.tabs.place_after(new_id, chat_tab);
            }
            Err(e) => self.error("Could not open OpenCode in terminal", e),
        }
    }

    pub fn draw_opencode_chat(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, area: Rect, pal: &Palette) {
        self.opencode_chat_area = area;
        let ctx = DrawCtx {
            now: cx.now(),
            mouse: self.background_pointer(),
            focused: self.window_focused && self.nothing_over(),
            motion: cx.anim().animates(),
            blink: self.blink,
            diff: look::Diff::from_ansi(&self.term_colours.0.ansi),
            scheme: self.term_colours.0,
            reading: Reading::from_key(&self.win_file.chat_reading),
            high_contrast: self.high_contrast,
        };
        let Some(pane) = self.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut()) else { return };
        let animating = pane.draw(p, pal, area, ctx);
        if animating && ctx.motion {
            cx.animating(area);
        }
        if let Some(at) = pane.deadline() {
            cx.wake_at(at);
        }
    }

    pub fn opencode_chat_key(&mut self, cx: &mut Cx<'_, Msg>, k: &KeyPress) {
        let now = cx.now();
        let Some((tab_id, out)) =
            self.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut().map(|p| (t.id, p.key(now, k))))
        else {
            return;
        };
        self.finish_opencode_input(tab_id, now, out);
    }

    pub fn opencode_chat_text(&mut self, cx: &mut Cx<'_, Msg>, text: &str) {
        let now = cx.now();
        let Some((tab_id, out)) =
            self.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut().map(|p| (t.id, p.text(now, text))))
        else {
            return;
        };
        self.finish_opencode_input(tab_id, now, out);
    }

    pub(crate) fn active_opencode_ime_tab(&self) -> Option<u64> {
        (self.terminal_shown() && self.opencode_chat_active() && self.nothing_over() && !self.picture_overlay())
            .then_some(self.tabs.active)
            .flatten()
    }

    /// Clears local preedit and requests native IME cancellation when focus leaves an OpenCode chat tab.
    pub(crate) fn opencode_ime_leave(&mut self, leaving_tab: Option<u64>) {
        let mut was_composing = false;
        if let Some(id) = leaving_tab {
            if self.opencode_ime_composing == Some(id) {
                was_composing = true;
                self.opencode_ime_composing = None;
            }
            if let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
                if pane.has_preedit() {
                    was_composing = true;
                }
                pane.clear_preedit();
                let _ = pane.take_ime_cancel();
            }
            if self.opencode_ime_owner == Some(id) {
                self.opencode_ime_owner = None;
                self.opencode_ime_cancel_needed = true;
            }
        }
        if let Some(id) = self.opencode_ime_composing.take() {
            was_composing = true;
            if let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
                pane.clear_preedit();
                let _ = pane.take_ime_cancel();
            }
        }
        if was_composing {
            self.opencode_ime_cancel_needed = true;
            self.opencode_ime_cancel_had_composition = true;
        }
    }

    /// Disarms any pending post-cancel commit drop when another input event arrives.
    pub(crate) fn opencode_ime_disarm_drop(&mut self) {
        self.opencode_ime_drop_next_commit = false;
    }

    /// Records the host's native IME cancellation outcome. Arms dropping a single immediately
    /// following flushed commit ONLY when an active OpenCode composition was confirmed cancelled.
    pub(crate) fn opencode_ime_finish_cancel(&mut self, confirmed: bool) {
        let had_comp = std::mem::take(&mut self.opencode_ime_cancel_had_composition);
        if had_comp && confirmed {
            self.opencode_ime_drop_next_commit = true;
        }
    }

    /// Handles an `Event::Preedit` update and tracks which OpenCode chat tab owns the active composition.
    /// Returns true if an OpenCode pane handled or cleared preedit state.
    pub(crate) fn opencode_ime_note_preedit(&mut self, now: Instant, preedit: Option<Preedit>) -> bool {
        let is_some = preedit.is_some();
        if is_some {
            self.opencode_ime_drop_next_commit = false;
        }
        if let Some(id) = self.active_opencode_ime_tab() {
            self.other_ime_composing = false;
            self.opencode_ime_owner = Some(id);
            self.opencode_ime_composing = is_some.then_some(id);
            let Some(out) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut().map(|p| p.preedit(preedit)))
            else {
                return false;
            };
            self.finish_opencode_input(id, now, out);
            return true;
        }
        if let Some(prev) = self.opencode_ime_composing {
            self.opencode_ime_leave(Some(prev));
            if is_some {
                // A non-OpenCode tab has started its own composition: never arm dropping its commit.
                self.opencode_ime_cancel_had_composition = false;
                self.opencode_ime_drop_next_commit = false;
                self.other_ime_composing = true;
                return false;
            }
            return true;
        }
        self.other_ime_composing = is_some;
        false
    }

    /// Handles `Event::ImeDisabled` by clearing preedit on any composing OpenCode chat tab.
    pub(crate) fn opencode_ime_note_disabled(&mut self, now: Instant) -> bool {
        self.opencode_ime_drop_next_commit = false;
        self.other_ime_composing = false;
        let mut handled = false;
        if let Some(prev) = self.opencode_ime_composing.take()
            && let Some(pane) = self.tabs.get_mut(prev).and_then(|t| t.opencode_chat.as_mut())
        {
            handled |= pane.clear_preedit();
        }
        if let Some(id) = self.active_opencode_ime_tab()
            && let Some(out) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut().map(|p| p.ime_disabled()))
        {
            self.finish_opencode_input(id, now, out);
            handled = true;
        }
        handled
    }

    /// True if an incoming `Event::Text` commit belongs to a cancelled or no-longer-active
    /// OpenCode IME composition and must be dropped before reaching another tab or field.
    /// Never uses a time window, and never drops in a tab whose own composition is active.
    pub(crate) fn opencode_ime_should_drop_commit(&mut self) -> bool {
        let current = self.active_opencode_ime_tab();
        if let Some(comp_id) = self.opencode_ime_composing {
            if current != Some(comp_id) {
                self.opencode_ime_leave(Some(comp_id));
                self.opencode_ime_cancel_had_composition = false;
                self.opencode_ime_drop_next_commit = false;
                if current.is_none() && self.other_ime_composing {
                    self.other_ime_composing = false;
                    return false;
                }
                return true;
            }
            if let Some(pane) = self.tabs.get_mut(comp_id).and_then(|t| t.opencode_chat.as_mut())
                && pane.take_ime_cancel()
            {
                self.opencode_ime_cancel_needed = true;
                self.opencode_ime_cancel_had_composition = false;
                self.opencode_ime_drop_next_commit = false;
                self.opencode_ime_composing = None;
                return true;
            }
            // Active OpenCode tab owns this composition: accept commit.
            self.opencode_ime_drop_next_commit = false;
            self.opencode_ime_composing = None;
            return false;
        }
        if current.is_none() && self.other_ime_composing {
            // Active non-OpenCode tab owns its own composition: never drop its commit.
            self.other_ime_composing = false;
            self.opencode_ime_drop_next_commit = false;
            return false;
        }
        std::mem::take(&mut self.opencode_ime_drop_next_commit)
    }

    /// Synchronizes IME focus transitions out of OpenCode editors (tab switch, overlay, or internal
    /// field switch) and asks the host to cancel any native composition before focus moves on.
    pub(crate) fn sync_opencode_ime_transition(&mut self, cx: &mut Cx<'_, Msg>) {
        let current = self.active_opencode_ime_tab();
        if self.opencode_ime_owner != current {
            if let Some(prev) = self.opencode_ime_owner {
                self.opencode_ime_leave(Some(prev));
            }
            self.opencode_ime_owner = current;
        }
        if let Some(id) = current
            && let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut())
            && pane.take_ime_cancel()
        {
            self.opencode_ime_cancel_needed = true;
            self.opencode_ime_cancel_had_composition = true;
            self.opencode_ime_composing = None;
        }
        if std::mem::take(&mut self.opencode_ime_cancel_needed) {
            let cancelled = cx.cancel_ime_composition();
            #[cfg(not(target_os = "windows"))]
            let confirmed = if cancelled {
                true
            } else if self.opencode_ime_cancel_had_composition {
                // On platforms where `cancel_ime_composition` is unsupported, detaching IME
                // discards the in-flight composition.
                cx.set_ime_focus(None);
                true
            } else {
                false
            };
            #[cfg(target_os = "windows")]
            let confirmed = cancelled;
            self.opencode_ime_finish_cancel(confirmed);
        }
    }

    pub fn opencode_chat_ime_caret(&self) -> Option<Rect> {
        self.tabs.shown()?.opencode_chat.as_ref()?.ime_caret()
    }

    pub fn opencode_chat_paste(&mut self, now: Instant) -> bool {
        if !self.opencode_chat_active() {
            return false;
        }
        let Some(text) = platform::clipboard_text() else { return true };
        let html = platform::clipboard_html();
        let Some((tab_id, out)) = self
            .tabs
            .shown_mut()
            .and_then(|t| t.opencode_chat.as_mut().map(|p| (t.id, p.paste(now, &text, html.as_deref()))))
        else {
            return true;
        };
        self.finish_opencode_input(tab_id, now, out);
        true
    }

    pub fn opencode_chat_press(&mut self, cx: &mut Cx<'_, Msg>, x: f32, y: f32, button: Button, clicks: u32) {
        let (now, mods) = (cx.now(), cx.mods());
        let Some((tab_id, out)) = self
            .tabs
            .shown_mut()
            .and_then(|t| t.opencode_chat.as_mut().map(|p| (t.id, p.pointer_press(now, x, y, button, clicks, mods))))
        else {
            return;
        };
        self.finish_opencode_input(tab_id, now, out);
    }

    pub fn opencode_chat_move(&mut self, cx: &mut Cx<'_, Msg>, x: f32, y: f32) -> bool {
        let (now, mods) = (cx.now(), cx.mods());
        let Some((tab_id, out)) = self
            .tabs
            .shown_mut()
            .and_then(|t| t.opencode_chat.as_mut().map(|p| (t.id, p.pointer_move(now, x, y, mods))))
        else {
            return false;
        };
        let redraw = out.redraw;
        self.finish_opencode_input(tab_id, now, out);
        redraw
    }

    pub fn opencode_chat_release(&mut self, cx: &mut Cx<'_, Msg>, x: f32, y: f32, button: Button) -> bool {
        let (now, mods) = (cx.now(), cx.mods());
        let Some((tab_id, out)) = self
            .tabs
            .shown_mut()
            .and_then(|t| t.opencode_chat.as_mut().map(|p| (t.id, p.pointer_release(now, x, y, button, mods))))
        else {
            return false;
        };
        let handled = out.handled;
        self.finish_opencode_input(tab_id, now, out);
        handled
    }

    pub fn opencode_chat_pointer_leave(&mut self) {
        if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut()) {
            pane.pointer_leave();
        }
    }

    pub fn opencode_chat_wheel(&mut self, cx: &mut Cx<'_, Msg>, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        let (now, mods) = (cx.now(), cx.mods());
        self.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut()).is_some_and(|p| p.wheel(now, x, y, dx, dy, mods))
    }

    pub fn opencode_chat_focus(&mut self, now: Instant, on: bool) {
        if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut()) {
            pane.focus(now, on);
        }
    }

    pub fn opencode_chat_press_lost(&mut self) {
        for tab in &mut self.tabs.list {
            if let Some(pane) = &mut tab.opencode_chat {
                pane.press_lost();
            }
        }
    }

    pub fn opencode_chat_context_menu_key(&mut self, now: Instant) -> bool {
        self.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut()).is_some_and(|p| p.context_menu_key(now))
    }

    pub fn opencode_chat_deadline(&self) -> Option<Instant> {
        if !self.terminal_shown() {
            return None;
        }
        self.tabs.shown()?.opencode_chat.as_ref()?.deadline()
    }

    pub fn opencode_chat_cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        let pane = self.tabs.shown()?.opencode_chat.as_ref()?;
        self.opencode_chat_area.contains(x, y).then(|| pane.cursor(x, y))
    }

    /// Runs due paint/interaction timer ticks for the shown OpenCode chat pane only.
    /// Hidden chat tabs drain via `Msg::OpenCode` and catch up when shown.
    pub fn opencode_chat_tick(&mut self, cx: &mut Cx<'_, Msg>, now: Instant) -> bool {
        let _ = cx;
        self.opencode_chat_tick_at(now)
    }

    pub(crate) fn opencode_chat_tick_at(&mut self, now: Instant) -> bool {
        if !self.terminal_shown() {
            return false;
        }
        let Some((tab_id, out)) = self.tabs.shown_mut().and_then(|tab| {
            let pane = tab.opencode_chat.as_mut()?;
            pane.deadline().is_some_and(|at| at <= now).then(|| (tab.id, pane.tick(now)))
        }) else {
            return false;
        };
        let mut redraw = out.redraw;
        if !out.actions.is_empty() {
            self.apply_opencode_actions(tab_id, now, out.actions);
            redraw = true;
        }
        if out.save {
            self.autosave_soon(now);
        }
        redraw
    }

    /// Drains background updates for every OpenCode chat tab, including hidden ones.
    pub fn opencode_chat_woke(&mut self, cx: &mut Cx<'_, Msg>) {
        let now = cx.now();
        let (shown_changed, strip_changed) = self.drain_opencode_chats(now);
        if shown_changed {
            cx.request_redraw_all();
        } else if strip_changed {
            cx.request_redraw(crate::tabs::strip_rect(TITLE_H, cx.size().0));
        }
        self.timers(cx);
    }

    /// Drains all OpenCode chat tabs without needing a window handle. Returns `(shown_changed, strip_changed)`.
    pub(crate) fn drain_opencode_chats(&mut self, now: Instant) -> (bool, bool) {
        let active = self.tabs.active;
        let mut shown_changed = false;
        let mut strip_changed = false;
        let mut save = false;
        let mut pending_actions = Vec::new();
        for tab in &mut self.tabs.list {
            let Some(pane) = &mut tab.opencode_chat else { continue };
            let d = pane.drain(now);
            if d.changed && active == Some(tab.id) {
                shown_changed = true;
            }
            strip_changed |= d.strip;
            save |= d.save;
            if !d.actions.is_empty() {
                pending_actions.push((tab.id, d.actions));
            }
        }
        for (tab_id, actions) in pending_actions {
            self.apply_opencode_actions(tab_id, now, actions);
            shown_changed = true;
        }
        if save {
            self.autosave_soon(now);
        }
        (shown_changed, strip_changed)
    }

    pub(crate) fn finish_opencode_input(&mut self, tab_id: u64, now: Instant, out: InputOutcome) {
        if out.checkpoint_send {
            // Persist the staged Send / TakeBack record to disk BEFORE dispatching it over the
            // port. If another save is already in progress, this queues dispatch behind that
            // write's completion plus the subsequent checkpoint write.
            self.checkpoint_opencode(tab_id, now);
        } else if out.save {
            self.autosave_soon(now);
        }
        if !out.actions.is_empty() {
            self.apply_opencode_actions(tab_id, now, out.actions);
        }
    }

    pub(crate) fn apply_opencode_actions(&mut self, tab_id: u64, now: Instant, actions: Vec<HostAction>) {
        let demo = self.source.is_demo();
        self.apply_opencode_actions_with(tab_id, now, actions, platform::set_clipboard_text, move |url| {
            if demo {
                return Ok(());
            }
            crate::shell_open::open_url("Could not open the link", url).map(|_| ()).map_err(|e| e.to_string())
        });
    }

    pub(crate) fn apply_opencode_actions_with(
        &mut self,
        tab_id: u64,
        now: Instant,
        actions: Vec<HostAction>,
        mut copy: impl FnMut(&str) -> bool,
        mut open_link: impl FnMut(&str) -> Result<(), String>,
    ) {
        for action in actions {
            match action {
                HostAction::OpenTerminal => self.ask_open_opencode_terminal(tab_id),
                HostAction::Copy(text) => {
                    if !copy(&text) {
                        self.toast("Could not copy: the clipboard did not take the text".into(), now);
                    }
                }
                HostAction::OpenLink(url) => {
                    if let Err(e) = open_link(&url) {
                        self.toast(format!("Could not open link: {e}"), now);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
