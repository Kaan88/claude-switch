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
use mdshared_ui::theme::Palette;

use crate::dialogs::{Dialog, Pending};
use crate::opencode_chat::types::{Attach, DraftText, Unsent};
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
pub type PaneFactory = Box<dyn FnMut(Attach, Option<DraftText>, Wake) -> Box<dyn ChatPane>>;

/// Frame context passed when drawing a [`ChatPane`], matching what `view::Pane` reads from the host.
#[derive(Clone, Copy)]
pub struct DrawCtx {
    pub now: Instant,
    pub mouse: (f32, f32),
    pub focused: bool,
    pub usage_open: bool,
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
    Checkpoint,
    ChoosePictures,
    NativeAction(u32),
    NativeModelPickerOpened,
    ReviewWork,
    /// Open another native chat in the source folder. None requests a fresh tab.
    OpenSession(Option<crate::opencode_chat::types::SessionTarget>),
    /// Open this session in an OpenCode terminal tab beside the chat tab.
    OpenTerminal,
    /// Put text on the system clipboard.
    Copy(String),
    /// Write the selection to the clipboard before deleting it.
    Cut(String),
    /// Open an external `http://` or `https://` link.
    OpenLink(String),
    /// Show a worker job (by id, in this bridge state folder when known) in the Workers tab.
    ShowWorkerJob(String, Option<PathBuf>),
    DiffComment(crate::opencode_chat::panels::DiffComment),
    Fork {
        prompt: String,
        draft: DraftText,
    },
    OpenModeMenu([i32; 4]),
    AcceptPlan {
        revision: u64,
        mode: crate::native_chat_tab::NativeMode,
    },
    PickMode(crate::view::opencode::NativeMode),
    Handover,
    Clear {
        from_editor: bool,
    },
    OpenGoal {
        text: Option<String>,
        from_editor: bool,
    },
    TogglePinCommand(String),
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
/// Method shapes mirror how `view::Pane` receives draw, keys, clipboard, pointer, wheel, focus,
/// lost press, and timer deadlines so `view::opencode::OpenCodePane` drops in without host rewrites.
pub trait ChatPane {
    /// An unsaved edit or feedback draft would be lost on a fresh session.
    fn has_plan_draft(&self) -> bool {
        false
    }
    #[cfg(test)]
    fn stage_plan_draft(&mut self) {}

    #[cfg(test)]
    fn pick_native_model(&mut self, _model: crate::opencode_chat::types::ModelRef) {
        unreachable!()
    }
    #[cfg(test)]
    fn model_picker_rows(&self) -> Option<Vec<(String, bool)>> {
        None
    }
    fn sync_native_models(
        &mut self,
        _models: Vec<crate::native_chat::ModelLookupEntry>,
        _note: Option<String>,
    ) -> bool {
        false
    }
    fn sync_native_context_window(&mut self, _window: Option<u64>) -> bool {
        false
    }
    fn native_compaction(
        &mut self,
        _settings: &claude_switch_core::Config,
        _point: claude_switch_core::compact::HardPoint,
    ) {
    }
    fn open_find(&mut self) {}
    #[cfg(test)]
    fn send_stop(&mut self) {
        unreachable!()
    }
    #[cfg(test)]
    fn send_port_command(&mut self, _cmd: crate::opencode_chat::types::Command) -> bool {
        unreachable!()
    }
    #[cfg(test)]
    fn take_side_question(&mut self) -> Option<crate::view::opencode::btw::SideQuestion> {
        None
    }

