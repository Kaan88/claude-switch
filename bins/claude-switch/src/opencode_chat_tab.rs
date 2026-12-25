//! The small boundary (`ChatPane`) between the window's tabs and the chat pane of a native tab,
//! `view::opencode::OpenCodePane`: drawing and input routing, and what the pane asks of the window.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdshared_ui::chrome::TITLE_H;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::{Button, Cx, KeyPress};
use mdshared_ui::keys::Mods;
use mdshared_ui::platform;
use mdshared_ui::termview::Scheme;
use mdshared_ui::theme::Palette;

use crate::dialogs::{Dialog, Pending};
use crate::opencode_chat::types::{Attach, DraftText, Unsent};
use crate::state::{AppState, Msg};
use crate::view::{Reading, look};

/// Maximum byte length of an OpenCode session, project, or message id we persist or pass to CLI.
pub const MAX_ID_LEN: usize = 256;

/// Wake callback that notifies the window loop via [`Msg::OpenCode`].
pub type Wake = Arc<dyn Fn() + Send + Sync>;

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
    /// Show a worker job (by id, in this bridge state folder when known) in the worker view.
    ShowWorkerJob(String, Option<PathBuf>),
    /// A button of a box in the Agents page.
    Work(crate::opencode_chat::panels::WorkAction),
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

    #[cfg(test)]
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
    fn copied_to_clipboard(&mut self, _text: &str) {}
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

    /// The worker rows currently reachable from Agents.
    fn agent_workers(&self) -> &[crate::opencode_chat::panels::WorkerRun] {
        &[]
    }

    /// A subagent of this chat, for its page.
    fn agent_view(&self, _id: &str) -> Option<crate::opencode_chat::panels::AgentView> {
        None
    }

    /// Goes to the call that started a subagent, if it is still loaded.
    fn show_agent_call(&mut self, _id: &str) -> bool {
        false
    }

    /// Opens a subagent's conversation; with `message`, its message box has the keyboard.
    fn open_agent(&mut self, _id: &str, _message: bool) -> bool {
        false
    }

    /// Ends this start of a subagent.
    fn stop_agent(&mut self, _id: &str, _started: i64) {}

    /// Return to the call that launched a job from this chat, if it is still loaded.
    fn show_worker_call(&mut self, _job: &str) -> bool {
        false
    }

    /// Next instant the host should wake this pane.
    fn worker_deadline(&self) -> Option<Instant> {
        None
    }
    fn tick_workers(&mut self, _now: Instant) {}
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

impl crate::tabs::Tab {
    pub(crate) fn can_review_work(&self) -> bool {
        let work = self.opencode_work();
        work.answers || (work.any() && self.opencode_chat.as_ref().is_some_and(|pane| !pane.attached()))
    }

    fn review_draft(&self) -> DraftText {
        let (attach, draft) = self.opencode_chat.as_ref().map(|pane| (pane.attach(), pane.draft())).unwrap_or_default();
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
        self.opencode_chat
            .as_ref()
            .and_then(|pane| pane.answers())
            .into_iter()
            .flat_map(crate::view::opencode::Asks::review_drafts)
            .collect()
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
        self.dialog = Some(Dialog::Confirm {
            title: "Unfinished native agent work".into(),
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
        if let Some(asks) = tab.opencode_chat.as_mut().and_then(|pane| pane.asks_mut()) {
            asks.discard_drafts();
        }
    }

    fn advance_chat(&mut self, id: u64, now: Instant) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let Some(pane) = &mut tab.opencode_chat else { return };
        if pane.stage_handover(now) {
            self.checkpoint_opencode(id, now);
            return;
        }
        if pane.attached() {
            pane.restore_anchor(&mut tab.chat_anchor);
        }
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
        self.tabs
            .list
            .iter()
            .filter_map(|tab| {
                let pane = tab.opencode_chat.as_ref()?;
                if self.terminal_shown() && self.tabs.active == Some(tab.id) {
                    pane.deadline()
                } else {
                    pane.worker_deadline()
                }
            })
            .min()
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
        // Only the worker watch runs while hidden. Interaction timers stay asleep.
        let visible = self.terminal_shown().then_some(self.tabs.active).flatten();
        for tab in &mut self.tabs.list {
            if visible != Some(tab.id)
                && let Some(pane) = tab.opencode_chat.as_mut()
                && pane.worker_deadline().is_some_and(|at| at <= now)
            {
                pane.tick_workers(now);
            }
        }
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
        let active = self.tabs.shown().map(|t| t.id);
        let page = self.agent_page_tab();
        let mut shown_changed = false;
        let mut strip_changed = false;
        let mut save = false;
        let mut publish = false;
        let mut advance = Vec::new();
        let mut pending_actions = Vec::new();
        let mut named = Vec::new();
        self.tell_native_names();
        for tab in &mut self.tabs.list {
            let Some(pane) = &mut tab.opencode_chat else { continue };
            let before = pane.title().map(str::to_owned);
            let d = pane.drain(now);
            if let (Some(native), Some(name)) = (&tab.native, pane.title())
                && before.as_deref() != Some(name)
            {
                named.push((native.session.clone(), name.to_owned()));
            }
            if let Some(status) = pane.attention_status() {
                let marked = tab.attention.marked;
                let attended = self.window_focused && !self.notifications.hidden && active == Some(tab.id);
                save |= tab.attention.chat_status(status, attended);
                strip_changed |= marked != tab.attention.marked;
            }
            advance.push(tab.id);
            if d.changed && (active == Some(tab.id) || page == Some(tab.id)) {
                shown_changed = true;
            }
            strip_changed |= d.strip;
            save |= d.save;
            publish |= d.changed || d.strip || d.save || !d.actions.is_empty();
            if !d.actions.is_empty() {
                pending_actions.push((tab.id, d.actions));
            }
        }
        for (session, name) in named {
            // The list can be beside the chat.
            shown_changed |= self.list_native_name(&session, &name);
        }
        for id in advance {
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
                HostAction::Checkpoint => self.checkpoint_input(now),
                HostAction::OpenSession(target) => self.open_from_native_picker(tab_id, target),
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
                        self.attach_picker(None, true);
                    }
                }
                HostAction::OpenTerminal => {}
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
                    } else if let Some(pane) = self.tabs.get_mut(tab_id).and_then(|tab| tab.opencode_chat.as_mut()) {
                        pane.copied_to_clipboard(&text);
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
                HostAction::Work(action) => {
                    use crate::opencode_chat::panels::WorkAction;
                    match action {
                        WorkAction::Result(job, dir) => self.open_worker_result(tab_id, &job, dir.as_deref()),
                        WorkAction::Message(job, dir) => self.open_worker_message(tab_id, &job, dir.as_deref()),
                        WorkAction::Stop { job, dir, owner, pid } => self.stop_worker_job(job, dir, owner, pid, now),
                        WorkAction::Agent { id, full } => self.open_agent_details(tab_id, id, full),
                    }
                }
                HostAction::ShowWorkerJob(job, dir) => {
                    self.open_worker_details(tab_id, &job, dir.as_deref());
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod stub;

#[cfg(test)]
mod tests;