    fn set_idle_notice(&mut self, _notice: Option<&'static str>) {}
    fn sync_composer_prefs(&mut self, _prefs: crate::view::opencode::NativeComposerPrefs) {}
    fn restore_side_question(&mut self, _side: crate::view::opencode::btw::SideQuestion) {}
    fn cancel_side_question(&mut self) {}
    fn take_ui_state(&mut self) -> Option<crate::view::opencode::PaneUiState> {
        None
    }
    fn restore_ui_state(&mut self, _state: crate::view::opencode::PaneUiState, _keep_composer: bool) {}
    #[cfg(test)]
    fn find_query(&self) -> Option<String> {
        None
    }
    #[cfg(test)]
    fn panel_state_for_test(&self) -> crate::view::opencode::PanelState {
        Default::default()
    }
    #[cfg(test)]
    fn set_panel_state_for_test(&mut self, _open: Option<bool>, _side: Option<crate::view::chat::Side>) {}
    #[cfg(test)]
    fn set_reading_offset_for_test(&mut self, _offset: f32) {}
    fn fork_preview(&self, _id: String, _prompt: &str) -> Option<claude_switch_agent::Session> {
        None
    }

    fn draft_notice(&mut self, _text: &str) {}

    fn append_diff_comment(
        &mut self,
        _comment: &crate::opencode_chat::panels::DiffComment,
        _text: &str,
    ) -> Result<(), String> {
        Err("The diff is unavailable.".into())
    }
    fn session_missing(&self) -> bool {
        false
    }
    fn attached(&self) -> bool {
        true
    }
    fn switching_blocked(&self) -> bool {
        self.awaiting_checkpoint()
    }
    fn port_is_held(&self, _id: &str) -> bool {
        false
    }
    fn arm_handover(&mut self) -> Option<String> {
        None
    }
    fn handover_id(&self) -> Option<String> {
        None
    }
    fn arm_native_handover(&mut self, _record: Unsent) {}
    #[cfg(test)]
    fn send_held_now(&self, _id: String) {
        unreachable!()
    }
    fn hold_native_messages(&mut self, _messages: Vec<Unsent>) {}
    fn hold_handover(&mut self, _text: Option<String>, _reason: &str) {}
    fn handover_armed(&self) -> bool {
        false
    }
    fn stage_handover(&mut self, _now: Instant) -> bool {
        false
    }

    fn answers(&self) -> Option<&crate::view::opencode::Asks> {
        None
    }

    fn asks_mut(&mut self) -> Option<&mut crate::view::opencode::Asks> {
        None
    }

    /// Draws the pane in `area` (including any pane-local context menu drawn last).
    /// Returns true while animating (requests another frame).
    fn draw(&mut self, p: &mut Painter, pal: &Palette, area: Rect, ctx: DrawCtx) -> bool;

    /// A terminal's launch argument is only a hint. The TUI can change sessions internally.
    fn browse_sessions_when_ready(&mut self, _started_with: Option<String>) {}
    fn session_chosen(&mut self) {}

    fn leave_tab(&mut self) {
        self.press_lost();
    }

    /// The tab stops showing (`false`, at `now` in Unix seconds) or shows again (`true`), for
    /// the "Unread since" line (`view::ui::unread`).
    fn shown_changed(&mut self, _shown: bool, _now: i64) {}

    fn key(&mut self, now: Instant, key: &KeyPress) -> InputOutcome;
    fn text(&mut self, _now: Instant, _text: &str) -> InputOutcome {
        InputOutcome::ignored()
    }
    fn complete_cut(&mut self, _text: &str) -> bool {
        false
    }
    fn attach_pictures(&mut self, _files: &[PathBuf]) {}
    fn paste_picture(&mut self) {}
    fn paste(&mut self, now: Instant, text: &str, html: Option<&str>) -> InputOutcome;
    fn pointer_press(&mut self, now: Instant, x: f32, y: f32, button: Button, clicks: u32, mods: Mods) -> InputOutcome;
    fn pointer_move(&mut self, now: Instant, x: f32, y: f32, mods: Mods) -> InputOutcome;
    fn pointer_release(&mut self, now: Instant, x: f32, y: f32, button: Button, mods: Mods) -> InputOutcome;

    fn pointer_leave(&mut self) -> bool {
        false
    }

    fn wheel(&mut self, now: Instant, x: f32, y: f32, dx: f32, dy: f32, precise: bool) -> bool;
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

    #[cfg(test)]
    fn reading_offset(&self) -> Option<f32> {
        None
    }
    fn anchor(&self) -> Option<crate::view::ChatAnchor> {
        None
    }
    fn restore_anchor(&mut self, _anchor: &mut Option<crate::view::ChatAnchor>) {}

    /// What the phone shows of this chat (`remote`).
    fn remote_parent(&self) -> Option<crate::remote::Parent> {
        None
    }

    /// Latest server state after draining updates, including for background tabs.
    fn attention_status(&self) -> Option<&crate::opencode_chat::types::Status> {
        None
    }

    /// Session title from OpenCode, if known; the tab strip falls back to the launch label when None.
    fn title(&self) -> Option<&str>;

    /// Clears only a host-accepted `/command` line from the editor, preserving attachments.
    fn clear_editor_command_text(&mut self, _name: &str) {}

    /// True when clearing would discard residual draft text or attachments beyond a bare `/clear`.
    fn has_clear_residual_draft(&self, from_editor: bool) -> bool {
        !from_editor && self.draft().is_some_and(|d| d.has_content())
    }

    /// Snapshot of draft length and attachment counts for detecting changes during Clear confirm.
    fn clear_draft_fingerprint(&self) -> (usize, usize, usize) {
        (self.draft().map_or(0, |d| d.len()), 0, 0)
    }

    /// The recoverable part of the message box, including ready pictures.
    fn draft(&self) -> Option<DraftText>;

    /// Keeps drafts and held prompts brought in by a second native window's saved row.
    fn adopt_native_work(&mut self, _draft: Option<DraftText>, _unsent: Vec<crate::opencode_chat::types::Unsent>) {}

    /// Picture chips whose bytes aren't available for autosave yet.
    fn unsaved_pictures(&self) -> bool {
        false
    }
    fn composer_notice(&self) -> Option<String> {
        None
    }
    fn set_composer_notice(&mut self, _notice: &str) {}
    fn fail_pending_pictures(&mut self, _reason: &str) -> bool {
        false
    }
    #[cfg(test)]
    fn inject_pending_picture(
        &mut self,
        _bytes: usize,
    ) -> std::sync::mpsc::Sender<Result<claude_switch_core::transcript::Picture, &'static str>> {
        unreachable!()
    }

    /// Session identity and unsent/uncertain messages kept in the saved tab row.
    fn attach(&self) -> Attach;

    /// True while a turn is currently running in OpenCode.
    fn running(&self) -> bool;

    /// True while no turn runs but a shell or script OpenCode started runs on (its side panel's
    /// shells, `opencode_chat::session::jobs`): the tab's ball stays lit, dimmer.
    fn background_running(&self) -> bool {
        false
    }

    /// Number of unsent or uncertain messages whose loss closing this tab should warn about.
    fn unsent_count(&self) -> usize {
        self.attach().unsent.len()
    }

    /// A replacement pane could replay these operations before their text is durable.
    fn awaiting_checkpoint(&self) -> bool {
        false
    }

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
    pub draft: DraftText,
    pub title: Option<String>,
    pub running: bool,
    /// See [`ChatPane::background_running`].
    pub background: bool,
    pub demo: bool,
    pub focused: bool,
    pub pressed: bool,
}

impl StubPane {
    pub fn new(attach: Attach, draft: Option<DraftText>, demo: bool) -> Self {
        Self {
            attach,
            draft: draft.unwrap_or_default(),
            title: None,
            running: false,
            background: false,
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
            let line = format!("Draft: {}", self.draft.prompt.full);
            p.text(Face::Ui, 13.0, area.x + pad, area.y + pad + 82.0, &line, pal.text, width);
        }
        false
    }

    fn key(&mut self, _now: Instant, key: &KeyPress) -> InputOutcome {
        let mut out = InputOutcome::handled(false);
        match key.name {
            Some(KeyName::Backspace) if !key.mods.ctrl && !key.mods.alt => {
                if self.draft.prompt.full.pop().is_some() {
                    let end = self.draft.prompt.full.len();
                    self.draft.prompt.pastes.retain(|r| r.end <= end);
                    self.draft.shown.retain(|r| r.end <= end);
                    out.redraw = true;
                    out.save = true;
                }
            }
            Some(KeyName::Enter) if key.mods.shift => {
                self.draft.prompt.full.push('\n');
                out.redraw = true;
                out.save = true;
            }
            _ if !key.mods.ctrl && !key.mods.alt => {
                if let Some(text) = key.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
                    self.draft.prompt.full.push_str(text);
                    out.redraw = true;
                    out.save = true;
                }
            }
            _ => {}
        }
        out
    }

    fn paste(&mut self, _now: Instant, text: &str, _html: Option<&str>) -> InputOutcome {
        if text.is_empty() {
            return InputOutcome::handled(false);
        }
        self.draft.prompt.full.push_str(text);
        InputOutcome { handled: true, redraw: true, save: true, checkpoint_send: false, actions: Vec::new() }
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

    fn wheel(&mut self, _now: Instant, _x: f32, _y: f32, _dx: f32, _dy: f32, _precise: bool) -> bool {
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

    fn draft(&self) -> Option<DraftText> {
        (!self.draft.is_empty()).then(|| self.draft.clone())
    }

    fn attach(&self) -> Attach {
        self.attach.clone()
    }

    fn running(&self) -> bool {
        self.running
    }

    fn background_running(&self) -> bool {
        self.background
    }
}

/// Constructs the pane for an OpenCode chat tab. Demo mode starts nothing and never touches the hub.
pub fn make_pane(mut attach: Attach, draft: Option<DraftText>, wake: Wake, demo: bool) -> Box<dyn ChatPane> {
    if attach.session.is_none() && attach.planned_session.is_none() {
        attach.planned_session = Some(crate::opencode_chat::new_session_id());
    }
    if demo {
        return Box::new(StubPane::new(attach, draft, true));
    }
    let pane_attach = attach.clone();
    let pictures = wake.clone();
    let port = crate::opencode_chat::hub::open(
        attach.clone(),
        Box::new(crate::opencode_chat::session::Chat::new(attach)),
        move || wake(),
    );
    let mut pane = crate::view::opencode::OpenCodePane::with_attach(port, pane_attach, draft.unwrap_or_default());
    pane.set_picture_wake(pictures);
    Box::new(pane)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    Picking,
    Attaching,
}

impl crate::tabs::Tab {
    /// Exactly one owner: while attaching, edits belong to the new pane;
    /// during lookup, in the terminal and in the picker they belong to the tab.
    pub(crate) fn parked_work(&self) -> Option<(Attach, Option<DraftText>)> {
        if self.flipping == Some(Transition::Attaching) {
            let pane = self.opencode_chat.as_ref()?;
            Some((pane.attach(), pane.draft()))
        } else {
            self.parked_chat.clone()
        }
    }

    pub(crate) fn can_review_work(&self) -> bool {
        let work = self.opencode_work();
        work.parked || work.answers || (work.any() && self.opencode_chat.as_ref().is_some_and(|pane| !pane.attached()))
    }

    fn review_draft(&self) -> DraftText {
        let (attach, draft) = self
            .parked_work()
            .or_else(|| {
                let pane = self.opencode_chat.as_ref()?;
                Some((pane.attach(), pane.draft()))
            })
            .unwrap_or_default();
        let mut draft = draft.unwrap_or_default();
        let prompt = &mut draft.prompt;
        for message in attach.unsent {
            if !prompt.full.is_empty() {
                prompt.full.push_str("\n\n");
            }
            prompt.full.push_str(if message.cancelling { "Take Back pending\n" } else { "Delivery unconfirmed\n" });
            let offset = prompt.full.len();
            prompt.full.push_str(&message.text.full);
            prompt.pastes.extend(message.text.pastes.into_iter().map(|r| offset + r.start..offset + r.end));
            Arc::make_mut(&mut prompt.pictures).extend(message.text.pictures.iter().cloned());
            prompt.unavailable |= message.text.unavailable;
        }
        for answer in self.review_answers() {
            if !prompt.full.is_empty() {
                prompt.full.push_str("\n\n");
            }
            prompt.full.push_str(&answer);
        }
        draft
    }

    fn review_answers(&self) -> Vec<String> {
        self.parked_answers
            .as_deref()
            .into_iter()
            .chain(self.opencode_chat.as_ref().and_then(|pane| pane.answers()))
            .flat_map(crate::view::opencode::Asks::review_drafts)
            .collect()
    }

    fn park_answers(&mut self) {
        if let Some(old) = self.opencode_chat.as_mut().and_then(|pane| pane.asks_mut())
            && old.has_drafts()
        {
            self.parked_answers.get_or_insert_with(Default::default).inherit_drafts(old);
        }
    }
}

impl AppState {
    pub(crate) fn review_opencode_work(&mut self, id: u64) {
        let Some(tab) = self.tabs.get(id).filter(|tab| tab.can_review_work()) else { return };
        if tab.opencode_chat.as_ref().is_some_and(|pane| pane.unsaved_pictures()) {
            self.toast("Wait for pictures to load or remove failed pictures before reviewing.".into(), Instant::now());
            return;
        }
        let draft = tab.review_draft();
        let mut text = draft.prompt.full.clone();
        if text.trim().is_empty() && !draft.prompt.pastes.is_empty() {
            text.insert_str(0, "[Pasted text]\n");
        }
        match draft.prompt.pictures.len() {
            0 => {}
            1 => text.insert_str(0, "[1 picture]\n"),
            n => text.insert_str(0, &format!("[{n} pictures]\n")),
        }
        if draft.prompt.unavailable {
            text.insert_str(0, "[Pictures unavailable]\n");
        }
        self.confirm_scroll = 0.0;
        let title = if tab.is_native() { "Unfinished native agent work" } else { "Unfinished OpenCode work" };
        self.dialog = Some(Dialog::Confirm {
            title: title.into(),
            text,
            ok: "Copy".into(),
            then: Pending::ReviewOpenCode {
                tab: id,
                answers: tab.opencode_work().answers,
                review: Box::new(crate::view::opencode::ReviewDraft::new(draft)),
            },
        });
    }

    pub(crate) fn ask_discard_opencode_answers(&mut self, id: u64) {
        let Some(tab) = self.tabs.get(id) else { return };
        let text = tab.review_answers().join("\n\n");
        if text.is_empty() {
            return;
        }
        self.confirm_scroll = 0.0;
        self.dialog = Some(Dialog::Confirm {
            title: "Discard these answers and reasons?".into(),
            text,
            ok: "Discard".into(),
            then: Pending::DiscardOpenCodeAnswers(id),
        });
    }

    pub(crate) fn discard_opencode_answers(&mut self, id: u64, reviewed: &str) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        if tab.review_answers().join("\n\n") != reviewed {
            self.toast("Answers changed. Review them again before discarding.".into(), Instant::now());
            return;
        }
        tab.parked_answers = None;
        if let Some(asks) = tab.opencode_chat.as_mut().and_then(|pane| pane.asks_mut()) {
            asks.discard_drafts();
        }
    }

    pub(crate) fn copy_work_to_new_chat(&mut self, id: u64, draft: DraftText) {
        let Some(folder) = self.tabs.get(id).and_then(|tab| tab.opencode.clone()) else { return };
        // A new draft only. Never transfer message IDs, replies or send intent.
        if let Err(e) = self.open_opencode_chat_tab(Attach { folder, ..Default::default() }, Some(draft)) {
            self.error("Could not open a new chat. Your original work is still available", e);
        }
    }

    pub(crate) fn flip_opencode(&mut self, id: u64) {
        let Some(tab) = self.tabs.get(id) else { return };
        let Some(folder) = tab.opencode.clone() else { return };
        if matches!(tab.opencode_lookup, Some(crate::resume_tabs::TerminalLookup::Chat)) {
            if !self.source.is_demo() && !folder.is_dir() {
                self.review_opencode_work(id);
                return;
            }
            if tab.pending_opencode.is_none() {
                // Native chat restored while its directory was unavailable.
                let Some((attach, draft)) = tab.parked_work() else { return };
                if let Some(sid) = attach.session.as_ref().or(attach.planned_session.as_ref())
                    && let Some(owner) = self.tabs.list.iter().find(|t| t.owns_opencode_chat(sid))
                {
                    self.show_tab(owner.id);
                    self.toast(
                        "Session already open. Your saved work stays in the original tab.".into(),
                        Instant::now(),
                    );
                    return;
                }
                let mut pane = self.new_chat_pane(attach, draft);
                pane.focus(Instant::now(), self.window_focused && self.tabs.active == Some(id));
                let tab = self.tabs.get_mut(id).unwrap();
                tab.opencode_lookup = None;
                tab.parked_chat = None;
                tab.opencode_chat = Some(pane);
                tab.term = Term::empty(self.grid);
                self.autosave_soon(Instant::now());
                return;
            }
        }
        if let Some(pane) = &tab.opencode_chat {
            if pane.switching_blocked() {
                self.toast(
                    "Send or Take Back unconfirmed. Check the message in chat before switching.".into(),
                    Instant::now(),
                );
                return;
            }
            if tab.flipping.is_some() {
                let tab = self.tabs.get_mut(id).unwrap();
                if tab.flipping == Some(Transition::Attaching) {
                    tab.park_answers();
                    tab.parked_chat = tab.parked_work();
                }
                tab.opencode_chat = None;
                tab.flipping = None;
                if tab.pending_opencode.is_some() {
                    self.resume_from_picker(id);
                }
                self.autosave_soon(Instant::now());
            } else if pane.attach().session.is_some() {
                self.ask_terminal(id, true);
            } else {
                self.replace_chat(id, None);
            }
            return;
        }
        let hint = if tab.opencode_lookup.is_some() {
            self.pick_instead_of_lookup(id)
        } else {
            tab.opencode_companion.clone()
        };
        let mut pane = self.new_chat_pane(Attach { folder, ..Default::default() }, None);
        pane.browse_sessions_when_ready(hint);
        pane.focus(Instant::now(), self.window_focused && self.tabs.active == Some(id));
        let tab = self.tabs.get_mut(id).unwrap();
        tab.focused_term_mut().stop_pointer();
        tab.opencode_chat = Some(pane);
        tab.flipping = Some(Transition::Picking);
        if tab.opencode_work().parked {
            self.toast("Session missing? Choose Review unfinished work from the tab menu.".into(), Instant::now());
        }
    }

    fn new_chat_pane(&mut self, mut attach: Attach, draft: Option<DraftText>) -> Box<dyn ChatPane> {
        if attach.session.is_none() && attach.planned_session.is_none() {
            attach.planned_session = Some(crate::opencode_chat::new_session_id());
        }
        let wake = self.opencode_chat_wake();
        match &mut self.opencode_pane_factory {
            Some(factory) => factory(attach, draft, wake),
            None => make_pane(attach, draft, wake, self.source.is_demo()),
        }
    }

    fn replace_chat(&mut self, id: u64, session: Option<String>) {
        let Some(pane) = self.tabs.get(id).and_then(|t| t.opencode_chat.as_ref()) else { return };
        let attach = pane.attach();
        if attach.session != session || pane.switching_blocked() {
            self.toast("Wait for the send or Take Back to finish, then switch again.".into(), Instant::now());
            return;
        }
        let draft = pane.draft();
        let session = session.filter(|_| !pane.session_missing());
        let anchor = pane.anchor();
        let start = session.clone().map_or(crate::opencode_tab::Start::Fresh, crate::opencode_tab::Start::Session);
        match self.opencode_term(&attach.folder, &start) {
            Ok(term) => {
                let tab = self.tabs.get_mut(id).unwrap();
                tab.term = term;
                tab.chat_anchor = anchor;
                // Park request identities, without carrying a running turn into the terminal.
                tab.attention.restore_requests(tab.attention.request_marks());
                tab.park_answers();
                tab.opencode_chat = None;
                tab.pending_opencode = None;
                tab.opencode_companion = session;
                tab.parked_chat = Some((attach, draft));
                self.autosave_soon(Instant::now());
            }
            Err(e) => self.error("Could not open OpenCode in terminal", e),
        }
    }

    fn choose_flip(&mut self, id: u64, mut attach: Attach) {
        let tab = self.tabs.get(id).unwrap();
        let old = tab.opencode_chat.as_ref().unwrap();
        if old.switching_blocked() || (tab.flipping == Some(Transition::Picking) && old.draft().is_some()) {
            self.toast("Finish or clear the message before choosing a session.".into(), Instant::now());
            return;
        }
        let mut separate = false;
        let saved = tab.parked_work();
        let mut draft = None;
        let same_session = saved.as_ref().is_some_and(|(a, _)| a.session == attach.session);
        if let Some((saved, text)) = saved {
            if saved.session == attach.session {
                // Restore the work only. The previous planned ID may already
                // exist on the server after a lost creation reply.
                attach.unsent = saved.unsent;
                draft = text;
            } else {
                separate = tab.opencode_work().any();
            }
        }
        if let Some(sid) = attach.session.as_ref().or(attach.planned_session.as_ref())
            && let Some(owner) = self.tabs.list.iter().find(|t| t.id != id && t.owns_opencode_chat(sid))
        {
            self.show_tab(owner.id);
            self.toast("This session is already open. Your original tab is unchanged.".into(), Instant::now());
            return;
        }
        if separate {
            match self.open_opencode_chat_tab(attach, None) {
                Ok(_) => self.toast(
                    "Opened separately to keep your unfinished work in the original tab.".into(),
                    Instant::now(),
                ),
                Err(e) => self.error("Could not open a separate chat", e),
            }
            return;
        }
        let tab = self.tabs.get_mut(id).unwrap();
        if tab.flipping == Some(Transition::Attaching) {
            tab.park_answers();
        }
        if !same_session {
            tab.attention.restore_requests(Default::default());
        }
        let mut pane = self.new_chat_pane(attach, draft);
        pane.focus(Instant::now(), self.window_focused && self.tabs.active == Some(id));
        let tab = self.tabs.get_mut(id).unwrap();
        tab.parked_chat = None;
        if let Some(mut answers) = tab.parked_answers.take()
            && let Some(new) = pane.asks_mut()
        {
            new.inherit_drafts(&mut answers);
        }
        tab.opencode_chat = Some(pane);
        tab.flipping = Some(Transition::Attaching);
        self.advance_chat(id, Instant::now());
        self.autosave_soon(Instant::now());
    }

    fn advance_chat(&mut self, id: u64, now: Instant) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let Some(pane) = &mut tab.opencode_chat else { return };
        if pane.stage_handover(now) {
            self.checkpoint_opencode(id, now);
            return;
        }
        if tab.flipping == Some(Transition::Picking) || !pane.attached() {
            return;
        }
        pane.restore_anchor(&mut tab.chat_anchor);
        if tab.flipping != Some(Transition::Attaching) {
            return;
        }
        tab.flipping = None;
        tab.pending_opencode = None;
        tab.term = Term::empty(self.grid);
        tab.program_title.clear();
        tab.opencode_companion = None;
        let panes = std::mem::take(&mut tab.panes);
        for (pid, term) in panes.extra {
            let folder = panes.folders.iter().find(|(p, _)| *p == pid).map(|(_, f)| f.clone());
            let label = folder.as_ref().map_or_else(|| "Shell".into(), |f| claude_switch_core::launch::shell(f).label);
            let shell = self.open_started(label, self.pal().muted, term, false);
            self.tabs.get_mut(shell).unwrap().folder = folder;
        }
        self.autosave_soon(now);
    }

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
    pub fn open_opencode_chat_tab(&mut self, attach: Attach, draft: Option<DraftText>) -> Result<u64, String> {
        self.open_native_chat(attach, draft, false)
    }

    pub(crate) fn open_native_chat(
        &mut self,
        mut attach: Attach,
        mut draft: Option<DraftText>,
        verified_choice: bool,
    ) -> Result<u64, String> {
        let mut moved = None;
        // A planned id can already have appeared in the server's list while the first
        // send is still being acknowledged. Treat it as the same tab, case sensitively.
        if let Some(sid) = attach.session.as_ref().or(attach.planned_session.as_ref())
            && let Some(tab) = self.tabs.list.iter().find(|t| t.owns_opencode_chat(sid))
        {
            let pane = tab.opencode_chat.as_ref().unwrap();
            let old = pane.attach();
            let different_folder = !crate::opencode_chat::session::listing::same_folder(&old.folder, &attach.folder);
            let different_project = old.project.as_ref().zip(attach.project.as_ref()).is_some_and(|(a, b)| a != b);
            if different_folder || different_project {
                // Only a picker result verified against current server metadata can
                // relocate a tab. Saved rows alone cannot establish a new location.
                if !verified_choice {
                    return Err("This session is already open in another project.".into());
                }
                if pane.unsaved_pictures() {
                    return Err("Wait for pictures to load or remove failed pictures before moving this tab.".into());
                }
                if pane.awaiting_checkpoint() {
                    return Err(
                        "This tab is saving a message. Wait for the save to finish, then select the session again."
                            .into(),
                    );
                }
                moved = Some(tab.id);
                draft = pane.draft();
                attach.unsent = old.unsent;
            } else {
                if draft.is_some() || !attach.unsent.is_empty() {
                    return Err("This session is already open. Close its tab before restoring saved work.".into());
                }
                let id = tab.id;
                self.show_tab(id);
                return Ok(id);
            }
        }
        if !self.source.is_demo() && !attach.folder.is_dir() {
            return Err(format!("{} is not an available folder.", attach.folder.display()));
        }
        let folder = attach.folder.clone();
        let mut pane = self.new_chat_pane(attach, draft);
        if self.window_focused {
            pane.focus(Instant::now(), true);
        }
        if let Some(id) = moved {
            // Same session and tab, fresh port. Reconcile unsent records exactly
            // as on restart, without submitting the draft or resending anything.
            let tab = self.tabs.get_mut(id).unwrap();
            if let Some(old) = tab.opencode_chat.as_mut().and_then(|p| p.asks_mut())
                && let Some(new) = pane.asks_mut()
            {
                new.inherit_drafts(old);
            }
            tab.label = crate::opencode_tab::label(&folder);
            tab.folder = Some(folder.clone());
            tab.opencode = Some(folder);
            tab.opencode_chat = Some(pane);
            let now = Instant::now();
            self.show_tab(id);
            self.autosave_soon(now);
            self.toast("This session moved. Its tab and draft now use the selected project.".into(), now);
            return Ok(id);
        }
        Ok(self.show_new_chat(folder, pane))
    }

    fn show_new_chat(&mut self, folder: PathBuf, pane: Box<dyn ChatPane>) -> u64 {
        let label = crate::opencode_tab::label(&folder);
        let color = self.pal().muted;
        let before = self.tabs.active;
        let new = NewTab { label, color, session: None, account: None };
        let id = self.tabs.open(new, Term::empty(self.grid));
        let tab = self.tabs.get_mut(id).unwrap();
        tab.opencode = Some(folder.clone());
        tab.folder = Some(folder);
        tab.opencode_chat = Some(pane);
        self.report_switch(before);
        self.see_shown();
        id
    }

    /// A live or saved terminal's launch ID is a hint until the user confirms it.
    pub(crate) fn browse_project_chat(&mut self, folder: PathBuf, started_with: Option<String>) -> Result<u64, String> {
        let id = self.open_opencode_chat_tab(Attach { folder, ..Attach::default() }, None)?;
        if let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.opencode_chat.as_mut()) {
            pane.browse_sessions_when_ready(started_with);
        }
        Ok(id)
    }

    pub(crate) fn open_terminal_in_chat(&mut self, id: u64) {
        let Some(tab) = self.tabs.get(id).filter(|t| !t.is_opencode_chat()) else { return };
        let Some(folder) = tab.opencode.clone() else { return };
        let started_with = tab.opencode_companion.clone();
        if let Err(e) = self.browse_project_chat(folder, started_with) {
            self.error("Could not open OpenCode chat", e);
        }
    }

    /// "Open in terminal" for an OpenCode chat tab: off without a session, asks once before the
    /// first launch because `opencode --session` can replace a running server of another version.
    pub fn ask_open_opencode_terminal(&mut self, id: u64) {
        self.ask_terminal(id, false);
    }
    fn ask_terminal(&mut self, id: u64, replace: bool) {
        let Some((session, folder)) = self.tabs.get(id).and_then(|tab| {
            let pane = tab.opencode_chat.as_ref()?;
            let attach = pane.attach();
            let session = attach.session.filter(|s| valid_id(s))?;
            Some((session, attach.folder))
        }) else {
            return;
        };
        if !self.opencode_terminal_warned {
            self.warn_opencode_launch(id, Pending::OpenOpencodeTerminal { tab: id, session, folder, replace });
            return;
        }
        if replace {
            self.replace_chat(id, Some(session));
        } else {
            self.open_opencode_terminal_now(id, &session, &folder);
        }
    }

    pub(crate) fn warn_opencode_launch(&mut self, id: u64, then: Pending) {
        self.show_tab(id);
        self.confirm_scroll = 0.0;
        self.dialog = Some(Dialog::Confirm {
            title: "Open in terminal?".into(),
            text: TERMINAL_WARNING.into(),
            ok: "Open".into(),
            then,
        });
    }

    /// Called when the user confirms the one-time server-restart warning.
    pub(crate) fn confirm_open_opencode_terminal(&mut self, tab: u64, session: String, folder: PathBuf, replace: bool) {
        self.opencode_terminal_warned = true;
        if replace {
            self.replace_chat(tab, Some(session));
        } else {
            self.open_opencode_terminal_now(tab, &session, &folder);
        }
    }

    /// Opens a companion `opencode --session <id> <folder>` terminal tab beside `chat_tab`.
    pub(crate) fn open_opencode_terminal_now(&mut self, chat_tab: u64, session: &str, folder: &Path) {
        if !valid_id(session) {
            self.error("Could not open OpenCode in terminal", "The session id is not valid.".into());
            return;
        }
        let missing = self
            .tabs
            .get(chat_tab)
            .and_then(|tab| tab.opencode_chat.as_ref())
            .is_some_and(|pane| pane.session_missing());
        let start = if missing {
            crate::opencode_tab::Start::Fresh
        } else {
            crate::opencode_tab::Start::Session(session.to_owned())
        };
        match self.open_opencode_tab(folder, start) {
            Ok(new_id) => {
                self.tabs.place_after(new_id, chat_tab);
            }
            Err(e) => self.error("Could not open OpenCode in terminal", e),
        }
    }

    pub fn draw_opencode_chat(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, area: Rect, pal: &Palette) {
        self.opencode_chat_area = area;
        let now = cx.now();
        let damage =
            crate::view::draw_chat_frame(cx, |motion| self.draw_opencode_chat_frame(p, area, pal, now, motion));
        self.animation.regions.extend(damage);
    }

    pub(crate) fn draw_opencode_chat_frame(
        &mut self,
        p: &mut Painter,
        area: Rect,
        pal: &Palette,
        now: Instant,
        motion: bool,
    ) -> (Option<Instant>, Option<Rect>) {
        let ctx = DrawCtx {
            now,
            mouse: self.background_pointer(),
            focused: self.window_focused && self.nothing_over(),
            usage_open: self.usage.popup.open,
            motion,
            blink: self.blink,
            diff: look::Diff::from_ansi(&self.term_colours.0.ansi),
            scheme: self.term_colours.0,
            reading: Reading::from_key(&self.win_file.chat_reading),
            high_contrast: self.high_contrast,
        };
        let prefs = self.tabs.shown().filter(|t| t.native.is_some()).map(|t| self.native_composer_prefs(t));
        let Some(tab) = self.tabs.shown_mut() else { return (None, None) };
        let Some(pane) = tab.opencode_chat.as_mut() else { return (None, None) };
        if let Some(prefs) = prefs {
            pane.sync_composer_prefs(prefs);
        }
        if tab.native.is_some() {
            let point = tab.auto.effective_point(self.config.compact.auto_point);
            pane.native_compaction(&self.config, point);
        }
        let moving = pane.draw(p, pal, area, ctx);
        (pane.deadline(), (motion && moving).then_some(area))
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

    // The toolkit window enables IME on macOS and forwards commits as Text. Windows keeps
    // native OpenCode IME disabled because the host cannot identify a commit's source editor.
    pub(crate) fn opencode_chat_text(&mut self, now: Instant, text: &str) {
        if cfg!(windows) {
            return;
        }
        if let Some((tab_id, outcome)) =
            self.tabs.shown_mut().and_then(|tab| tab.opencode_chat.as_mut().map(|pane| (tab.id, pane.text(now, text))))
        {
            self.finish_opencode_input(tab_id, now, outcome);
        }
    }

    pub fn opencode_chat_paste(&mut self, now: Instant) -> bool {
        self.opencode_chat_paste_from(now, crate::view::chat::clipboard_plain)
    }

    fn opencode_chat_paste_from(
        &mut self,
        now: Instant,
        read: impl FnOnce() -> Result<Option<String>, &'static str>,
    ) -> bool {
        if !self.opencode_chat_active() {
            return false;
        }
        let text = match read() {
            Ok(Some(text)) => text,
            Ok(None) => {
                if let Some(pane) = self.tabs.shown_mut().and_then(|t| t.opencode_chat.as_mut()) {
                    pane.paste_picture();
                }
                return true;
            }
            Err(message) => {
                self.toast(message.into(), now);
                return true;
            }
        };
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

    pub fn opencode_chat_press(&mut self, now: Instant, mods: Mods, x: f32, y: f32, button: Button, clicks: u32) {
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

    pub fn opencode_chat_release(&mut self, now: Instant, mods: Mods, x: f32, y: f32, button: Button) -> bool {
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

    pub fn opencode_chat_wheel(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        precise: bool,
    ) -> bool {
        let now = cx.now();
        self.tabs
            .shown_mut()
            .and_then(|t| t.opencode_chat.as_mut())
            .is_some_and(|p| p.wheel(now, x, y, dx, dy, precise))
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
        self.advance_chat(tab_id, now);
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
        self.follow_native_settings();
        let (shown_changed, strip_changed) = self.drain_opencode_chats(now);
        let open_changed = self.take_native_open_jobs(now);
        if self.tabs.list.iter().any(|tab| tab.is_opencode_chat() && tab.attention.pending_signal()) {
            self.attention_tick(cx);
        }
        if shown_changed
            || open_changed
            || matches!(self.dialog, Some(Dialog::Confirm { then: Pending::ReviewOpenCode { .. }, .. }))
        {
            cx.request_redraw_all();
        } else if strip_changed {
            cx.request_redraw(crate::tabs::strip_rect(TITLE_H, cx.size().0));
        }
        self.timers(cx);
    }

    /// Drains all OpenCode chat tabs without needing a window handle. Returns `(shown_changed, strip_changed)`.
    pub(crate) fn drain_opencode_chats(&mut self, now: Instant) -> (bool, bool) {
        let changed = self.drain_opencode_chat_updates(now);
        self.check_native_points(now);
        changed
    }

    pub(crate) fn drain_opencode_chat_updates(&mut self, now: Instant) -> (bool, bool) {
        let active = self.tabs.active;
        let mut shown_changed = false;
        let mut strip_changed = false;
        let mut save = false;
        let mut publish = false;
        let mut advance = Vec::new();
        let mut pending_actions = Vec::new();
        for tab in &mut self.tabs.list {
            let Some(pane) = &mut tab.opencode_chat else { continue };
            let d = pane.drain(now);
            if let Some(status) = pane.attention_status() {
                let marked = tab.attention.marked;
                let attended = self.window_focused && !self.notifications.hidden && active == Some(tab.id);
                save |= tab.attention.chat_status(status, attended);
                strip_changed |= marked != tab.attention.marked;
            }
            advance.push((tab.id, d.save && tab.flipping == Some(Transition::Picking)));
            if d.changed && active == Some(tab.id) {
                shown_changed = true;
            }
            strip_changed |= d.strip;
            save |= d.save;
            publish |= d.changed || d.strip || d.save || !d.actions.is_empty();
            if !d.actions.is_empty() {
                pending_actions.push((tab.id, d.actions));
            }
        }
        for (id, saved_while_picking) in advance {
            if saved_while_picking {
                self.start_draft_from_picker(id, now, false);
            }
            self.advance_chat(id, now);
        }
        for (tab_id, actions) in pending_actions {
            self.apply_opencode_actions(tab_id, now, actions);
            shown_changed = true;
        }
        if save {
            self.autosave_soon(now);
        }
        if publish {
            self.publish_remote_soon(now);
        }
        (shown_changed, strip_changed)
    }

    fn start_draft_from_picker(&mut self, mut tab_id: u64, now: Instant, checkpoint: bool) -> u64 {
        // Dismissing the picker and writing in its empty box starts a new chat.
        // Keep any earlier work in its own tab before the first checkpoint.
        if let Some(tab) = self.tabs.get(tab_id)
            && tab.flipping == Some(Transition::Picking)
            && (checkpoint || tab.opencode_chat.as_ref().is_some_and(|p| p.draft().is_some()))
        {
            if tab.opencode_work().parked {
                // Move the edited pane itself, including any staged send. Neither
                // preserving it nor retaining the old work needs folder access.
                let tab = self.tabs.get_mut(tab_id).unwrap();
                let mut pane = tab.opencode_chat.take().unwrap();
                pane.session_chosen();
                let folder = pane.attach().folder;
                tab.flipping = None;
                if tab.pending_opencode.is_some() {
                    self.park_lookup_after_picker(tab_id);
                }
                tab_id = self.show_new_chat(folder, pane);
                self.toast("Started a separate chat. Your earlier work stays in the original tab.".into(), now);
            } else {
                let tab = self.tabs.get_mut(tab_id).unwrap();
                tab.parked_chat = None;
                tab.flipping = Some(Transition::Attaching);
                self.advance_chat(tab_id, now);
            }
        }
        tab_id
    }

    pub(crate) fn finish_opencode_input(&mut self, mut tab_id: u64, now: Instant, out: InputOutcome) {
        if out.save || out.checkpoint_send {
            tab_id = self.start_draft_from_picker(tab_id, now, out.checkpoint_send);
        }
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
                HostAction::Checkpoint => self.checkpoint_input(now),
                HostAction::OpenSession(target) if self.tabs.get(tab_id).is_some_and(|t| t.is_native()) => {
                    self.open_from_native_picker(tab_id, target);
                }
                HostAction::OpenSession(target) => {
                    let (session, project) = target.map_or((None, None), |t| (Some(t.id), t.project));
                    let Some(folder) = self.tabs.get(tab_id).and_then(|t| t.opencode.clone()) else { continue };
                    if self.tabs.get(tab_id).is_some_and(|t| t.flipping.is_some()) {
                        self.choose_flip(tab_id, Attach { folder, session, project, ..Default::default() });
                        continue;
                    }
                    if let Err(e) =
                        self.open_native_chat(Attach { folder, session, project, ..Default::default() }, None, true)
                    {
                        self.error("Could not open OpenCode chat", e);
                    } else if let Some(source) = self.tabs.get_mut(tab_id) {
                        if let Some(pane) = &mut source.opencode_chat {
                            pane.session_chosen();
                        }
                        if source.pending_opencode.take().is_some() {
                            self.autosave_soon(now);
                        }
                    }
                }
                HostAction::NativeAction(item) if item == crate::native_chat::CANCEL_SWITCH => {
                    self.cancel_native_switch(tab_id);
                }
                HostAction::NativeAction(item) if item == crate::native_chat::STOP_HANDOVER_CHILDREN => {
                    self.stop_native_children(tab_id);
                }
                HostAction::NativeAction(item) if item == crate::native_chat::CANCEL_HANDOVER => {
                    self.cancel_native_handover(tab_id);
                }
                HostAction::NativeAction(item) if !matches!(item, 3..=5) => self.goal_chosen(tab_id, item),
                HostAction::NativeAction(item) => self.choose_native_limit(tab_id, item, now),
                HostAction::NativeModelPickerOpened => {
                    self.apply_pending_native_model_refreshes();
                    self.sync_native_tab_models(tab_id);
                    self.refresh_stale_native_models(now);
                }
                HostAction::ReviewWork => {
                    if self.tabs.get(tab_id).is_some_and(|tab| tab.can_review_work()) {
                        self.review_opencode_work(tab_id);
                    } else {
                        self.toast("There is no unfinished work in this tab.".into(), now);
                    }
                }
                HostAction::ChoosePictures => {
                    if self.tabs.active == Some(tab_id) {
                        let cwd = self.tabs.get(tab_id).and_then(|t| t.opencode.as_deref());
                        self.attach_picker(cwd, true);
                    }
                }
                HostAction::OpenTerminal => self.ask_open_opencode_terminal(tab_id),
                HostAction::DiffComment(comment) => {
                    self.dialog = Some(crate::dialogs::name_dialog(
                        "Comment on diff lines",
                        "",
                        crate::dialogs::NameFor::DiffComment { tab: tab_id, comment },
                    ));
                }
                HostAction::Fork { prompt, draft } => self.start_native_fork(tab_id, &prompt, draft),
                HostAction::OpenModeMenu([x, y, w, h]) => {
                    self.open_native_mode_menu(tab_id, Rect::new(x as f32, y as f32, w as f32, h as f32));
                }
                HostAction::AcceptPlan { revision, mode } => self.accept_native_plan(tab_id, revision, mode),
                HostAction::PickMode(mode) => self.set_native_mode(tab_id, mode),
                HostAction::Handover => self.ask_tab_compact(tab_id, None),
                HostAction::Clear { from_editor } => self.ask_native_clear(tab_id, from_editor),
                HostAction::OpenGoal { text: None, from_editor } => {
                    if self.goal_dialog(tab_id)
                        && from_editor
                        && let Some(pane) = self.tabs.get_mut(tab_id).and_then(|t| t.opencode_chat.as_mut())
                    {
                        pane.clear_editor_command_text("goal");
                    }
                }
                HostAction::OpenGoal { text: Some(text), from_editor } => {
                    if self.set_native_goal(tab_id, &text)
                        && from_editor
                        && let Some(pane) = self.tabs.get_mut(tab_id).and_then(|t| t.opencode_chat.as_mut())
                    {
                        pane.clear_editor_command_text("goal");
                    }
                }
                HostAction::TogglePinCommand(name) => self.toggle_native_pin(tab_id, name),
                HostAction::Copy(text) => {
                    if !copy(&text) {
                        self.toast("Could not copy: the clipboard did not take the text".into(), now);
                    }
                }
                HostAction::Cut(text) => {
                    if !copy(&text) {
                        self.toast("Could not cut: the clipboard did not take the text".into(), now);
                    } else if let Some(pane) = self.tabs.get_mut(tab_id).and_then(|tab| tab.opencode_chat.as_mut())
                        && pane.complete_cut(&text)
                    {
                        self.autosave_soon(now);
                    }
                }
                HostAction::OpenLink(url) => {
                    if let Err(e) = open_link(&url) {
                        self.toast(format!("Could not open link: {e}"), now);
                    }
                }
                HostAction::ShowWorkerJob(job, dir) => {
                    self.workers.select_asked(&job, dir.as_deref());
                    self.show_tab(crate::tabs::WORKERS);
                    if !self.tabs.workers_shown() {
                        let off = if self.config.helpers.workers_on() {
                            "The Workers tab shows once one of the workers bridge's job folders exists; none was found yet."
                        } else {
                            "The Workers tab is off: turn on \"Use claude-workers\" in Settings › OpenCode to see this job's output there."
                        };
                        self.toast(off.into(), now);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
