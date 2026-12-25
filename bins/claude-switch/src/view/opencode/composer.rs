//! The message box with Send, Stop, the connection/state notice, and the model and agent choice.
//! Visual geometry and surfaces match Claude's Chat (`view/chat/{layout,composer}.rs` and
//! `view/look.rs`), with OpenCode’s own model and agent choices.

mod cards;
mod files;
mod native_bar;
mod pictures;
mod recall;
pub use crate::native_chat_tab::NativeMode;
pub use native_bar::NativeComposerPrefs;
use native_bar::OverflowItem;
pub(super) use native_bar::current_model_variants;
#[cfg(test)]
pub(super) use native_bar::native_effort_label;
pub(crate) use pictures::ReviewDraft;
use recall::{HistoryPopup, PromptRecall};

use crate::text_hint::TextHint;
use std::time::{Duration, Instant};

use mdshared_ui::anim::Animator;
use mdshared_ui::controls::field::Hit as FramedHit;
use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::host::Button;
use mdshared_ui::infobar::{ActionKind, Hit as InfoHit, InfoBar, Look as InfoLook, Severity, draw_infobar_with};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::menu::{Item, MarkedItem};
use mdshared_ui::platform;
use mdshared_ui::submenu::{Cascade, MarkedNode, Outcome as CascadeOutcome};
use mdshared_ui::textarea::{Area, AreaColors, ContextMenu, ContextSection, MenuAction, Outcome, TabKey, TextArea};
#[cfg(test)]
use mdshared_ui::textfield::Preedit;
use mdshared_ui::textfield::{EditLabels, FieldInput, FieldOutcome};
use mdshared_ui::theme::Palette;

use crate::fieldmouse::with_gfx;
use crate::opencode_chat::types::{
    CompactionState, DraftText, LinkState, ModelRef, PromptText, RevertBusy, RunState, SendState, SessionList, Status,
};
use crate::view::{look, pasted};
use cards::Cards;
use claude_switch_core::goal;

use super::slash::{SlashDispatch, SlashMenu, SlashOutcome, SlashResolution};

pub(super) const LINE: f32 = 21.0;
const EDITOR_PAD: f32 = 8.0;
pub(super) const MIN_HEIGHT: f32 = 30.0 + EDITOR_PAD + LINE;
pub(super) const TEXT_SIZE: f32 = 15.0;
pub(super) const MIN_LINES: usize = 3;
pub(super) const MAX_SHARE: f32 = 0.4;
pub(super) const MAX_MEASURE: f32 = 900.0;
pub(super) const BOX_PAD: f32 = 8.0;
const COMPACT_EDITOR: f32 = 46.0;
const MIN_CONVERSATION: f32 = 80.0;
const SEND: f32 = 32.0;
const STOP_SLOT: f32 = 26.0;
const PILL_FONT: f32 = 11.5;
const CHIP_H: f32 = 24.0;
const MODEL_MAX_W: f32 = 210.0;
const AGENT_MAX_W: f32 = 136.0;
/// Show a search field in the model menu once there are more than this many models.
pub(super) const MODEL_SEARCH_THRESHOLD: usize = 8;

/// Context menu IDs delegated from `TextArea` so Copy/Cut use the host clipboard
/// and Paste supports HTML-to-Markdown conversion like Claude's Chat.
const MENU_COPY: u32 = 1;
const MENU_CUT: u32 = 2;
const MENU_PASTE: u32 = 3;
const MENU_PASTE_PLAIN: u32 = 4;
const MENU_GOAL: u32 = 5;
const MENU_UNDO: u32 = 6;
const MENU_REDO: u32 = 7;

/// What the box's menu depends on in a native tab.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct NativeMenu {
    has_goal: bool,
    /// Undo and Redo go to a draft that a recalled prompt set aside.
    recall: (bool, bool),
}

fn editor_context_menu(native: Option<NativeMenu>) -> ContextMenu {
    let mut sections =
        vec![ContextSection::new().item(Item::new(MENU_PASTE_PLAIN, "Paste as plain text").hint("Ctrl+Shift+V"))];
    if let Some(NativeMenu { has_goal, .. }) = native {
        sections
            .push(ContextSection::new().item(Item::new(MENU_GOAL, if has_goal { "Edit goal…" } else { "Set goal…" })));
    }
    let mut menu = ContextMenu::new(Vec::new(), sections);
    let (undo, redo) = native.unwrap_or_default().recall;
    if undo {
        menu = menu.report_edit(MenuAction::Undo, MENU_UNDO, Some(true));
    }
    if redo {
        menu = menu.report_edit(MenuAction::Redo, MENU_REDO, Some(true));
    }
    menu.report_edit(MenuAction::Copy, MENU_COPY, None).report_edit(MenuAction::Cut, MENU_CUT, None).report_edit(
        MenuAction::Paste,
        MENU_PASTE,
        None,
    )
}

/// InfoBar action IDs for state banners inside the composer.
const ACT_START_SERVER: u32 = 1;
const ACT_OPEN_TERMINAL: u32 = 2;
const ACT_REDO: u32 = 3;
pub(super) const ACT_RETRY_HISTORY: u32 = 4;
pub(super) const ACT_REVIEW_WORK: u32 = 5;
const ACT_NEW_CHAT: u32 = 6;
const NATIVE: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToolbarHit {
    OpenPaste(usize),
    Unpaste(usize),
    RemovePaste(usize),
    MorePastes,
    RemovePicture(usize),
    RemoveFile(usize),
    Attach,
    Details,
    Model,
    Effort,
    Context,
    Mode,
    Handover,
    Clear,
    Own(usize),
    Overflow,
    Agent,
    Commands,
    Compact,
    Terminal,
    Send,
    Stop,
    NextPrompt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PickerKind {
    Attach,
    Sessions,
    Model,
    Effort,
    Overflow,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PickerChoice {
    Files,
    Picture,
    Session(Option<String>),
    Model(ModelRef),
    /// The native agent may start workflows by itself, or not: the effort menu's last entry.
    Workflows(bool),
    Overflow(OverflowItem),
    Agent(String),
    Empty,
}

struct PickerMenu {
    kind: PickerKind,
    waiting: Option<u64>,
    started_with: Option<String>,
    checking: Option<u64>,
    cascade: Cascade<PickerChoice>,
    filter_input: FieldInput,
    clear_held: bool,
    has_preedit: bool,
    touched: bool,
}

fn picker_untouched(picker: &PickerMenu) -> bool {
    !picker.touched
        && !picker.has_preedit
        && !picker.clear_held
        && !picker.filter_input.menu_open()
        && picker.cascade.menu(1).is_none()
        && picker.cascade.menu(0).is_none_or(|root| root.hover.is_none() && root.query().is_empty())
}

/// How much of the composer draft a staged send or slash command owns and consumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DraftCleanup {
    /// Leave editor text, cards, files, and pictures untouched (shortcuts, buttons, auto handovers).
    Keep,
    /// Consume only the command text in the editor while preserving attached files and pictures.
    CommandTextOnly,
    /// Consume the entire composer draft (text, cards, attached files, and pictures).
    FullDraft,
}

/// What the composer wants `OpenCodePane` to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ComposerAction {
    ChoosePictures,
    Unused,
    Taken,
    Redraw,
    Inserted,
    Send { prompt: PromptText, cleanup: DraftCleanup },
    OpenPaste(std::sync::Arc<pasted::Paste>),
    RunSlash { name: String, text: String, raw: String, prompt: Option<PromptText>, cleanup: DraftCleanup },
    RunOwn(String),
    TogglePin(String),
    Compact { raw: Option<String>, cleanup: DraftCleanup },
    Handover,
    Clear { from_editor: bool },
    OpenContext,
    OpenTasks,
    OpenGoal { text: Option<String>, from_editor: bool },
    ToggleDetails,
    OpenModeMenu([i32; 4]),
    PickMode(NativeMode),
    Undo,
    Redo,
    Stop,
    StartServer,
    RetryHistory,
    NativeAction(u32),
    ReviewWork,
    OpenTerminal,
    ListSessions(u64),
    NewSession,
    CheckSession(u64, String),
    OpenedModelPicker,
    PickModel(ModelRef),
    Workflows(bool),
    PickAgent(String),
    Copy(String),
    Cut(String),
}

impl ComposerAction {
    pub fn taken(&self) -> bool {
        !matches!(self, Self::Unused)
    }
}

/// Maximum message/draft size accepted on typing, pasting, or sending (1 MiB).
/// Saved rows and merged/restored text are never clipped silently; limits are refused up front.
pub const MAX_DRAFT_BYTES: usize = crate::opencode_chat::types::MAX_PROMPT_BYTES;
/// Maximum unresolved outgoing prompts allowed before refusing a new send.
pub const MAX_OUTGOING_UNSENT: usize = 32;

const DRAFT_LIMIT_MSG: &str = "Message box is at the 1 MiB limit. Shorten the draft to add more text.";
const SEND_SIZE_LIMIT_MSG: &str = "This message is over the 1 MiB limit. Shorten it before sending.";
const OUTGOING_LIMIT_MSG: &str =
    "Too many unsent messages waiting (limit 32). Take one back or wait for one to send first.";

/// Measured heights for laying out the composer inside a pane column.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct BoxLayout {
    pub box_frame: Rect,
    pub editor: Rect,
    pub notice: Rect,
    pub toolbar: Rect,
    cards: bool,
    pub stacked: bool,
    pub total_h: f32,
}

impl BoxLayout {
    pub(super) fn has_line(self) -> bool {
        self.editor.h >= EDITOR_PAD + LINE && self.editor.w >= 24.0
    }
}

pub(super) struct Composer {
    editor: TextArea,
    area: Option<Area>,
    hidden: bool,
    deferred_returns: Vec<PromptText>,
    cards: Cards,
    pictures: Vec<pictures::Chip>,
    attached_files: Vec<std::path::PathBuf>,
    pub(super) wake: Option<crate::view::Wake>,
    pub layout: BoxLayout,
    hits: Vec<(Rect, ToolbarHit)>,
    /// A native agent tab (`native_chat`): uses configured composer slots, native mode picker,
    /// Clear, Handover, Context, Details and slash commands.
    pub(super) native: bool,
    pub(super) native_prefs: NativeComposerPrefs,
    overflow_items: Vec<OverflowItem>,
    hover: Option<ToolbarHit>,
    /// A Send press carries the draft the user saw at that moment.
    pressed: Option<(ToolbarHit, Option<PromptText>)>,
    notice_bar: Option<InfoBar>,
    notice_hover: Option<InfoHit>,
    notice_pressed: Option<InfoHit>,
    picker: Option<PickerMenu>,
    session_request: u64,
    slash: SlashMenu,
    files: files::FilePicker,
    recall: PromptRecall,
    history: HistoryPopup,
    dismissed_next_prompt: Option<String>,
    context_menu: Option<NativeMenu>,
    limit_notice: Option<String>,
    /// The `/model` or `/effort` line just taken out of the box, until its pick is taken.
    model_command: String,
    caret: Option<Rect>,
    scale: f32,
    high_contrast: bool,
    mouse: (f32, f32),
    #[cfg(test)]
    pub(super) model_picker_rebuilds: usize,
}

/// The box's editor, empty. Each draft has one of its own.
fn new_editor() -> TextArea {
    let mut editor = TextArea::new()
        .undo_reports(true)
        .line_height(LINE / TEXT_SIZE)
        .caret_height(18.0 / TEXT_SIZE)
        .tab_key(TabKey::MoveFocus)
        .labels(EditLabels::ENGLISH)
        .undo_labels("Undo", "Redo");
    editor.set_context_menu(Some(editor_context_menu(None)));
    editor
}

impl Composer {
    pub fn new(draft: DraftText) -> Self {
        let mut editor = new_editor();
        let cards = Cards::restore(&mut editor, &draft);
        let mut pictures: Vec<_> = draft.prompt.pictures.iter().map(pictures::Chip::restored).collect();
        if draft.prompt.unavailable {
            pictures.push(pictures::Chip::unavailable());
        }
        Self {
            editor,
            area: None,
            hidden: false,
            deferred_returns: Vec::new(),
            cards,
            pictures,
            attached_files: Vec::new(),
            wake: None,
            layout: BoxLayout::default(),
            hits: Vec::new(),
            native: false,
            native_prefs: NativeComposerPrefs::default(),
            overflow_items: Vec::new(),
            hover: None,
            pressed: None,
            notice_bar: None,
            notice_hover: None,
            notice_pressed: None,
            picker: None,
            session_request: 0,
            slash: SlashMenu::default(),
            files: files::FilePicker::default(),
            recall: PromptRecall::default(),
            history: HistoryPopup::default(),
            dismissed_next_prompt: None,
            context_menu: None,
            limit_notice: None,
            model_command: String::new(),
            caret: None,
            scale: 1.0,
            high_contrast: false,
            mouse: (-1.0, -1.0),
            #[cfg(test)]
            model_picker_rebuilds: 0,
        }
    }

    pub fn limit_notice(&self) -> Option<&str> {
        self.limit_notice.as_deref()
    }

    pub fn set_notice(&mut self, msg: impl Into<String>) {
        self.limit_notice = Some(msg.into());
    }

    /// Takes `msg` away when it no longer holds; another notice stays.
    pub fn drop_notice(&mut self, msg: &str) {
        self.limit_notice.take_if(|shown| shown == msg);
    }

    pub fn clear_draft(&mut self) {
        self.deferred_returns.clear();
        self.pictures.clear();
        self.attached_files.clear();
        self.limit_notice = None;
        self.slash.close();
        self.files.close();
        self.recall.end();
        self.history.close();
        self.editor.set_text("");
        self.cards = Cards::default();
    }

    fn sync_context_menu(&mut self, status: &Status) {
        let recall = self.undoes_recall();
        let want = self.native.then_some(NativeMenu { has_goal: status.native_goal.is_some(), recall });
        if self.context_menu != want {
            self.context_menu = want;
            self.editor.set_context_menu(Some(editor_context_menu(want)));
        }
    }

    /// Suggested next prompt currently shown inside an empty native composer box.
    pub(super) fn visible_next_prompt<'a>(&self, status: &'a Status) -> Option<&'a str> {
        if !self.native
            || !self.native_prefs.prompt_suggestions
            || matches!(status.run, RunState::Running | RunState::Stopping)
            || !self.editor.text().is_empty()
            || !self.pictures.is_empty()
            || !self.attached_files.is_empty()
        {
            return None;
        }
        let next = status
            .next_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('/') && !s.starts_with('!'))?;
        if self.dismissed_next_prompt.as_deref() == Some(next) {
            return None;
        }
        Some(next)
    }

    /// Accepts a next-prompt suggestion into the editor without sending it. Command-like
    /// suggestions are escaped with a leading space so an accepted suggestion can never execute as
    /// a local slash command.
    fn accept_next_prompt(&mut self, text: &str) -> ComposerAction {
        let trimmed = text.trim();
        let safe = if trimmed.starts_with('/') { format!(" {trimmed}") } else { trimmed.to_owned() };
        self.dismissed_next_prompt = Some(text.to_owned());
        self.recall.end();
        self.history.close();
        self.slash.close();
        self.files.close();
        self.limit_notice = None;
        self.cards = Cards::default();
        self.editor.set_text(&safe);
        self.inserted()
    }

    /// True when the composer holds any draft text, attachments, pictures, or deferred returns
    /// (including a draft held aside during recall).
    pub(super) fn has_any_draft(&self) -> bool {
        !self.editor.text().is_empty()
            || !self.pictures.is_empty()
            || !self.attached_files.is_empty()
            || !self.deferred_returns.is_empty()
            || self.recall.active()
    }

    /// True when clearing the tab would discard composer content beyond a bare `/clear`, `/new`,
    /// or `/reset` command typed in the editor (attachments, pictures, deferred returns, recalled
    /// draft, or other text).
    pub(in crate::view::opencode) fn has_clear_residual_draft(&self, from_editor: bool) -> bool {
        if !from_editor {
            return self.has_any_draft();
        }
        if !self.attached_files.is_empty()
            || !self.pictures.is_empty()
            || !self.deferred_returns.is_empty()
            || self.recall.active()
        {
            return true;
        }
        let trimmed = self.editor.text().trim();
        !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("/clear")
            && !trimmed.eq_ignore_ascii_case("/new")
            && !trimmed.eq_ignore_ascii_case("/reset")
    }

    /// Fingerprint of durable draft + live attachment counts used to detect changes while a Clear
    /// confirmation dialog is open.
    pub(in crate::view::opencode) fn clear_draft_fingerprint(&self) -> (usize, usize, usize) {
        (self.durable_draft().len(), self.pictures.len(), self.attached_files.len())
    }

    /// Fills a welcome starter `/command ` into the editor without sending it, using the same
    /// reversible draft transaction as Up/Down and Ctrl+R so Escape restores any prior draft.
    pub(super) fn fill_starter_command(&mut self, generation: u64, name: &str) -> ComposerAction {
        let line = format!("/{name} ");
        self.history.close();
        self.enter_reversible_draft(generation, None, &line, false);
        self.sync_completions();
        ComposerAction::Inserted
    }

    fn would_exceed_draft_limit(&self, added_bytes: usize) -> bool {
        if added_bytes == 0 {
            return false;
        }
        let current = self.expanded_len(0..self.editor.text().len());
        let replacing = self.expanded_len(self.editor.selection());
        current.saturating_sub(replacing).saturating_add(added_bytes) > MAX_DRAFT_BYTES
    }

    pub fn has_selection(&self) -> bool {
        self.editor.has_selection()
    }

    pub fn set_high_contrast(&mut self, on: bool) {
        self.high_contrast = on;
        if let Some(picker) = &mut self.picker {
            picker.cascade.set_high_contrast(on);
        }
    }

    pub fn complete_cut(&mut self, copied: &str) -> bool {
        if self.hidden {
            return false;
        }
        if copied.is_empty() || self.selected() != copied {
            return false;
        }
        self.edit(|e| {
            e.delete_selection();
            Outcome::Edited
        });
        self.limit_notice = None;
        true
    }

    /// The box can take a Quote reply of `selection`: it is drawn with room for a line, and the
    /// quote fits under the draft limit.
    pub fn takes_quote(&self, selection: &str) -> bool {
        !self.hidden
            && !self.would_exceed_draft_limit_at_end(crate::view::quote::addition(self.editor.text(), selection).len())
    }

    /// Quote reply (`view::quote`): `selection` quoted at the end of the draft whatever the caret
    /// was, the caret after it, as one undo step that brings the caret and selection back. A quote
    /// over the draft limit is refused with the limit's notice, as a paste is.
    pub fn quote(&mut self, selection: &str) -> ComposerAction {
        if self.hidden || selection.is_empty() {
            return ComposerAction::Unused;
        }
        let added = crate::view::quote::addition(self.editor.text(), selection);
        if self.would_exceed_draft_limit_at_end(added.len()) {
            self.limit_notice = Some(DRAFT_LIMIT_MSG.into());
            return ComposerAction::Redraw;
        }
        if !self.append_plain(&added) {
            return ComposerAction::Unused;
        }
        self.editor.end_undo_step();
        self.inserted()
    }

    fn would_exceed_draft_limit_at_end(&self, added_bytes: usize) -> bool {
        self.expanded_len(0..self.editor.text().len()).saturating_add(added_bytes) > MAX_DRAFT_BYTES
    }

    pub fn popup_open(&self) -> bool {
        self.picker.is_some()
            || self.slash.is_open()
            || self.files.is_open()
            || self.history.is_open()
            || self.editor.menu_open()
    }

    pub(super) fn enable_files(&mut self, folder: std::path::PathBuf, private: Vec<std::path::PathBuf>) {
        self.files.root = Some(folder);
        self.files.private = private;
    }

    /// The new pane's folder for `@`: the tab may have moved to another one.
    pub(super) fn follow_folder(&mut self, new: &Composer) {
        if new.files.root.is_some() && (&new.files.root, &new.files.private) != (&self.files.root, &self.files.private)
        {
            self.files.close();
            self.files.root = new.files.root.clone();
            self.files.private = new.files.private.clone();
        }
    }

    pub(super) fn collect_files(&mut self) -> bool {
        self.files.collect()
    }

    #[cfg(test)]
    pub(super) fn files_loading(&self) -> bool {
        self.files.loading()
    }

    #[cfg(test)]
    pub(super) fn file_popup_bounds(&self) -> Rect {
        self.files.bounds
    }

    fn choose_file(&mut self, row: usize) -> ComposerAction {
        let token = files::FilePicker::token(&self.editor);
        let insertion = self.files.path(row).map(crate::view::chat::popups::mention);
        self.files.close();
        if let (Some(token), Some(mut insertion)) = (token, insertion) {
            if self.editor.text()[token.end..].starts_with(char::is_whitespace) {
                insertion.pop();
            }
            let length = self.expanded_len(0..self.editor.text().len());
            if length - self.expanded_len(token.clone()) + insertion.len() <= MAX_DRAFT_BYTES {
                self.edit_from(token.start, |editor| {
                    if editor.replace_range(token, &insertion) { Outcome::Edited } else { Outcome::Redraw }
                });
            } else {
                self.set_notice(DRAFT_LIMIT_MSG);
            }
        }
        ComposerAction::Redraw
    }

    pub fn picker_kind(&self) -> Option<PickerKind> {
        self.picker.as_ref().map(|p| p.kind)
    }

    pub fn picker_has_filter(&self) -> bool {
        self.picker.as_ref().and_then(|p| p.cascade.menu(0)).is_some_and(mdshared_ui::menu::Menu::has_filter)
    }

    pub fn has_preedit(&self) -> bool {
        self.editor.preedit().is_some() || self.picker.as_ref().is_some_and(|p| p.has_preedit)
    }

    pub fn clear_all_preedits(&mut self) -> bool {
        let mut changed = self.editor.preedit_input(None).redraw();
        if let Some(picker) = &mut self.picker {
            picker.has_preedit = false;
            if let Some(root) = picker.cascade.menu_mut(0)
                && let Some(ff) = root.filter_field_mut()
            {
                changed |= picker.filter_input.preedit(ff.field_mut(), None).redraw();
            }
        }
        changed
    }

    #[cfg(test)]
    pub fn ime_caret(&self) -> Option<Rect> {
        if let Some(picker) = &self.picker
            && let Some(root) = picker.cascade.menu(0)
            && root.filter_focused()
        {
            return Some(root.filter_rect());
        }
        self.caret
    }

    pub fn deadline(&self) -> Option<Instant> {
        let picker_due = self
            .picker
            .as_ref()
            .and_then(|p| [p.cascade.deadline(), p.filter_input.deadline()].into_iter().flatten().min());
        [self.editor.deadline(), picker_due].into_iter().flatten().min()
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(picker) = &mut self.picker {
            changed |= picker.cascade.tick(now);
            let scale = self.scale;
            if let Some(root) = picker.cascade.menu_mut(0)
                && root.has_filter()
            {
                let rect = root.filter_rect();
                if let Some(ff) = root.filter_field_mut() {
                    let area = ff.input_area(rect, scale);
                    changed |= with_gfx(|gfx| picker.filter_input.tick(ff.field_mut(), gfx, area, now)).redraw();
                }
            }
        }
        if let Some(area) = self.area {
            changed |= with_gfx(|gfx| self.editor.tick(gfx, area, now)).redraw();
        }
        changed
    }

    /// Cancels every held drag or button press without firing any action.
    pub fn cancel(&mut self) -> bool {
        let mut changed = self.pressed.take().is_some();
        changed |= self.notice_pressed.take().is_some();
        changed |= self.slash.cancel();
        changed |= self.files.pressed.take().is_some();
        changed |= self.history.pressed.take().is_some();
        changed |= self.editor.cancel();
        if let Some(picker) = &mut self.picker {
            changed |= picker.filter_input.cancel();
            if picker.clear_held {
                picker.clear_held = false;
                if let Some(root) = picker.cascade.menu_mut(0)
                    && let Some(ff) = root.filter_field_mut()
                {
                    ff.cancel_press();
                }
                changed = true;
            }
        }
        changed
    }

    pub fn pointer_left(&mut self) {
        self.files.hover = None;
        self.history.hover = None;
        self.mouse = (-1.0, -1.0);
        self.hover = None;
        self.notice_hover = None;
    }

    /// Computes the horizontal box column (`x`, `measure`) matching Claude's Chat.
    pub fn column_box(area: Rect, column: (f32, f32)) -> (f32, f32) {
        let (col_x, col_w) = column;
        let text_w = col_w.min(MAX_MEASURE);
        let measure = (text_w + 2.0 * look::INSET).min(area.w);
        let x = (col_x + (col_w - text_w) / 2.0 - look::INSET).max(area.x).min(area.x + (area.w - measure).max(0.0));
        (x, measure)
    }

    /// Measures the composer height for `status` inside `area`, returning its internal layout
    /// positioned with `top` at `y = 0` (the caller translates it to its final `y`).
    pub fn measure(
        &mut self,
        p: &mut Painter,
        area: Rect,
        column: (f32, f32),
        status: &Status,
        available_h: f32,
        panel_room: bool,
    ) -> BoxLayout {
        let (x, measure) = Self::column_box(area, column);
        let inner_w = (measure - 2.0 * BOX_PAD).max(0.0);
        let stacked = if self.native {
            self.measure_native_stacked(p, inner_w, status, panel_room)
        } else {
            let (model_label, agent_label) = (model_chip_label(status), agent_chip_label(status));
            let model_w = chip_width(p, &model_label, MODEL_MAX_W);
            let agent_w = chip_width(p, &agent_label, AGENT_MAX_W);
            let cmds_w = pill_width(p, "/ …");
            let compact_w = pill_width(p, "/compact");
            let term_w = pill_width(p, "Open in terminal");
            let left_w = model_w + 4.0 + agent_w + 4.0 + cmds_w + 4.0 + compact_w + 1.0;
            let right_w = pill_width(p, "Attach…") + 4.0 + term_w + 4.0 + STOP_SLOT + 4.0 + SEND + 1.0;
            inner_w < left_w + right_w + 8.0
        };
        let toolbar_h = if stacked { 64.0 } else { 34.0 };

        let bar = state_infobar(status, self.native);
        let notice_h = bar.as_ref().map_or(0.0, |b| b.height(p, (inner_w - 4.0).max(0.0)).ceil() + 4.0);
        self.notice_bar = bar;

        // When a decision needs the space, keep a single-line draft instead
        // of placing a clipped toolbar over the card.
        let toolbar_h = if available_h < MIN_HEIGHT + toolbar_h + notice_h { 0.0 } else { toolbar_h };
        let notice_h = notice_h.min((available_h - MIN_HEIGHT).max(0.0));
        let base = 30.0 + toolbar_h + notice_h;
        let cards = if available_h >= base + COMPACT_EDITOR + self.card_height() { self.card_height() } else { 0.0 };
        let chrome = base + cards;
        let max_box_h = (available_h * MAX_SHARE + 16.0).max(chrome + COMPACT_EDITOR);
        let max_editor_h = (max_box_h - chrome).max(COMPACT_EDITOR);
        let max_lines = ((max_editor_h - 8.0) / LINE).ceil().max(MIN_LINES as f32) as usize;
        let lines = self.wrapped_lines(p, (inner_w - 16.0).max(24.0), max_lines);

        let roomy = chrome + editor_height(MIN_LINES);
        let least = if available_h - roomy >= MIN_CONVERSATION { roomy } else { chrome + COMPACT_EDITOR };
        let grown = chrome + editor_height(lines);
        let cap = (available_h * MAX_SHARE + 16.0).max(least);
        let total_h = available_h.min(grown.clamp(least, cap));

        let box_frame = Rect::new(x, 4.0, measure, (total_h - 16.0).max(0.0));
        let inner = Rect::new(box_frame.x + BOX_PAD, box_frame.y + 6.0, inner_w, (box_frame.h - 14.0).max(0.0));
        let toolbar = Rect::new(inner.x, inner.bottom() - toolbar_h, inner.w, toolbar_h);
        let notice = Rect::new(inner.x, toolbar.y - notice_h, inner.w, notice_h);
        let editor = Rect::new(inner.x, inner.y + cards, inner.w, (notice.y - inner.y - cards).max(0.0));
        BoxLayout { box_frame, editor, notice, toolbar, cards: cards > 0., stacked, total_h }
    }

    fn wrapped_lines(&self, p: &mut Painter, wrap_w: f32, max_lines: usize) -> usize {
        let text = self.editor.text();
        if text.is_empty() {
            return 1;
        }
        let base = p.paragraph_height(Face::Ui, TEXT_SIZE, f32::INFINITY, "Mg").max(1.0);
        let mut total = 0usize;
        for para in text.split('\n') {
            if para.is_empty() {
                total += 1;
            } else {
                let h = p.paragraph_height(Face::Ui, TEXT_SIZE, wrap_w, para);
                total += (h / base).round().max(1.0) as usize;
            }
            if total >= max_lines {
                return max_lines;
            }
        }
        total.max(1)
    }

    /// Draws the composer box translated to `top_y`. Call [`draw_overlays`](Self::draw_overlays)
    /// last on top of the whole pane.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        mut layout: BoxLayout,
        top_y: f32,
        status: &Status,
        mouse: (f32, f32),
        focused: bool,
        anim: &mut Animator,
        blink: Option<Duration>,
        panel_room: bool,
        panel_open: bool,
    ) {
        self.scale = p.scale;
        let bg_mouse = if self.popup_open() { (-1.0, -1.0) } else { mouse };
        self.mouse = bg_mouse;

        layout.box_frame.y += top_y;
        layout.editor.y += top_y;
        layout.notice.y += top_y;
        layout.toolbar.y += top_y;
        self.layout = layout;
        self.hits.clear();
        self.hidden = !layout.has_line();
        if self.hidden {
            self.hide();
            return;
        }
        while !self.deferred_returns.is_empty() {
            for returned in std::mem::take(&mut self.deferred_returns) {
                self.put_back(&returned);
            }
        }

        let box_clip = p.clip(Rect::new(
            layout.box_frame.x - 4.0,
            layout.box_frame.y - 4.0,
            layout.box_frame.w + 8.0,
            layout.box_frame.h + 12.0,
        ));
        look::raised_box(p, pal, layout.box_frame, focused);

        if layout.cards {
            self.draw_cards(p, pal);
        }
        // Editor area with Claude's Chat padding (10 px horizontal, 8 px top so first line aligns).
        let text_rect = Rect::new(
            layout.editor.x + 10.0,
            layout.editor.y + EDITOR_PAD,
            (layout.editor.w - 10.0).max(0.0),
            (layout.editor.h - EDITOR_PAD).max(0.0),
        );
        self.editor.set_placeholder(if self.native { native_placeholder(status) } else { placeholder_for(status) });
        let area = Area::new(text_rect, Face::Ui, TEXT_SIZE, p.scale);
        self.area = Some(area);
        let mut colors = AreaColors::from_palette(pal);
        colors.caret = pal.accent;
        let caret_on = self.editor.blink_caret(anim, "opencode-composer-caret", blink, focused);
        let highlight = mdshared_ui::tokens::highlight_pair(pal, self.high_contrast);
        self.caret = self.editor.draw_highlighted(p, area, &colors, highlight, focused, caret_on);
        if let Some(next) = self.visible_next_prompt(status)
            && text_rect.h >= LINE + 22.0
        {
            let r = crate::view::chat::composer::draw_next_prompt_chip(
                p,
                pal,
                text_rect.x - 2.0,
                text_rect.y + LINE + 2.0,
                text_rect.w,
                next,
                self.hover == Some(ToolbarHit::NextPrompt),
            );
            self.hits.push((r, ToolbarHit::NextPrompt));
        }
        self.editor.draw_bars(p, pal, area, layout.editor.contains(bg_mouse.0, bg_mouse.1));

        // State notice InfoBar (connecting, no server, starting, lost, unsupported, broken turn).
        if let Some(bar) = &self.notice_bar
            && layout.notice.h > 0.0
        {
            let r = layout.notice.inset(2.0);
            let hover = self.notice_hover.filter(|_| !self.popup_open());
            let pressed = self.notice_pressed.filter(|_| !self.popup_open());
            draw_infobar_with(
                p,
                pal,
                r,
                bar,
                InfoLook { hover, pressed, high_contrast: self.high_contrast, ..InfoLook::default() },
            );
        }

        if layout.toolbar.h > 0.0 {
            if self.native {
                self.draw_native_toolbar(p, pal, status, panel_room, panel_open);
            } else {
                self.draw_toolbar(p, pal, status);
            }
        }
        p.restore(box_clip);
    }

    /// Draws open popups (model/agent picker, slash menu, history search, or editor context menu) above everything else.
    pub fn draw_overlays(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        window: Rect,
        status: &Status,
        model: &crate::view::model::Model,
    ) {
        if self.files.is_open() && !self.editor.menu_open() {
            self.files.draw(p, pal, self.layout.box_frame, window);
        }
        if self.history.is_open() && !self.editor.menu_open() {
            self.history.draw(p, pal, self.layout.box_frame, window, model);
        }
        if self.slash.is_open() {
            self.slash.draw(
                p,
                pal,
                self.layout.box_frame,
                window,
                self.editor.text(),
                status,
                self.native,
                &self.native_prefs.pins,
                self.native_prefs.sandbox_available,
            );
        }
        if let Some(picker) = &mut self.picker {
            picker.cascade.draw_in(p, pal, window);
            if picker.kind == PickerKind::Sessions
                && let Some(root) = picker.cascade.menu(0)
                && !root.query().is_empty()
                && picker.cascade.matches(0) == 0
            {
                let message =
                    root.items.iter().find(|row| !row.enabled).map_or("No matching sessions", |row| row.label.as_str());
                mdshared_ui::overlay::Bubble::tip(p, message, root.rect(), window.right(), window.bottom())
                    .draw(p, pal);
            }
            if picker.filter_input.menu_open() {
                picker.filter_input.draw_menu(p, pal, window);
            }
        }
        if self.editor.menu_open() {
            self.editor.draw_menu(p, pal, window);
        }
    }

    fn draw_toolbar(&mut self, p: &mut Painter, pal: &Palette, status: &Status) {
        let r = self.layout.toolbar;
        let mut x = r.x + 1.0;
        let top = r.y + (SEND - CHIP_H) / 2.0;

        let model_label = model_chip_label(status);
        let agent_label = agent_chip_label(status);
        let model_w = chip_width(p, &model_label, MODEL_MAX_W);
        let agent_w = chip_width(p, &agent_label, AGENT_MAX_W);
        let term_w = pill_width(p, "Open in terminal");

        let attach_w = pill_width(p, "Attach…");
        let right_reserve =
            if self.layout.stacked { 0.0 } else { attach_w + 4.0 + term_w + 4.0 + STOP_SLOT + 4.0 + SEND + 1.0 };
        let left_limit = (r.right() - right_reserve).max(x);

        let m_w = model_w.min((left_limit - x).max(0.0));
        if m_w >= 40.0 {
            let chip = Rect::new(x, top, m_w, CHIP_H);
            let picked = self.picker_kind() == Some(PickerKind::Model);
            self.draw_state_chip(p, pal, chip, &model_label, ToolbarHit::Model, picked);
            x += m_w + 4.0;
        }
        if self.native {
            // The model and Attach only: the rest is OpenCode's.
            return self.draw_send_row(p, pal, status, r, attach_w, 0.0);
        }
        let a_w = agent_w.min((left_limit - x).max(0.0));
        if a_w >= 40.0 {
            let chip = Rect::new(x, top, a_w, CHIP_H);
            let picked = self.picker_kind() == Some(PickerKind::Agent);
            self.draw_state_chip(p, pal, chip, &agent_label, ToolbarHit::Agent, picked);
            x += a_w + 4.0;
        }
        let cmds_w = pill_width(p, "/ …");
        if x + cmds_w <= left_limit + 1.0 {
            let chip = Rect::new(x, top, cmds_w, CHIP_H);
            let picked = self.slash.is_open() || self.picker_kind() == Some(PickerKind::Sessions);
            self.draw_state_chip(p, pal, chip, "/ …", ToolbarHit::Commands, picked);
            x += cmds_w + 4.0;
        }
        let compact_w = pill_width(p, "/compact");
        if x + compact_w <= left_limit + 1.0 {
            let chip = Rect::new(x, top, compact_w, CHIP_H);
            self.draw_state_chip(p, pal, chip, "/compact", ToolbarHit::Compact, status.compaction.is_active());
        }
        self.draw_send_row(p, pal, status, r, attach_w, term_w);
    }

    /// Send or Stop at the right, and the Attach and terminal pills before them when they have
    /// a width (none in a native tab).
    fn draw_send_row(&mut self, p: &mut Painter, pal: &Palette, status: &Status, r: Rect, attach_w: f32, term_w: f32) {
        let row_y = r.y + if self.layout.stacked { SEND - 2.0 } else { 0.0 };
        let rsend = Rect::new(r.right() - SEND - 1.0, row_y, SEND, SEND);
        let pill_y = row_y + (SEND - CHIP_H) / 2.0;

        let running = matches!(status.run, RunState::Running | RunState::Stopping)
            || self.native && status.panels.children.iter().any(|c| c.state.active());
        let stopping = status.run == RunState::Stopping;
        let has_text = !self.pictures.is_empty() || self.saved_draft().has_content();
        let link_ready = matches!(status.link, LinkState::Ready { .. });

        // Send becomes Stop while a turn runs and the box is empty;
        // with text in it, Send stays available and Stop stands beside it.
        if running && !has_text {
            self.draw_round_stop(p, pal, rsend, !stopping);
        } else {
            let can_send = link_ready && has_text && !status.session_sync_pending;
            self.draw_send(p, pal, rsend, can_send);
            if running {
                let stop_r = Rect::new(rsend.x - STOP_SLOT - 3.0, pill_y, CHIP_H, CHIP_H);
                self.draw_small_stop(p, pal, stop_r, !stopping);
            }
        }

        if attach_w <= 0.0 {
            return;
        }
        let term_x = rsend.x - STOP_SLOT - 4.0 - term_w;
        let attach_x = if term_x >= r.x + attach_w + 4. { term_x - attach_w - 4. } else { r.x };
        if attach_x + attach_w <= rsend.x - STOP_SLOT {
            self.draw_panel_pill(p, pal, Rect::new(attach_x, pill_y, attach_w, CHIP_H), "Attach…", ToolbarHit::Attach);
        }
        if term_x >= r.x + attach_w + 4. {
            let term_r = Rect::new(term_x, pill_y, term_w, CHIP_H);
            self.draw_panel_pill(p, pal, term_r, "Open in terminal", ToolbarHit::Terminal);
        }
    }

    fn draw_state_chip(&mut self, p: &mut Painter, pal: &Palette, r: Rect, label: &str, hit: ToolbarHit, picked: bool) {
        let hot = self.hover == Some(hit);
        let fill = if hot {
            pal.hover
        } else if picked {
            pal.on
        } else {
            pal.bar
        };
        let ink = if picked { pal.accent } else { pal.text };
        p.rbox(r, 5.0, fill);
        let tw = p.measure(Face::Semibold, PILL_FONT, label);
        if tw <= r.w - 10.0 {
            p.text_center(Face::Semibold, PILL_FONT, r, label, ink);
        } else {
            p.text(Face::Semibold, PILL_FONT, r.x + 6.0, r.cy(), label, ink, (r.w - 12.0).max(0.0));
        }
        self.hits.push((r, hit));
    }

    fn draw_panel_pill(&mut self, p: &mut Painter, pal: &Palette, r: Rect, label: &str, hit: ToolbarHit) {
        let hot = self.hover == Some(hit);
        let fill = if hot { pal.hover } else { pal.bar };
        p.rbox(r, 12.0, fill);
        p.text_center(Face::Semibold, PILL_FONT, r, label, pal.text);
        self.hits.push((r, hit));
    }

    fn draw_send(&mut self, p: &mut Painter, pal: &Palette, r: Rect, armed: bool) {
        let hot = armed && self.hover == Some(ToolbarHit::Send);
        let ground = look::raised(pal);
        let (fill, ink) = if armed {
            (if hot { mix(pal.accent, pal.on_accent, 0.12) } else { pal.accent }, pal.on_accent)
        } else {
            (look::quiet_fill(pal, ground), pal.muted)
        };
        look::round_icon(p, r, fill, look::ARROW_UP, 16.0, ink);
        if armed {
            self.hits.push((r, ToolbarHit::Send));
        }
    }

    /// Round Stop button taking the Send slot while a turn runs and the draft is empty.
    fn draw_round_stop(&mut self, p: &mut Painter, pal: &Palette, r: Rect, enabled: bool) {
        let hot = enabled && self.hover == Some(ToolbarHit::Stop);
        let ground = look::raised(pal);
        let fill = if hot { pal.hover } else { look::quiet_fill(pal, ground) };
        p.rbox(r, r.h / 2.0, fill);
        let side = 10.0;
        let sq = Rect::new(r.cx() - side / 2.0, r.cy() - side / 2.0, side, side);
        p.rbox(sq, 2.0, if enabled { pal.text } else { pal.faint });
        if enabled {
            self.hits.push((r, ToolbarHit::Stop));
        }
    }

    /// Small Stop button beside Send when a turn runs and the draft holds text.
    fn draw_small_stop(&mut self, p: &mut Painter, pal: &Palette, r: Rect, enabled: bool) {
        let hot = enabled && self.hover == Some(ToolbarHit::Stop);
        if hot {
            p.rbox(r, 6.0, pal.hover);
        }
        let side = 9.0;
        let sq = Rect::new(r.cx() - side / 2.0, r.cy() - side / 2.0, side, side);
        p.rbox(sq, 2.0, if enabled { pal.text } else { pal.faint });
        if enabled {
            self.hits.push((r, ToolbarHit::Stop));
        }
    }

    pub fn hide(&mut self) {
        self.hidden = true;
        self.layout = BoxLayout::default();
        self.hits.clear();
        self.cancel();
        self.leave_tab(false);
        self.area = None;
        self.caret = None;
        self.clear_all_preedits();
    }
    pub fn leave_tab(&mut self, keep_sessions: bool) {
        // A terminal confirmation belongs to this tab. A verification in flight
        // must never take focus after leaving it, even if its reply arrives late.
        if keep_sessions && self.picker_kind() == Some(PickerKind::Sessions) {
            if let Some(picker) = &mut self.picker {
                picker.checking = None;
                picker.cascade.cancel_wait();
            }
        } else {
            self.picker = None;
        }
        self.slash.close();
        self.files.close();
        self.history.close();
        self.editor.close_menu();
    }

    pub fn finish_check(&mut self, request: u64) -> bool {
        if !self.picker.as_ref().is_some_and(|p| p.checking == Some(request)) {
            return false;
        }
        self.picker = None;
        true
    }

    pub fn mark_started_with(&mut self, id: Option<String>) {
        if let Some(picker) = &mut self.picker {
            picker.started_with = id;
        }
    }

    pub fn browse_sessions(&mut self, status: &Status) -> ComposerAction {
        self.session_request = self.session_request.wrapping_add(1);
        self.open_picker(PickerKind::Sessions, status);
        ComposerAction::ListSessions(self.session_request)
    }

    /// Replace just the rows. Keep the search text, selection, IME and edit menu if
    /// the user started typing while OpenCode was still returning pages.
    pub fn session_results(&mut self, status: &Status, list: &SessionList) {
        let Some(picker) = &mut self.picker else { return };
        if picker.waiting != Some(list.request) {
            return;
        }
        picker.waiting = None;
        let anchor =
            self.hits.iter().find(|(_, h)| *h == ToolbarHit::Commands).map_or(self.layout.toolbar, |(r, _)| *r);
        // New session is the only selectable row during loading. An explicit
        // keyboard or pointer selection takes priority over the launch hint.
        let chose_new = picker.cascade.menu(0).is_some_and(|menu| menu.hover == Some(0));
        let mut cascade = build_sessions_cascade(anchor, status, Some(list), picker.started_with.as_deref());
        cascade.set_high_contrast(self.high_contrast);
        if let Some(old) = picker.cascade.menu_mut(0).and_then(|m| m.filter_field_mut())
            && let Some(new) = cascade.menu_mut(0).and_then(|m| m.filter_field_mut())
        {
            std::mem::swap(old, new);
        }
        if chose_new {
            cascade.highlight(0, 0);
        } else if let Some(id) = &picker.started_with
            && let Ok(rows) = &list.rows
            && cascade.menu(0).is_some_and(|menu| menu.query().is_empty())
            && let Some(i) = rows.iter().position(|row| &row.id == id)
        {
            cascade.highlight(0, i + 1);
        }
        picker.cascade = cascade;
    }

    fn mode_menu_anchor(&self) -> [i32; 4] {
        let r = self
            .hits
            .iter()
            .rev()
            .find_map(|(r, h)| (*h == ToolbarHit::Mode).then_some(*r))
            .or_else(|| self.hits.iter().rev().find_map(|(r, h)| (*h == ToolbarHit::Overflow).then_some(*r)))
            .unwrap_or_else(|| Rect::new(self.layout.toolbar.x, self.layout.toolbar.y, 120.0, CHIP_H));
        [r.x.round() as i32, r.y.round() as i32, r.w.round() as i32, r.h.round() as i32]
    }

    /// Rebuilds an open model picker from `status` only while the user has not touched it (no
    /// hover/highlight, no open effort submenu, no search query, no scroll). Otherwise keeps the
    /// shown rows frozen until the picker is opened again.
    pub fn refresh_model_picker(&mut self, status: &Status) -> bool {
        let Some(picker) = &mut self.picker else { return false };
        if picker.kind != PickerKind::Model || !picker_untouched(picker) {
            return false;
        }
        let anchor = self
            .hits
            .iter()
            .rev()
            .find_map(|(r, h)| (*h == ToolbarHit::Model).then_some(*r))
            .unwrap_or_else(|| Rect::new(self.layout.toolbar.x, self.layout.toolbar.y, 120.0, CHIP_H));
        let mut cascade = build_model_cascade(status, anchor);
        cascade.set_high_contrast(self.high_contrast);
        picker.filter_input.cancel();
        picker.clear_held = false;
        picker.has_preedit = false;
        picker.cascade = cascade;
        #[cfg(test)]
        {
            self.model_picker_rebuilds += 1;
        }
        true
    }

    /// Opens the model menu. A native tab's window also brings the lists up to date then.
    fn open_model_picker(&mut self, status: &Status) -> ComposerAction {
        self.open_picker(PickerKind::Model, status);
        if self.native { ComposerAction::OpenedModelPicker } else { ComposerAction::Redraw }
    }
    pub fn open_picker(&mut self, kind: PickerKind, status: &Status) -> bool {
        let hit = match kind {
            PickerKind::Attach => ToolbarHit::Attach,
            PickerKind::Sessions => ToolbarHit::Commands,
            PickerKind::Model => ToolbarHit::Model,
            PickerKind::Effort => ToolbarHit::Effort,
            PickerKind::Overflow => ToolbarHit::Overflow,
            PickerKind::Agent => ToolbarHit::Agent,
        };
        let anchor = self
            .hits
            .iter()
            .rev()
            .find_map(|(r, h)| (*h == hit).then_some(*r))
            .unwrap_or_else(|| Rect::new(self.layout.toolbar.x, self.layout.toolbar.y, 120.0, CHIP_H));
        self.open_picker_at(kind, status, anchor);
        true
    }

    fn open_picker_at(&mut self, kind: PickerKind, status: &Status, anchor: Rect) {
        self.slash.close();
        self.editor.close_menu();
        let mut cascade = match kind {
            PickerKind::Attach => Cascade::new_marked(
                vec![
                    MarkedNode::new(Item::new(PickerChoice::Files, "Choose files…")),
                    MarkedNode::new(Item::new(PickerChoice::Picture, "Paste picture")),
                ],
                anchor,
            )
            .min_width(160.)
            .keys_cancel_wait(true),
            PickerKind::Sessions => build_sessions_cascade(anchor, status, None, None),
            PickerKind::Model => build_model_cascade(status, anchor),
            PickerKind::Effort => native_bar::build_effort_cascade(status, anchor),
            PickerKind::Overflow => {
                native_bar::build_overflow_cascade(&self.overflow_items, status, &self.native_prefs, anchor)
            }
            PickerKind::Agent => build_agent_cascade(status, anchor),
        };
        cascade.set_high_contrast(self.high_contrast);
        let filter_input = FieldInput::new().labels(EditLabels::ENGLISH).undo_rows(true);
        let waiting = (kind == PickerKind::Sessions).then_some(self.session_request);
        self.picker = Some(PickerMenu {
            kind,
            waiting,
            started_with: None,
            checking: None,
            cascade,
            filter_input,
            clear_held: false,
            has_preedit: false,
            touched: false,
        });
        self.hover = None;
        self.notice_hover = None;
    }

    /// Returns whether the pointer is over a composer popup or inside the composer box.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.popup_contains(x, y) || self.layout.box_frame.contains(x, y)
    }

    fn popup_contains(&self, x: f32, y: f32) -> bool {
        if self.slash.contains(x, y) {
            return true;
        }
        if self.history.is_open() && self.history.bounds.contains(x, y) {
            return true;
        }
        if let Some(picker) = &self.picker {
            if picker.filter_input.menu_open()
                && picker.filter_input.edit_menu_bounds().is_some_and(|r| r.contains(x, y))
            {
                return true;
            }
            if picker.cascade.contains(x, y) {
                return true;
            }
        }
        self.editor.menu_open() && self.editor.edit_menu_bounds().is_some_and(|r| r.contains(x, y))
    }

    pub fn cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        if let Some(picker) = &self.picker {
            if picker.filter_input.menu_open() {
                return Some(Cursor::Default);
            }
            if let Some(root) = picker.cascade.menu(0)
                && root.has_filter()
                && root.filter_rect().contains(x, y)
            {
                return Some(Cursor::Text);
            }
            if picker.cascade.contains(x, y) {
                return Some(Cursor::Default);
            }
            return Some(Cursor::Default);
        }
        if let Some(c) = self.slash.cursor(x, y) {
            return Some(c);
        }
        if !self.editor.menu_open() && self.history.is_open() && self.history.bounds.contains(x, y) {
            return Some(if self.history.hit(x, y).is_some() { Cursor::Hand } else { Cursor::Default });
        }
        if !self.editor.menu_open() && self.files.bounds.contains(x, y) {
            return Some(if self.files.hit(x, y).is_some() { Cursor::Hand } else { Cursor::Default });
        }
        if self.editor.menu_open() {
            return Some(Cursor::Default);
        }
        if self.hit_toolbar(x, y) == Some(ToolbarHit::NextPrompt) {
            return Some(Cursor::Hand);
        }
        if self.layout.editor.contains(x, y) {
            return Some(Cursor::Text);
        }
        if self.hit_toolbar(x, y).is_some() || self.notice_hover.is_some() {
            return Some(Cursor::Hand);
        }
        if self.layout.box_frame.contains(x, y) {
            return Some(Cursor::Default);
        }
        None
    }

    fn hit_toolbar(&self, x: f32, y: f32) -> Option<ToolbarHit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    fn hit_notice(&self, x: f32, y: f32) -> Option<InfoHit> {
        let bar = self.notice_bar.as_ref()?;
        if self.layout.notice.h <= 0.0 {
            return None;
        }
        let r = self.layout.notice.inset(2.0);
        if !r.contains(x, y) {
            return None;
        }
        let scale = self.scale;
        with_gfx(|gfx| {
            let mut bmp = mdshared_text::Bitmap::new(1, 1);
            let mut p = Painter::new(&mut bmp, gfx, scale);
            bar.hit(&mut p, r, x, y)
        })
    }

    pub fn pointer_move(&mut self, x: f32, y: f32, now: Instant) -> ComposerAction {
        if !self.editor.menu_open() && self.history.is_open() {
            let row = self.history.hit(x, y);
            if self.history.hover != row {
                self.history.hover = row;
                return ComposerAction::Redraw;
            }
            if self.history.bounds.contains(x, y) {
                return ComposerAction::Taken;
            }
        }
        let file = (!self.editor.menu_open()).then(|| self.files.hit(x, y)).flatten();
        if self.files.hover != file {
            self.files.hover = file;
            return ComposerAction::Redraw;
        }
        if !self.editor.menu_open() && self.files.bounds.contains(x, y) {
            return ComposerAction::Taken;
        }
        if let Some(picker) = &mut self.picker {
            let scale = self.scale;
            if let Some(root) = picker.cascade.menu_mut(0)
                && root.has_filter()
            {
                let rect = root.filter_rect();
                if let Some(ff) = root.filter_field_mut() {
                    let area = ff.input_area(rect, scale);
                    let o = with_gfx(|gfx| picker.filter_input.pointer_move(ff.field_mut(), gfx, area, (x, y), now));
                    if o.taken() {
                        return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
                    }
                }
            }
            // The cascade clears hover on exit. Keep the last selected session
            // for Enter, including when the pointer travels to the tab strip.
            let selected = picker.cascade.menu(0).and_then(|menu| menu.hover);
            let changed = picker.cascade.pointer(x, y, now);
            if picker.cascade.menu(0).is_some_and(|menu| menu.hover.is_some()) || picker.cascade.menu(1).is_some() {
                picker.touched = true;
            }
            if picker.kind == PickerKind::Sessions
                && let Some(index) = selected
                && picker.cascade.menu(0).is_some_and(|menu| menu.hover.is_none())
            {
                picker.cascade.highlight(0, index);
            }
            return if changed { ComposerAction::Redraw } else { ComposerAction::Taken };
        }
        if self.slash.is_open() {
            let so = self.slash.pointer_move(x, y);
            if !matches!(so, SlashOutcome::Unused) {
                return if matches!(so, SlashOutcome::Redraw) { ComposerAction::Redraw } else { ComposerAction::Taken };
            }
        }
        if let Some(area) = self.area {
            let o = with_gfx(|gfx| self.editor.pointer_move(gfx, area, (x, y), now));
            if o.taken() {
                return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
            }
        }
        let prev_hover = self.hover;
        let prev_notice = self.notice_hover;
        self.hover = self.hit_toolbar(x, y);
        self.notice_hover = self.hit_notice(x, y);
        if self.hover != prev_hover || self.notice_hover != prev_notice {
            ComposerAction::Redraw
        } else if self.layout.box_frame.contains(x, y) {
            ComposerAction::Taken
        } else {
            ComposerAction::Unused
        }
    }

    pub fn pointer_press(
        &mut self,
        at: (f32, f32),
        button: Button,
        mods: Mods,
        now: Instant,
        status: &Status,
    ) -> ComposerAction {
        if self.hidden {
            return ComposerAction::Taken;
        }
        let (x, y) = at;
        if self.history.is_open() && !self.editor.menu_open() {
            if self.history.bounds.contains(x, y) {
                if button == Button::Left {
                    self.history.pressed = self.history.hit(x, y);
                    if let Some(row) = self.history.pressed {
                        self.history.selected = row;
                    }
                    return ComposerAction::Redraw;
                }
                return ComposerAction::Taken;
            }
            self.history.close();
            if !self.layout.box_frame.contains(x, y) {
                return ComposerAction::Redraw;
            }
        }
        if self.files.is_open() && !self.editor.menu_open() {
            if self.files.bounds.contains(x, y) {
                if button == Button::Left {
                    self.files.pressed = self.files.hit(x, y);
                }
                return ComposerAction::Taken;
            }
            self.files.close();
            if !self.layout.box_frame.contains(x, y) {
                return ComposerAction::Redraw;
            }
        }
        if self.picker.is_some() {
            return self.picker_press(x, y, button, mods, now, status);
        }
        if self.slash.is_open() {
            if self.slash.contains(x, y) {
                let was_toolbar = self.slash.is_toolbar();
                let so = self.slash.pointer_press(x, y, button);
                return self.apply_slash_outcome(so, status, 0, was_toolbar);
            }
            if button == Button::Left && self.hit_toolbar(x, y) == Some(ToolbarHit::Commands) {
                self.slash.close();
                return ComposerAction::Redraw;
            }
            self.slash.close();
            if !self.layout.box_frame.contains(x, y) {
                return ComposerAction::Redraw;
            }
        }
        if let Some(area) = self.area {
            if self.editor.menu_open() {
                let o = match button {
                    Button::Left => self.edit(|editor| with_gfx(|gfx| editor.press(gfx, area, (x, y), mods, now))),
                    Button::Right => {
                        self.sync_context_menu(status);
                        with_gfx(|gfx| self.editor.secondary_press(gfx, area, (x, y)))
                    }
                    _ => {
                        self.editor.close_menu();
                        Outcome::Redraw
                    }
                };
                return self.map_editor_outcome(o);
            }
            if button == Button::Left && self.hit_toolbar(x, y) == Some(ToolbarHit::NextPrompt) {
                self.pressed = Some((ToolbarHit::NextPrompt, None));
                return ComposerAction::Redraw;
            }
            if self.layout.editor.contains(x, y) {
                // Clamp a press in the editor's padding into the text area so edge clicks place the caret.
                let clamped = (
                    x.clamp(area.rect.x, (area.rect.right() - 0.5).max(area.rect.x)),
                    y.clamp(area.rect.y, (area.rect.bottom() - 0.5).max(area.rect.y)),
                );
                let o = match button {
                    Button::Left => self.edit(|editor| with_gfx(|gfx| editor.press(gfx, area, clamped, mods, now))),
                    Button::Right => {
                        self.sync_context_menu(status);
                        with_gfx(|gfx| self.editor.secondary_press(gfx, area, clamped))
                    }
                    _ => Outcome::Unused,
                };
                return self.map_editor_outcome(o);
            }
        }
        if button == Button::Left {
            if let Some(hit) = self.hit_notice(x, y) {
                self.notice_pressed = Some(hit);
                return ComposerAction::Redraw;
            }
            if let Some(hit) = self.hit_toolbar(x, y) {
                match hit {
                    ToolbarHit::Model => return self.open_model_picker(status),
                    ToolbarHit::Effort => {
                        self.open_picker(PickerKind::Effort, status);
                        return ComposerAction::Redraw;
                    }
                    ToolbarHit::Mode => {
                        self.slash.close();
                        self.editor.close_menu();
                        self.picker = None;
                        return ComposerAction::OpenModeMenu(self.mode_menu_anchor());
                    }
                    ToolbarHit::Overflow => {
                        self.open_picker(PickerKind::Overflow, status);
                        return ComposerAction::Redraw;
                    }
                    ToolbarHit::Agent => {
                        self.open_picker(PickerKind::Agent, status);
                        return ComposerAction::Redraw;
                    }
                    ToolbarHit::Commands => {
                        self.editor.close_menu();
                        self.slash.toggle();
                        return ComposerAction::Redraw;
                    }
                    _ => {
                        self.pressed = Some((hit, (hit == ToolbarHit::Send).then(|| self.prompt())));
                        return ComposerAction::Redraw;
                    }
                }
            }
        }
        if self.layout.box_frame.contains(x, y) { ComposerAction::Taken } else { ComposerAction::Unused }
    }

    fn picker_press(
        &mut self,
        x: f32,
        y: f32,
        button: Button,
        mods: Mods,
        now: Instant,
        status: &Status,
    ) -> ComposerAction {
        let Some(picker) = &mut self.picker else { return ComposerAction::Unused };
        let scale = self.scale;
        if let Some(root) = picker.cascade.menu_mut(0)
            && root.has_filter()
        {
            let rect = root.filter_rect();
            let menu_open = picker.filter_input.menu_open();
            if menu_open || rect.contains(x, y) {
                if !menu_open && button == Button::Left {
                    let hit = root.filter_field_mut().map(|ff| ff.press(rect, x, y));
                    match hit {
                        Some(FramedHit::Clear) => {
                            picker.clear_held = true;
                            picker.touched = true;
                            root.hover = None;
                            return ComposerAction::Redraw;
                        }
                        Some(FramedHit::Text) => {
                            picker.touched = true;
                            root.hover = None;
                            if let Some(ff) = root.filter_field_mut() {
                                let area = ff.input_area(rect, scale);
                                let o = with_gfx(|gfx| {
                                    picker.filter_input.press(ff.field_mut(), gfx, area, (x, y), mods, now)
                                });
                                return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
                            }
                        }
                        Some(FramedHit::Outside) | None => {}
                    }
                } else if button == Button::Right {
                    root.hover = None;
                    if let Some(ff) = root.filter_field_mut() {
                        let area = ff.input_area(rect, scale);
                        let o =
                            with_gfx(|gfx| picker.filter_input.secondary_press(ff.field_mut(), gfx, area, (x, y), now));
                        return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
                    }
                } else if menu_open && let Some(ff) = root.filter_field_mut() {
                    let area = ff.input_area(rect, scale);
                    let o = match button {
                        Button::Left => {
                            with_gfx(|gfx| picker.filter_input.press(ff.field_mut(), gfx, area, (x, y), mods, now))
                        }
                        _ => picker.filter_input.other_press((x, y)),
                    };
                    return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
                }
            }
        }
        if button != Button::Left {
            self.picker = None;
            return ComposerAction::Redraw;
        }
        let outcome = picker.cascade.click(x, y);
        if matches!(outcome, CascadeOutcome::Changed) {
            picker.touched = true;
        }
        self.apply_cascade_outcome(outcome, status)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pointer_release(
        &mut self,
        x: f32,
        y: f32,
        button: Button,
        now: Instant,
        status: &Status,
        outgoing_count: usize,
        model: &crate::view::model::Model,
    ) -> ComposerAction {
        if let Some(row) = self.history.pressed.take()
            && !self.editor.menu_open()
        {
            if button == Button::Left && self.history.hit(x, y) == Some(row) {
                let items = self.history.items(model);
                if let Some(prompt) = items.get(row) {
                    self.choose_history(model, prompt);
                }
            }
            return ComposerAction::Redraw;
        }
        if let Some(row) = self.files.pressed.take()
            && !self.editor.menu_open()
        {
            if button == Button::Left && self.files.hit(x, y) == Some(row) {
                return self.choose_file(row);
            }
            return ComposerAction::Redraw;
        }
        if let Some(picker) = &mut self.picker {
            let scale = self.scale;
            if let Some(root) = picker.cascade.menu_mut(0)
                && root.has_filter()
            {
                let rect = root.filter_rect();
                if picker.clear_held {
                    picker.clear_held = false;
                    if let Some(ff) = root.filter_field_mut()
                        && ff.release(rect, x, y)
                    {
                        root.hover = None;
                    }
                    return ComposerAction::Redraw;
                }
                if let Some(ff) = root.filter_field_mut() {
                    let area = ff.input_area(rect, scale);
                    let o = with_gfx(|gfx| picker.filter_input.release(ff.field_mut(), gfx, area, (x, y), now));
                    if o.taken() {
                        return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
                    }
                }
            }
            return ComposerAction::Taken;
        }
        if self.slash.is_open() {
            let was_toolbar = self.slash.is_toolbar();
            let so = self.slash.pointer_release(
                x,
                y,
                button,
                self.editor.text(),
                status,
                self.native,
                &self.native_prefs.pins,
            );
            if !matches!(so, SlashOutcome::Unused) {
                return self.apply_slash_outcome(so, status, outgoing_count, was_toolbar);
            }
        }
        if let Some(area) = self.area {
            let o = self.edit(|editor| with_gfx(|gfx| editor.release(gfx, area, (x, y), now)));
            if o.taken() {
                return self.map_editor_outcome(o);
            }
        }
        if button != Button::Left {
            return ComposerAction::Unused;
        }
        if let Some(pressed) = self.notice_pressed.take() {
            if self.hit_notice(x, y) == Some(pressed) {
                return match pressed {
                    InfoHit::Action(ACT_RETRY_HISTORY) => ComposerAction::RetryHistory,
                    InfoHit::Action(ACT_REVIEW_WORK) => ComposerAction::ReviewWork,
                    InfoHit::Action(ACT_NEW_CHAT) => ComposerAction::NewSession,
                    InfoHit::Action(ACT_START_SERVER) => ComposerAction::StartServer,
                    InfoHit::Action(ACT_OPEN_TERMINAL) => ComposerAction::OpenTerminal,
                    InfoHit::Action(ACT_REDO) => ComposerAction::Redo,
                    InfoHit::Action(id) if self.native && id >= NATIVE => ComposerAction::NativeAction(id - NATIVE),
                    _ => ComposerAction::Redraw,
                };
            }
            return ComposerAction::Redraw;
        }
        if let Some((pressed, draft)) = self.pressed.take() {
            if self.hit_toolbar(x, y) == Some(pressed) {
                return match pressed {
                    ToolbarHit::OpenPaste(at) | ToolbarHit::Unpaste(at) | ToolbarHit::RemovePaste(at) => {
                        self.activate_card(at, pressed)
                    }
                    ToolbarHit::MorePastes => self.next_card_page(),
                    ToolbarHit::RemovePicture(i) => self.remove_picture(i),
                    ToolbarHit::RemoveFile(i) => self.remove_file(i),
                    ToolbarHit::Attach => {
                        self.open_picker(PickerKind::Attach, status);
                        ComposerAction::Redraw
                    }
                    ToolbarHit::Send if draft.as_ref() == Some(&self.prompt()) => self.try_send(status, outgoing_count),
                    ToolbarHit::Send => ComposerAction::Redraw,
                    ToolbarHit::Stop => {
                        if status.run == RunState::Running
                            || self.native && status.panels.children.iter().any(|c| c.state.active())
                        {
                            ComposerAction::Stop
                        } else {
                            ComposerAction::Redraw
                        }
                    }
                    ToolbarHit::Compact => ComposerAction::Compact { raw: None, cleanup: DraftCleanup::Keep },
                    ToolbarHit::Handover => ComposerAction::Handover,
                    ToolbarHit::Clear => ComposerAction::Clear { from_editor: false },
                    ToolbarHit::Context => ComposerAction::OpenContext,
                    ToolbarHit::Details => ComposerAction::ToggleDetails,
                    ToolbarHit::Own(i) => self
                        .native_prefs
                        .own_commands
                        .get(i)
                        .filter(|s| !s.is_empty())
                        .cloned()
                        .map_or(ComposerAction::Redraw, ComposerAction::RunOwn),
                    ToolbarHit::Terminal => ComposerAction::OpenTerminal,
                    ToolbarHit::NextPrompt => {
                        if let Some(next) = self.visible_next_prompt(status).map(str::to_owned) {
                            self.accept_next_prompt(&next)
                        } else {
                            ComposerAction::Redraw
                        }
                    }
                    ToolbarHit::Model
                    | ToolbarHit::Effort
                    | ToolbarHit::Mode
                    | ToolbarHit::Overflow
                    | ToolbarHit::Agent
                    | ToolbarHit::Commands => ComposerAction::Redraw,
                };
            }
            return ComposerAction::Redraw;
        }
        ComposerAction::Unused
    }

    #[allow(clippy::too_many_arguments)]
    pub fn wheel(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        status: &Status,
        model: &crate::view::model::Model,
    ) -> ComposerAction {
        if !self.editor.menu_open() && self.history.is_open() && self.history.bounds.contains(x, y) {
            if dy != 0.0 {
                let count = self.history.items(model).len();
                self.history.step(count, dy < 0.0);
            }
            return ComposerAction::Redraw;
        }
        if !self.editor.menu_open() && self.files.bounds.contains(x, y) {
            if dy != 0. {
                self.files.step(dy < 0.);
            }
            return ComposerAction::Redraw;
        }
        if !self.editor.menu_open() && self.slash.is_open() && self.slash.contains(x, y) {
            let was_toolbar = self.slash.is_toolbar();
            let so = self.slash.wheel((x, y), dy, self.editor.text(), status, self.native, &self.native_prefs.pins);
            return self.apply_slash_outcome(so, status, 0, was_toolbar);
        }
        if let Some(picker) = &mut self.picker {
            if picker.filter_input.menu_open() {
                picker.touched = true;
                let o = picker.filter_input.wheel((x, y), dy);
                return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
            }
            // The event's `dy` is positive upwards; the cascade's is positive towards the end.
            let moved = picker.cascade.wheel(x, y, -dy);
            if moved || dy != 0.0 {
                picker.touched = true;
            }
            return if moved { ComposerAction::Redraw } else { ComposerAction::Taken };
        }
        if let Some(area) = self.area {
            let o = with_gfx(|gfx| self.editor.wheel(gfx, area, (x, y), (dx, dy)));
            if o.taken() {
                return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
            }
        }
        ComposerAction::Unused
    }

    #[allow(clippy::too_many_arguments)]
    pub fn key(
        &mut self,
        name: Option<&KeyName>,
        mods: Mods,
        text: Option<&str>,
        repeat: bool,
        status: &Status,
        outgoing_count: usize,
        model: &crate::view::model::Model,
    ) -> ComposerAction {
        if self.hidden {
            return ComposerAction::Taken;
        }
        if self.picker.is_some() {
            return self.picker_key(name, mods, text, repeat, status);
        }
        let Some(name) = name else {
            return match text.filter(|t| !t.is_empty()) {
                Some(t) => self.text_input(t),
                None => ComposerAction::Unused,
            };
        };
        if !self.editor.menu_open() {
            // Let the pane handle conversation find shortcut.
            if crate::termkeys::is_find(name, mods) {
                return ComposerAction::Unused;
            }
            // While composing IME preedit, Enter and Escape belong to IME (handled by TextArea).
            if self.editor.preedit().is_none() {
                if self.history_key(model, name, mods, text) {
                    return ComposerAction::Redraw;
                }
                if self.files.is_open() && mods.none() {
                    match name {
                        KeyName::Escape => {
                            self.files.close();
                            return ComposerAction::Redraw;
                        }
                        KeyName::Up | KeyName::Down => {
                            self.files.step(*name == KeyName::Down);
                            return ComposerAction::Redraw;
                        }
                        KeyName::Enter if self.files.loading() => return ComposerAction::Taken,
                        KeyName::Tab | KeyName::Enter if self.files.path(self.files.selected).is_some() => {
                            return if repeat { ComposerAction::Taken } else { self.choose_file(self.files.selected) };
                        }
                        KeyName::Tab => {
                            self.files.close();
                            return ComposerAction::Redraw;
                        }
                        _ => {}
                    }
                }
                if self.slash.is_open() {
                    let was_toolbar = self.slash.is_toolbar();
                    let so = self.slash.key(
                        name,
                        mods,
                        repeat,
                        self.editor.text(),
                        status,
                        self.native,
                        &self.native_prefs.pins,
                    );
                    if !matches!(so, SlashOutcome::Unused) {
                        return self.apply_slash_outcome(so, status, outgoing_count, was_toolbar);
                    }
                }
                if !self.slash.is_open() && !self.files.is_open() && self.recall_key(model, name, mods) {
                    return ComposerAction::Redraw;
                }
                // Holding Ctrl+Z stops at the recalled prompt, whose own steps Ctrl+Y still has.
                if !repeat && self.undo_recall_key(name, mods) {
                    self.sync_completions();
                    return ComposerAction::Redraw;
                }
                if *name == KeyName::Tab
                    && mods.none()
                    && !self.slash.is_open()
                    && !self.files.is_open()
                    && !self.history.is_open()
                    && let Some(next) = self.visible_next_prompt(status).map(str::to_owned)
                {
                    return if repeat { ComposerAction::Taken } else { self.accept_next_prompt(&next) };
                }
                match name {
                    KeyName::Enter if !mods.shift && !mods.ctrl && !mods.alt => {
                        return if repeat { ComposerAction::Taken } else { self.try_send(status, outgoing_count) };
                    }
                    KeyName::Enter if mods.shift && !mods.ctrl && !mods.alt => {
                        if self.native {
                            let (caret, anchor) = self.editor.caret();
                            if let Some(action) =
                                crate::view::chat::editor::list_continuation(self.editor.text(), caret, caret == anchor)
                            {
                                return match action {
                                    crate::view::chat::editor::ListContinuation::End(range) => {
                                        let start = range.start;
                                        self.edit_from(start, |editor| {
                                            if editor.replace_range(range, "") {
                                                Outcome::Edited
                                            } else {
                                                Outcome::Redraw
                                            }
                                        });
                                        self.inserted()
                                    }
                                    crate::view::chat::editor::ListContinuation::Continue(text) => {
                                        self.insert_text(&text, false)
                                    }
                                };
                            }
                        }
                        return self.insert_text("\n", false);
                    }
                    KeyName::Char('c' | 'C') if mods.ctrl && !mods.alt => {
                        if self.editor.has_selection() {
                            return ComposerAction::Copy(self.selected());
                        }
                        // No selection in composer: let pane copy conversation selection if any.
                        return ComposerAction::Unused;
                    }
                    KeyName::Char('x' | 'X') if mods.ctrl && !mods.alt => {
                        if self.editor.has_selection() {
                            return ComposerAction::Cut(self.selected());
                        }
                        return ComposerAction::Taken;
                    }
                    KeyName::Char('v' | 'V') if mods.ctrl && !mods.alt => {
                        return self.paste_clipboard(mods.shift);
                    }
                    _ => {}
                }
                if !mods.ctrl
                    && !mods.alt
                    && let Some(typed) = text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
                    && self.would_exceed_draft_limit(typed.len())
                {
                    self.limit_notice = Some(DRAFT_LIMIT_MSG.into());
                    return ComposerAction::Redraw;
                }
            }
        }
        if *name == KeyName::F(10) && mods.shift && !mods.ctrl && !mods.alt {
            self.sync_context_menu(status);
        }
        let area = self.editor_area_or_default();
        let o = self.edit(|editor| with_gfx(|gfx| editor.key_with_repeat(gfx, area, name, mods, text, repeat)));
        if matches!(o, Outcome::Edited)
            && text.is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control))
            && (!mods.ctrl || mods.alt)
        {
            return self.inserted();
        }
        self.map_editor_outcome(o)
    }

    pub fn menu_key(&mut self, status: &Status) -> ComposerAction {
        if self.hidden {
            return ComposerAction::Taken;
        }
        let shift = Mods { shift: true, ..Mods::default() };
        if self.picker.is_some() {
            return self.picker_key(Some(&KeyName::F(10)), shift, None, false, status);
        }
        self.sync_context_menu(status);
        let area = self.editor_area_or_default();
        let o =
            self.edit(|editor| with_gfx(|gfx| editor.key_with_repeat(gfx, area, &KeyName::F(10), shift, None, false)));
        self.map_editor_outcome(o)
    }

    fn picker_key(
        &mut self,
        name: Option<&KeyName>,
        mods: Mods,
        text: Option<&str>,
        repeat: bool,
        status: &Status,
    ) -> ComposerAction {
        if repeat && name == Some(&KeyName::Enter) {
            return ComposerAction::Taken;
        }
        let Some(picker) = &mut self.picker else { return ComposerAction::Unused };
        let Some(name) = name else {
            return match text.filter(|t| !t.is_empty()) {
                Some(t) => self.text_input(t),
                None => ComposerAction::Taken,
            };
        };
        let scale = self.scale;
        if let Some(root) = picker.cascade.menu_mut(0)
            && root.has_filter()
        {
            let rect = root.filter_rect();
            let menu_open = picker.filter_input.menu_open();
            let shift_f10 = *name == KeyName::F(10) && mods.shift && !mods.ctrl && !mods.alt;
            if (menu_open || (shift_f10 && root.filter_focused()))
                && let Some(ff) = root.filter_field_mut()
            {
                let area = ff.input_area(rect, scale);
                let o = with_gfx(|gfx| picker.filter_input.key(ff.field_mut(), gfx, area, name, mods, text));
                if o.taken() {
                    return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
                }
            }
        }
        let outcome = picker.cascade.key_typed(name, mods, text, repeat);
        if matches!(outcome, CascadeOutcome::Changed) {
            picker.touched = true;
        }
        self.apply_cascade_outcome(outcome, status)
    }

    fn apply_cascade_outcome(&mut self, outcome: CascadeOutcome<PickerChoice>, status: &Status) -> ComposerAction {
        match outcome {
            CascadeOutcome::Chosen(PickerChoice::Session(Some(id))) => {
                self.session_request = self.session_request.wrapping_add(1);
                if let Some(picker) = &mut self.picker {
                    picker.checking = Some(self.session_request);
                }
                ComposerAction::CheckSession(self.session_request, id)
            }
            CascadeOutcome::Chosen(choice) => {
                self.picker = None;
                match choice {
                    PickerChoice::Session(_) => ComposerAction::NewSession,
                    PickerChoice::Model(model) => ComposerAction::PickModel(model),
                    PickerChoice::Workflows(on) => ComposerAction::Workflows(on),
                    PickerChoice::Overflow(item) => match item {
                        OverflowItem::Model => self.open_model_picker(status),
                        OverflowItem::Effort => {
                            self.open_picker(PickerKind::Effort, status);
                            ComposerAction::Redraw
                        }
                        OverflowItem::Context => ComposerAction::OpenContext,
                        OverflowItem::Mode => ComposerAction::OpenModeMenu(self.mode_menu_anchor()),
                        OverflowItem::Handover => ComposerAction::Handover,
                        OverflowItem::Compact => ComposerAction::Compact { raw: None, cleanup: DraftCleanup::Keep },
                        OverflowItem::Clear => ComposerAction::Clear { from_editor: false },
                        OverflowItem::Commands => {
                            self.slash.toggle();
                            ComposerAction::Redraw
                        }
                        OverflowItem::Own(_, line) => ComposerAction::RunOwn(line),
                    },
                    PickerChoice::Agent(agent) => ComposerAction::PickAgent(agent),
                    PickerChoice::Files => ComposerAction::ChoosePictures,
                    PickerChoice::Picture => self.paste_picture(true),
                    PickerChoice::Empty => ComposerAction::Redraw,
                }
            }
            CascadeOutcome::Close | CascadeOutcome::Outside => {
                self.picker = None;
                ComposerAction::Redraw
            }
            CascadeOutcome::Changed => ComposerAction::Redraw,
            CascadeOutcome::Nothing | CascadeOutcome::Ignored => ComposerAction::Taken,
        }
    }

    pub fn text_input(&mut self, text: &str) -> ComposerAction {
        if self.hidden {
            return ComposerAction::Taken;
        }
        if self.history_text(text) {
            return ComposerAction::Redraw;
        }
        if let Some(picker) = &mut self.picker {
            if let Some(root) = picker.cascade.menu_mut(0)
                && root.has_filter()
                && let Some(ff) = root.filter_field_mut()
            {
                picker.has_preedit = false;
                let o = picker.filter_input.text(ff.field_mut(), text);
                if o == FieldOutcome::Edited {
                    picker.touched = true;
                    root.hover = None;
                }
                return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
            }
            return ComposerAction::Taken;
        }
        if !text.is_empty() && self.would_exceed_draft_limit(text.len()) {
            self.limit_notice = Some(DRAFT_LIMIT_MSG.into());
            return ComposerAction::Redraw;
        }
        self.limit_notice = None;
        let o = self.edit(|editor| editor.text_input(text));
        if matches!(o, Outcome::Edited) {
            return self.inserted();
        }
        self.map_editor_outcome(o)
    }

    #[cfg(test)]
    pub fn preedit_input(&mut self, preedit: Option<Preedit>) -> ComposerAction {
        if self.hidden {
            return ComposerAction::Taken;
        }
        if let Some(picker) = &mut self.picker {
            if let Some(root) = picker.cascade.menu_mut(0)
                && root.has_filter()
                && let Some(ff) = root.filter_field_mut()
            {
                picker.has_preedit = preedit.is_some();
                if picker.has_preedit {
                    picker.touched = true;
                }
                let o = picker.filter_input.preedit(ff.field_mut(), preedit);
                return if o.redraw() { ComposerAction::Redraw } else { ComposerAction::Taken };
            }
            picker.has_preedit = false;
            return ComposerAction::Taken;
        }
        let o = self.editor.preedit_input(preedit);
        self.map_editor_outcome(o)
    }

    fn map_editor_outcome(&mut self, outcome: Outcome) -> ComposerAction {
        if self.editor.menu_open() {
            self.files.close();
        }
        match outcome {
            Outcome::AppMenu(MENU_COPY) => {
                if self.editor.has_selection() {
                    ComposerAction::Copy(self.selected())
                } else {
                    ComposerAction::Redraw
                }
            }
            Outcome::AppMenu(MENU_CUT) => {
                if self.editor.has_selection() {
                    ComposerAction::Cut(self.selected())
                } else {
                    ComposerAction::Redraw
                }
            }
            Outcome::AppMenu(MENU_PASTE) => self.paste_clipboard(false),
            Outcome::AppMenu(MENU_PASTE_PLAIN) => self.paste_clipboard(true),
            Outcome::AppMenu(id @ (MENU_UNDO | MENU_REDO)) => {
                self.undo_recall(id == MENU_UNDO);
                self.sync_completions();
                ComposerAction::Redraw
            }
            Outcome::AppMenu(MENU_GOAL) => ComposerAction::OpenGoal { text: None, from_editor: false },
            Outcome::Edited => {
                self.limit_notice = None;
                self.sync_completions();
                ComposerAction::Redraw
            }
            Outcome::Redraw if self.files.is_open() => {
                self.files.sync(&self.editor, self.wake.clone());
                ComposerAction::Redraw
            }
            Outcome::Redraw | Outcome::Focus | Outcome::Find | Outcome::AppMenu(_) => ComposerAction::Redraw,
            Outcome::Taken => ComposerAction::Taken,
            Outcome::Unused => ComposerAction::Unused,
            _ => ComposerAction::Redraw,
        }
    }

    /// Pastes text into the box; used both for clipboard paste and in tests.
    pub fn paste_text(&mut self, plain: String, html: Option<String>, as_plain: bool) -> ComposerAction {
        self.paste_from(Ok(Some(plain)), || html, as_plain)
    }

    fn paste_from(
        &mut self,
        result: Result<Option<String>, &'static str>,
        html: impl FnOnce() -> Option<String>,
        as_plain: bool,
    ) -> ComposerAction {
        let plain = match result {
            Ok(Some(plain)) => plain,
            Ok(None) => return ComposerAction::Redraw,
            Err(message) => {
                self.set_notice(message);
                return ComposerAction::Redraw;
            }
        };
        if self.hidden || plain.is_empty() {
            return ComposerAction::Unused;
        }
        let draft = self.editor.text();
        let command = pasted::command(draft)
            || (draft[..self.editor.selection().start].trim().is_empty() && pasted::command(&plain));
        let text = if as_plain || command { plain } else { crate::view::chat::rich_paste(plain, html) };
        self.insert_text(&text, !command && pasted::long(&text))
    }

    fn inserted(&mut self) -> ComposerAction {
        self.limit_notice = None;
        self.sync_completions();
        ComposerAction::Inserted
    }

    fn sync_completions(&mut self) {
        self.slash.sync_from_draft(self.editor.text());
        if self.slash.is_open() {
            self.files.close();
        } else if self.native {
            self.files.sync(&self.editor, self.wake.clone());
        }
    }

    fn paste_clipboard(&mut self, as_plain: bool) -> ComposerAction {
        if !as_plain && crate::view::attach::picture_first() {
            return self.paste_picture(true);
        }
        let text = crate::view::chat::clipboard_plain();
        if !as_plain && matches!(text, Ok(None)) {
            return self.paste_picture(false);
        }
        self.paste_from(text, platform::clipboard_html, as_plain)
    }

    fn apply_slash_outcome(
        &mut self,
        outcome: SlashOutcome,
        status: &Status,
        outgoing_count: usize,
        was_toolbar: bool,
    ) -> ComposerAction {
        match outcome {
            SlashOutcome::Unused => ComposerAction::Unused,
            SlashOutcome::Taken => ComposerAction::Taken,
            SlashOutcome::Redraw => ComposerAction::Redraw,
            SlashOutcome::Fill(filled) => {
                self.limit_notice = None;
                self.cards = Cards::default();
                self.editor.set_text(&filled);
                let end = self.editor.text().len();
                self.editor.set_caret(end);
                ComposerAction::Redraw
            }
            SlashOutcome::Dispatch(dispatch) => {
                self.apply_slash_dispatch(dispatch, status, outgoing_count, !was_toolbar)
            }
            SlashOutcome::TogglePin(name) => ComposerAction::TogglePin(name),
        }
    }

    /// Clears only the editor text and paste cards, keeping any attached pictures and files (for
    /// native local commands like `/model sonnet` or `/effort high` run with attachments present).
    pub(super) fn clear_command_text_keep_attachments(&mut self) {
        self.limit_notice = None;
        self.slash.close();
        self.files.close();
        self.recall.end();
        self.editor.set_text("");
        self.cards = Cards::default();
    }

    /// Restores a local command line after staging or dispatch failed, without touching any
    /// attached files or pictures or overwriting text the user already typed.
    pub(super) fn put_back_command_text(&mut self, raw: &str) {
        if self.editor.text().is_empty() && !raw.is_empty() {
            self.editor.set_text(raw);
            let end = self.editor.text().len();
            self.editor.set_caret(end);
            self.cards.invalidate();
        }
    }

    /// Clears only the command text from the editor after the host accepted a host-handled command
    /// (such as `/goal ...` or `/clear`), preserving attached files, pictures, and any unrelated
    /// draft text.
    pub(super) fn clear_editor_command_text(&mut self, name: &str) {
        self.clear_if_slash_command(name);
    }

    /// Clears the draft only when the box holds a single `/<token>` (no arguments or extra text),
    /// ensuring built-in actions opened from the `/ …` button never discard an existing draft.
    fn clear_if_slash_token(&mut self, token: &str) {
        let matches = if self.native {
            self.editor.text().trim_end().eq_ignore_ascii_case(token)
        } else {
            self.editor.text().eq_ignore_ascii_case(token)
        };
        if matches {
            if self.native {
                self.clear_command_text_keep_attachments();
            } else {
                self.clear_draft();
            }
        } else {
            self.slash.close();
        }
    }

    fn take_model_command(&mut self, name: &str) {
        self.model_command = self.editor.text().to_owned();
        self.clear_if_slash_command(name);
    }

    pub(super) fn model_command_taken(&mut self) {
        self.model_command.clear();
    }

    /// The pick was not taken: its command line comes back into an empty box.
    pub(super) fn model_command_refused(&mut self, why: &str) {
        let raw = std::mem::take(&mut self.model_command);
        self.put_back_command_text(&raw);
        self.set_notice(why);
    }

    fn clear_if_slash_command(&mut self, name: &str) {
        let trimmed = self.editor.text().trim_end();
        let matches = trimmed
            .strip_prefix('/')
            .and_then(|s| s.split_whitespace().next())
            .is_some_and(|w| w.eq_ignore_ascii_case(name));
        if matches {
            if self.native {
                self.clear_command_text_keep_attachments();
            } else {
                self.clear_draft();
            }
        } else {
            self.slash.close();
        }
    }

    /// Single validation gate for prompt-sending submissions (plain prompts, custom commands,
    /// skills, and configured shortcuts): link readiness, 1 MiB limit, and unresolved queue cap.
    /// Returns `Some(action)` when the submission is refused, or `None` when permitted.
    fn check_send_gate(&mut self, status: &Status, outgoing_count: usize, bytes: usize) -> Option<ComposerAction> {
        if !matches!(status.link, LinkState::Ready { .. }) {
            return Some(ComposerAction::Taken);
        }
        if bytes > MAX_DRAFT_BYTES {
            self.limit_notice = Some(SEND_SIZE_LIMIT_MSG.into());
            return Some(ComposerAction::Redraw);
        }
        if outgoing_count >= MAX_OUTGOING_UNSENT {
            self.limit_notice = Some(OUTGOING_LIMIT_MSG.into());
            return Some(ComposerAction::Redraw);
        }
        self.limit_notice = None;
        None
    }

    /// Runs a configured shortcut line through the exact same slash grammar and send gate as
    /// Enter, while keeping any unrelated editor draft and attachments untouched.
    pub(super) fn dispatch_external_line(
        &mut self,
        line: &str,
        status: &Status,
        outgoing_count: usize,
    ) -> ComposerAction {
        self.slash.close();
        match super::slash::resolve_line_for(line, status, self.native) {
            SlashResolution::Dispatch(dispatch) => self.dispatch_slash_inner(dispatch, status, outgoing_count, false),
            SlashResolution::Invalid(msg) => {
                self.set_notice(msg);
                ComposerAction::Redraw
            }
            SlashResolution::NotCommand => {
                if let Some(act) = self.check_send_gate(status, outgoing_count, line.len()) {
                    return act;
                }
                ComposerAction::Send {
                    prompt: PromptText { full: line.to_owned(), ..Default::default() },
                    cleanup: DraftCleanup::Keep,
                }
            }
        }
    }

    fn apply_slash_dispatch(
        &mut self,
        dispatch: SlashDispatch,
        status: &Status,
        outgoing_count: usize,
        from_editor: bool,
    ) -> ComposerAction {
        if !self.native
            && from_editor
            && !self.pictures.is_empty()
            && (matches!(dispatch, SlashDispatch::ServerCommand { .. }) || self.text().trim().starts_with('/'))
        {
            self.slash.close();
            self.set_notice("Remove attachments before running a slash command.");
            return ComposerAction::Redraw;
        }
        self.dispatch_slash_inner(dispatch, status, outgoing_count, from_editor)
    }

    /// The `/command` line in the box and its argument, with the text of pasted cards (one glyph
    /// each in the editor) and without the attached files' paths.
    fn command_line(&self) -> (String, String) {
        let line = self.cards.expand_line(self.editor.text());
        let line = line.trim_end();
        let args = line.find(char::is_whitespace).map_or("", |at| line[at..].trim());
        (line.to_owned(), args.to_owned())
    }

    fn dispatch_slash_inner(
        &mut self,
        dispatch: SlashDispatch,
        status: &Status,
        outgoing_count: usize,
        from_editor: bool,
    ) -> ComposerAction {
        match dispatch {
            SlashDispatch::Compact => {
                if !matches!(status.link, LinkState::Ready { .. }) {
                    self.slash.close();
                    return ComposerAction::Taken;
                }
                let text = self.editor.text();
                let raw = (from_editor && text.trim_end().eq_ignore_ascii_case("/compact")).then(|| text.to_owned());
                let cleanup = if raw.is_none() {
                    DraftCleanup::Keep
                } else if self.native {
                    DraftCleanup::CommandTextOnly
                } else {
                    DraftCleanup::FullDraft
                };
                self.slash.close();
                ComposerAction::Compact { raw, cleanup }
            }
            SlashDispatch::Clear => {
                self.slash.close();
                ComposerAction::Clear { from_editor }
            }
            SlashDispatch::OpenContext => {
                if from_editor {
                    self.clear_if_slash_token("/context");
                }
                ComposerAction::OpenContext
            }
            SlashDispatch::OpenTasks => {
                if from_editor {
                    self.clear_if_slash_token("/tasks");
                }
                ComposerAction::OpenTasks
            }
            SlashDispatch::Goal(arg) => {
                self.slash.close();
                let text = arg.map(|arg| if from_editor { self.command_line().1 } else { arg });
                if text.as_deref().is_some_and(goal::too_long) {
                    self.set_notice(format!(
                        "A goal has at most {} characters. Shorten it, or send the text as a message and set a short goal.",
                        goal::MAX_CHARS
                    ));
                    return ComposerAction::Redraw;
                }
                ComposerAction::OpenGoal { text, from_editor }
            }
            SlashDispatch::Permissions(None) => {
                if from_editor {
                    self.clear_if_slash_token("/permissions");
                }
                self.slash.close();
                self.editor.close_menu();
                self.picker = None;
                ComposerAction::OpenModeMenu(self.mode_menu_anchor())
            }
            SlashDispatch::Permissions(Some(arg)) => match resolve_permissions_arg(&arg) {
                Ok(mode) => {
                    if from_editor {
                        self.clear_if_slash_command("permissions");
                    }
                    ComposerAction::PickMode(mode)
                }
                Err(msg) => {
                    self.slash.close();
                    self.set_notice(msg);
                    ComposerAction::Redraw
                }
            },
            SlashDispatch::Effort(None) => {
                if from_editor {
                    self.clear_if_slash_token("/effort");
                }
                self.open_picker(PickerKind::Effort, status);
                ComposerAction::Redraw
            }
            SlashDispatch::Effort(Some(arg)) => match resolve_effort_arg(&arg, status) {
                Ok(model) => {
                    if from_editor {
                        self.take_model_command("effort");
                    }
                    ComposerAction::PickModel(model)
                }
                Err(msg) => {
                    self.slash.close();
                    self.set_notice(msg);
                    ComposerAction::Redraw
                }
            },
            SlashDispatch::Undo => {
                if from_editor {
                    self.clear_if_slash_token("/undo");
                }
                ComposerAction::Undo
            }
            SlashDispatch::Redo => {
                if from_editor {
                    self.clear_if_slash_token("/redo");
                }
                ComposerAction::Redo
            }
            SlashDispatch::Model(None) => {
                if from_editor {
                    self.clear_if_slash_token("/model");
                }
                self.open_model_picker(status)
            }
            SlashDispatch::ModelPicked(model) => {
                if from_editor {
                    self.take_model_command("model");
                }
                ComposerAction::PickModel(model)
            }
            SlashDispatch::Model(Some(arg)) => match resolve_model_arg(&arg, status) {
                Ok(model) => {
                    if from_editor {
                        self.take_model_command("model");
                    }
                    ComposerAction::PickModel(model)
                }
                Err(ModelArgError::Ambiguous(msg)) => {
                    self.slash.close();
                    self.set_notice(msg);
                    self.open_model_picker(status)
                }
                Err(ModelArgError::NotFound(msg)) => {
                    self.slash.close();
                    self.set_notice(msg);
                    ComposerAction::Redraw
                }
            },
            SlashDispatch::OpenAgentPicker => {
                if from_editor {
                    self.clear_if_slash_token("/agent");
                }
                self.open_picker(PickerKind::Agent, status);
                ComposerAction::Redraw
            }
            SlashDispatch::OpenSessions => {
                if from_editor {
                    self.clear_if_slash_token("/sessions");
                }
                self.browse_sessions(status)
            }
            SlashDispatch::OpenTerminal => {
                if from_editor {
                    self.clear_if_slash_token("/terminal");
                }
                ComposerAction::OpenTerminal
            }
            SlashDispatch::ServerCommand { name, text, raw } => {
                self.slash.close();
                let is_native_local = self.native
                    && (name.eq_ignore_ascii_case(crate::native_chat::BTW)
                        || name.eq_ignore_ascii_case(crate::native_chat::MCP)
                        || name.eq_ignore_ascii_case("tell")
                        || name.eq_ignore_ascii_case(crate::native_chat::SUBAGENTS));
                if is_native_local {
                    if !matches!(status.link, LinkState::Ready { .. }) {
                        return ComposerAction::Taken;
                    }
                    let (raw, text) = if from_editor { self.command_line() } else { (raw, text) };
                    let cleanup = if from_editor { DraftCleanup::CommandTextOnly } else { DraftCleanup::Keep };
                    return ComposerAction::RunSlash { name, text, raw, prompt: None, cleanup };
                }
                if !from_editor {
                    if let Some(act) = self.check_send_gate(status, outgoing_count, raw.len()) {
                        return act;
                    }
                    return ComposerAction::RunSlash { name, text, raw, prompt: None, cleanup: DraftCleanup::Keep };
                }
                let prompt = self.prompt();
                if let Some(error) =
                    self.picture_issue().or_else(|| prompt.picture_error(status.model.as_ref(), &status.models))
                {
                    self.set_notice(error);
                    return ComposerAction::Redraw;
                }
                // Re-derive args from the expanded prompt so attached file paths and paste cards
                // travel into custom commands and skills even when dispatched via the slash menu.
                let (full_args, full_raw) = if self.native {
                    let trimmed = prompt.full.trim_end();
                    let args = trimmed
                        .strip_prefix('/')
                        .and_then(|rest| rest.find(char::is_whitespace).map(|i| rest[i..].trim()))
                        .unwrap_or(&text);
                    (args.to_owned(), trimmed.to_owned())
                } else {
                    (text, raw)
                };
                if let Some(act) = self.check_send_gate(status, outgoing_count, prompt.full.len()) {
                    return act;
                }
                self.end_recall();
                let attached_prompt = self.native.then_some(prompt);
                ComposerAction::RunSlash {
                    name,
                    text: full_args,
                    raw: full_raw,
                    prompt: attached_prompt,
                    cleanup: DraftCleanup::FullDraft,
                }
            }
        }
    }

    pub(super) fn try_send(&mut self, status: &Status, outgoing_count: usize) -> ComposerAction {
        if self.hidden {
            return ComposerAction::Taken;
        }
        let text = self.prompt();
        if self.native {
            // Evaluate the single native slash grammar against the editor line (before file paths
            // are appended) so local commands work with attachments, leading-space escapes pass
            // through as literal text, and malformed commands stay in the editor with a hint.
            let editor_line = self.editor.text();
            if editor_line.starts_with('/') {
                match super::slash::resolve_line_for(editor_line, status, true) {
                    SlashResolution::Dispatch(dispatch) => {
                        return self.apply_slash_dispatch(dispatch, status, outgoing_count, true);
                    }
                    SlashResolution::Invalid(msg) => {
                        self.slash.close();
                        self.set_notice(msg);
                        return ComposerAction::Redraw;
                    }
                    SlashResolution::NotCommand => {}
                }
            }
        }
        if let Some(error) = self.picture_issue().or_else(|| text.picture_error(status.model.as_ref(), &status.models))
        {
            self.set_notice(error);
            return ComposerAction::Redraw;
        }
        if !self.saved_draft().has_content() {
            return ComposerAction::Taken;
        }
        if !self.native
            && let Some(dispatch) = super::slash::resolve_line(&text, status)
        {
            if matches!(
                dispatch,
                SlashDispatch::Model(None)
                    | SlashDispatch::OpenAgentPicker
                    | SlashDispatch::OpenSessions
                    | SlashDispatch::OpenTerminal
            ) || matches!(status.link, LinkState::Ready { .. })
            {
                return self.apply_slash_dispatch(dispatch, status, outgoing_count, true);
            }
            return ComposerAction::Taken;
        }
        if let Some(act) = self.check_send_gate(status, outgoing_count, text.len()) {
            return act;
        }
        self.end_recall();
        ComposerAction::Send { prompt: text, cleanup: DraftCleanup::FullDraft }
    }

    fn editor_area_or_default(&self) -> Area {
        self.area.unwrap_or_else(|| Area::new(Rect::new(0.0, 0.0, 400.0, 60.0), Face::Ui, TEXT_SIZE, self.scale))
    }

    #[cfg(test)]
    pub(super) fn hit_rect(&self, target: ToolbarHit) -> Option<Rect> {
        self.hits.iter().rev().find_map(|(r, h)| (*h == target).then_some(*r))
    }

    #[cfg(test)]
    pub(super) fn notice_action_rect(&self, p: &mut Painter, id: u32) -> Option<Rect> {
        let bar = self.notice_bar.as_ref()?;
        if self.layout.notice.h <= 0.0 {
            return None;
        }
        bar.action_rect(p, self.layout.notice.inset(2.0), id)
    }

    #[cfg(test)]
    pub(super) fn has_model_filter(&self) -> bool {
        self.picker.as_ref().and_then(|p| p.cascade.menu(0)).is_some_and(mdshared_ui::menu::Menu::has_filter)
    }

    #[cfg(test)]
    pub(super) fn picker_row(&self, index: usize) -> (Rect, &str) {
        let menu = self.picker.as_ref().unwrap().cascade.menu(0).unwrap();
        (menu.row_rect(index), &menu.items[index].label)
    }

    /// The picker's filter field: where it is, and its input with the right-click menu.
    #[cfg(test)]
    pub(super) fn picker_filter(&self) -> (Rect, &FieldInput) {
        let picker = self.picker.as_ref().unwrap();
        (picker.cascade.menu(0).unwrap().filter_rect(), &picker.filter_input)
    }

    #[cfg(test)]
    pub(super) fn model_picker_rows(&self) -> Option<Vec<(String, bool)>> {
        let picker = self.picker.as_ref().filter(|p| p.kind == PickerKind::Model)?;
        let menu = picker.cascade.menu(0)?;
        Some(menu.items.iter().map(|i| (i.label.clone(), i.enabled)).collect())
    }

    #[cfg(test)]
    pub(super) fn picker_menu_items(&self, level: usize) -> Vec<(&str, bool)> {
        self.picker
            .as_ref()
            .and_then(|p| p.cascade.menu(level))
            .map(|menu| menu.items.iter().map(|item| (item.label.as_str(), item.checked)).collect())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn picker_query(&self) -> &str {
        self.picker.as_ref().and_then(|p| p.cascade.menu(0)).map_or("", mdshared_ui::menu::Menu::query)
    }

    #[cfg(test)]
    pub(super) fn picker_visible_count(&self) -> usize {
        self.picker.as_ref().map_or(0, |p| p.cascade.matches(0))
    }

    #[cfg(test)]
    pub(super) fn slash_open(&self) -> bool {
        self.slash.is_open()
    }

    #[cfg(test)]
    pub(super) fn slash_bounds(&self) -> Rect {
        self.slash.test_bounds()
    }

    #[cfg(test)]
    pub(super) fn slash_row_rect(&self, index: usize) -> Option<Rect> {
        self.slash.test_row_rect(index)
    }

    #[cfg(test)]
    pub(super) fn slash_star_rect(&self, index: usize) -> Option<Rect> {
        self.slash.test_star_rect(index)
    }

    #[cfg(test)]
    pub(super) fn slash_arg_rect(&self, row: usize, arg_index: usize) -> Option<Rect> {
        self.slash.test_arg_rect(row, arg_index)
    }

    #[cfg(test)]
    pub(super) fn toolbar_hits(&self) -> &[(Rect, ToolbarHit)] {
        &self.hits
    }

    #[cfg(test)]
    pub(super) fn history_open(&self) -> bool {
        self.history.is_open()
    }

    #[cfg(test)]
    pub(super) fn history_query(&self) -> &str {
        &self.history.query
    }

    #[cfg(test)]
    pub(super) fn history_bounds(&self) -> Rect {
        self.history.bounds
    }

    #[cfg(test)]
    pub(super) fn editor_preedit(&self) -> Option<&Preedit> {
        self.editor.preedit()
    }
}

fn resolve_permissions_arg(arg: &str) -> Result<NativeMode, String> {
    let q = arg.trim().to_ascii_lowercase();
    match q.as_str() {
        "plan" => Ok(NativeMode::Plan),
        "ask" => Ok(NativeMode::Ask),
        "edits" | "edit" | "accept-edits" => Ok(NativeMode::Edits),
        // The words this command took before the tab had one mode still mean the nearest one.
        "open" | "all" | "all-tools" | "bypass" => Ok(NativeMode::Open),
        "sandbox" | "auto" => Ok(NativeMode::Sandbox),
        _ => Err(format!("Unknown permission mode \"{arg}\". Choose: ask, edits, open, sandbox.")),
    }
}

fn resolve_effort_arg(arg: &str, status: &Status) -> Result<ModelRef, String> {
    let Some(cur) = &status.model else {
        return Err("No model selected.".into());
    };
    let variants = current_model_variants(status);
    if variants.is_empty() {
        return Err("This model does not support effort levels.".into());
    }
    let q = arg.trim();
    if q.eq_ignore_ascii_case("default") {
        return Ok(ModelRef { variant: None, ..cur.clone() });
    }
    if let Some(found) = variants.iter().find(|v| v.eq_ignore_ascii_case(q)) {
        return Ok(ModelRef { variant: Some(found.clone()), ..cur.clone() });
    }
    Err(format!("Unsupported effort \"{q}\". Choose: {}.", variants.join(", ")))
}

/// `m` at the tab's effort, when it has that level. The tab's own model stays as it is when its
/// endpoint no longer lists it: its levels are not known then.
pub(super) fn model_with_effort(status: &Status, m: &crate::opencode_chat::types::ModelInfo) -> ModelRef {
    let cur = status.model.as_ref();
    if let Some(cur) = cur.filter(|c| status.native_model_unlisted && c.provider == m.provider && c.id == m.id) {
        return cur.clone();
    }
    let variant = cur.and_then(|c| c.variant.as_ref()).filter(|v| m.variants.contains(v)).cloned();
    ModelRef { provider: m.provider.clone(), id: m.id.clone(), variant }
}

enum ModelArgError {
    NotFound(String),
    Ambiguous(String),
}

fn resolve_model_arg(arg: &str, status: &Status) -> Result<ModelRef, ModelArgError> {
    if status.models.is_empty() {
        return Err(ModelArgError::NotFound("No models available.".into()));
    }
    let q = arg.trim();
    let lower = q.to_ascii_lowercase();
    let build = |m: &crate::opencode_chat::types::ModelInfo| model_with_effort(status, m);
    let qualified = |m: &crate::opencode_chat::types::ModelInfo| format!("{}/{}", m.provider, m.id);
    let ambiguous_msg = |many: &[&crate::opencode_chat::types::ModelInfo]| {
        let names: Vec<String> = many.iter().take(4).map(|m| qualified(m)).collect();
        ModelArgError::Ambiguous(format!(
            "Multiple models match \"{q}\": {}. Include the endpoint name or choose from the list.",
            names.join(", ")
        ))
    };

    // 1. Exact endpoint/model match (unambiguous across endpoints sharing a model ID).
    let exact_qualified: Vec<_> = status
        .models
        .iter()
        .filter(|m| {
            format!("{}/{}", m.provider, m.id).eq_ignore_ascii_case(q)
                || format!("{}/{}", m.provider, m.name).eq_ignore_ascii_case(q)
        })
        .collect();
    match exact_qualified.as_slice() {
        [only] => return Ok(build(only)),
        many if many.len() > 1 => return Err(ambiguous_msg(many)),
        _ => {}
    }

    // 2. Exact unqualified model id or name: must be unique across endpoints; never silently pick the first.
    let exact_unqualified: Vec<_> =
        status.models.iter().filter(|m| m.id.eq_ignore_ascii_case(q) || m.name.eq_ignore_ascii_case(q)).collect();
    match exact_unqualified.as_slice() {
        [only] => return Ok(build(only)),
        many if many.len() > 1 => return Err(ambiguous_msg(many)),
        _ => {}
    }

    // 3. Substring match across model id, display name, or endpoint/model.
    let matches: Vec<_> = status
        .models
        .iter()
        .filter(|m| {
            m.id.to_ascii_lowercase().contains(&lower)
                || m.name.to_ascii_lowercase().contains(&lower)
                || qualified(m).to_ascii_lowercase().contains(&lower)
        })
        .collect();
    match matches.as_slice() {
        [only] => Ok(build(only)),
        [] => Err(ModelArgError::NotFound(format!("No model matches \"{q}\". Type /model to pick from the list."))),
        many => Err(ambiguous_msg(many)),
    }
}

fn editor_height(lines: usize) -> f32 {
    8.0 + LINE * lines as f32
}

fn chip_width(p: &mut Painter, label: &str, max_w: f32) -> f32 {
    (p.measure(Face::Semibold, PILL_FONT, label) + 18.0).ceil().clamp(56.0, max_w)
}

fn pill_width(p: &mut Painter, label: &str) -> f32 {
    (p.measure(Face::Semibold, PILL_FONT, label) + 20.0).ceil()
}

fn native_placeholder(status: &Status) -> &'static str {
    match status.run {
        RunState::Running | RunState::Stopping => "Message the agent while it works…",
        RunState::Idle | RunState::Broken => "Message the agent…",
    }
}

fn placeholder_for(status: &Status) -> &'static str {
    match status.link {
        LinkState::Unsupported { .. } => "Sending is turned off for this OpenCode version",
        LinkState::NoServer { .. } | LinkState::Connecting | LinkState::Starting | LinkState::Lost => {
            "Write a draft while OpenCode connects…"
        }
        LinkState::Ready { .. } => match status.run {
            RunState::Running | RunState::Stopping => "Message OpenCode while it works…",
            RunState::Idle | RunState::Broken => "Message OpenCode…",
        },
    }
}

/// The bar over the box for the connection's state. In a native tab (`native`) it speaks of the
/// agent, and a session that could not be opened is tried again from there.
pub(super) fn state_infobar(status: &Status, native: bool) -> Option<InfoBar> {
    match &status.link {
        LinkState::Connecting if native => {
            Some(InfoBar::new(Severity::Info, "", "Opening the native agent…").closable(false))
        }
        LinkState::Connecting => Some(InfoBar::new(Severity::Info, "", "Connecting to OpenCode…").closable(false)),
        LinkState::NoServer { why } => {
            let reason = why.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let (sev, title, body) = match reason {
                Some(r) => {
                    let r = r.trim_end_matches('.');
                    (
                        Severity::Warning,
                        "OpenCode is not running",
                        format!("{r}. Starts OpenCode's background server so you can chat here."),
                    )
                }
                None => (
                    Severity::Info,
                    "OpenCode is not running",
                    "Starts OpenCode's background server so you can chat here.".to_owned(),
                ),
            };
            Some(InfoBar::new(sev, title, body).closable(false).side_actions(true).action_with(
                ACT_START_SERVER,
                "Start OpenCode",
                ActionKind::Accent,
            ))
        }
        LinkState::Starting => {
            Some(InfoBar::new(Severity::Info, "", "Starting OpenCode's background server…").closable(false))
        }
        LinkState::Lost => {
            Some(InfoBar::new(Severity::Warning, "", "Lost connection to OpenCode. Trying again…").closable(false))
        }
        LinkState::Unsupported { version, why } if native => {
            // The native tab's session could not be opened: what went wrong, in its own words.
            let reason = why.trim().trim_end_matches('.');
            let body = if reason.is_empty() { "No reason was given.".to_owned() } else { reason.to_owned() };
            Some(
                InfoBar::new(Severity::Error, "Could not open the native agent", body)
                    .closable(false)
                    .action(ACT_RETRY_HISTORY, "Try again"),
            )
        }
        LinkState::Unsupported { version, why } => {
            let reason = why.trim().trim_end_matches('.');
            let text = if reason.is_empty() {
                format!("OpenCode {version} is not supported here. Sending is turned off.")
            } else {
                format!("OpenCode {version} is not supported here: {reason}. Sending is turned off.")
            };
            Some(InfoBar::new(Severity::Warning, "", text).closable(false).side_actions(true).action_with(
                ACT_OPEN_TERMINAL,
                "Open in terminal",
                ActionKind::Secondary,
            ))
        }
        LinkState::Ready { .. } => {
            if status.session_missing {
                return Some(InfoBar::new(Severity::Warning, "", "This session no longer exists on this server. You can close this tab or open a fresh terminal.")
                    .closable(false)
                    .action(ACT_RETRY_HISTORY, "Retry")
                    .action(ACT_REVIEW_WORK, "Review unfinished work")
                    .action(ACT_NEW_CHAT, "New chat"));
            }
            if status.history_failed && !status.wrong_location {
                return Some(
                    InfoBar::new(Severity::Error, "", "Could not load conversation history. Sending is paused.")
                        .closable(false)
                        .side_actions(true)
                        .action_with(ACT_RETRY_HISTORY, "Retry", ActionKind::Secondary),
                );
            }
            if status.session.is_some() && !status.loaded && !status.wrong_location {
                return Some(InfoBar::new(Severity::Info, "", "Loading conversation history…").closable(false));
            }
            let reports = status.native_reports.map(|(n, why)| {
                let word = if n == 1 { "report" } else { "reports" };
                format!("{n} {word} waiting · {why}")
            });
            if status.native_switch_waiting {
                let paused = crate::opencode_chat::panels::FlowRunState::Paused;
                let detail = if status.native_writing {
                    crate::native_chat::WAITS_FOR_SUMMARY
                } else if status.panels.flows.iter().any(|f| f.state == paused) {
                    crate::native_chat::WAITS_FOR_PAUSED_WORKFLOW
                } else if status.panels.children.iter().any(|c| c.state.active()) {
                    crate::native_chat::WAITS_FOR_CHILDREN
                } else {
                    "The model changes when the chat is free."
                };
                return Some(
                    InfoBar::new(Severity::Info, "Model switch waiting", reports.unwrap_or_else(|| detail.to_owned()))
                        .closable(false)
                        .side_actions(true)
                        .action_with(NATIVE + crate::native_chat::CANCEL_SWITCH, "Cancel", ActionKind::Secondary),
                );
            }
            if let Some(busy) = &status.revert_busy {
                let text = match busy {
                    RevertBusy::Interrupting { .. } => "Stopping current turn before undo…",
                    RevertBusy::Staging { .. } => "Undoing to before that message…",
                    RevertBusy::Clearing => "Redoing…",
                };
                return Some(InfoBar::new(Severity::Info, "", text).closable(false));
            }
            if status.compaction.is_active() {
                let text = match &status.compaction {
                    CompactionState::Requested => "Compacting conversation…".to_owned(),
                    CompactionState::Running { preview, .. } => {
                        let snippet: String = preview.split_whitespace().collect::<Vec<_>>().join(" ");
                        if snippet.is_empty() {
                            "Compacting conversation…".to_owned()
                        } else {
                            let tail: String =
                                snippet.chars().rev().take(110).collect::<String>().chars().rev().collect();
                            if snippet.chars().count() > 110 {
                                format!("Compacting… …{tail}")
                            } else {
                                format!("Compacting… {tail}")
                            }
                        }
                    }
                    CompactionState::Idle => unreachable!(),
                };
                return Some(InfoBar::new(Severity::Info, "", text).closable(false));
            }
            if let Some(rev) = &status.revert {
                let mut parts = Vec::new();
                if rev.hidden_messages == 1 {
                    parts.push("1 message hidden".to_owned());
                } else if rev.hidden_messages > 1 {
                    parts.push(format!("{} messages hidden", rev.hidden_messages));
                }
                if rev.restored_files() == 1 {
                    parts.push("1 file restored".to_owned());
                } else if rev.restored_files() > 1 {
                    parts.push(format!("{} files restored", rev.restored_files()));
                }
                parts.extend(rev.kept_note());
                let mut detail = if parts.is_empty() {
                    "Undone to an earlier point. Send a new message to keep it, or Redo.".to_owned()
                } else {
                    format!("Undone ({}). Send a new message to keep it, or Redo.", parts.join(" · "))
                };
                let title = if status.native_handover_waiting { "Handover waiting" } else { "" };
                if status.native_handover_waiting {
                    detail.push_str(" Handover waits until the undo is resolved.");
                }
                let mut bar = InfoBar::new(Severity::Info, title, detail)
                    .closable(false)
                    .side_actions(true)
                    .action_with(ACT_REDO, "Redo", ActionKind::Accent);
                if status.native_handover_waiting || status.native_handover_writing {
                    if status.panels.children.iter().any(|c| c.state.active()) {
                        bar = bar.action_with(
                            NATIVE + crate::native_chat::STOP_HANDOVER_CHILDREN,
                            "Stop subagents",
                            ActionKind::Secondary,
                        );
                    }
                    bar = bar.action_with(
                        NATIVE + crate::native_chat::CANCEL_HANDOVER,
                        "Cancel handover",
                        ActionKind::Secondary,
                    );
                }
                return Some(bar);
            }
            if status.native_handover_waiting {
                let has_children = status.panels.children.iter().any(|c| c.state.active());
                let paused = crate::opencode_chat::panels::FlowRunState::Paused;
                let detail = if !status.native_line.is_empty() {
                    crate::native_chat::HANDOVER_WAITS_FOR_SENDS
                } else if status.panels.flows.iter().any(|f| f.state == paused) {
                    crate::native_chat::HANDOVER_WAITS_FOR_PAUSED_WORKFLOW
                } else if has_children {
                    crate::native_chat::HANDOVER_WAITS_FOR_CHILDREN
                } else {
                    crate::native_chat::HANDOVER_WAITS_FOR_TURN
                };
                let mut bar =
                    InfoBar::new(Severity::Info, "Handover waiting", detail).closable(false).side_actions(true);
                if has_children {
                    bar = bar.action_with(
                        NATIVE + crate::native_chat::STOP_HANDOVER_CHILDREN,
                        "Stop subagents",
                        ActionKind::Secondary,
                    );
                }
                return Some(bar.action_with(
                    NATIVE + crate::native_chat::CANCEL_HANDOVER,
                    "Cancel",
                    ActionKind::Secondary,
                ));
            }
            if status.native_handover_writing {
                let bar = InfoBar::new(Severity::Info, "Writing the handover", crate::native_chat::HANDOVER_WRITING)
                    .closable(false)
                    .side_actions(true)
                    .action_with(NATIVE + crate::native_chat::CANCEL_HANDOVER, "Cancel", ActionKind::Secondary);
                return Some(bar);
            }
            if let Some(line) = &status.native_limit {
                use crate::native_chat::limit::{ARM, CANCEL, TRY};
                let bar = InfoBar::new(Severity::Warning, "Usage limit", "").closable(false).side_actions(true);
                if let Some(time) = &line.time {
                    if line.armed {
                        return Some(
                            InfoBar::new(Severity::Info, "Usage limit", format!("Will continue at {time}"))
                                .closable(false)
                                .side_actions(true)
                                .action_with(NATIVE + CANCEL, "Cancel", ActionKind::Secondary),
                        );
                    }
                    return Some(
                        bar.action_with(NATIVE + ARM, format!("Continue at {time}"), ActionKind::Secondary)
                            .action_with(NATIVE + TRY, "Try again", ActionKind::Secondary),
                    );
                }
                return Some(bar.action_with(NATIVE + TRY, "Try again", ActionKind::Secondary));
            }
            if let Some(goal) = &status.native_goal {
                use crate::native_chat::goal::{END_ACTIVE, END_PAUSED, FRESH, PAUSE, RESUME};
                return Some(
                    InfoBar::new(Severity::Info, &goal.title, &goal.detail)
                        .closable(false)
                        .side_actions(true)
                        .action_with(
                            NATIVE
                                + if goal.exhausted {
                                    FRESH
                                } else if goal.active {
                                    PAUSE
                                } else {
                                    RESUME
                                },
                            if goal.exhausted {
                                "Resume with fresh budget"
                            } else if goal.active {
                                "Pause"
                            } else {
                                "Resume"
                            },
                            ActionKind::Secondary,
                        )
                        .action_with(NATIVE, "Edit goal…", ActionKind::Secondary)
                        .action_with(
                            NATIVE + if goal.active { END_ACTIVE } else { END_PAUSED },
                            "Clear goal",
                            ActionKind::Secondary,
                        ),
                );
            }
            if let Some(detail) = reports {
                return Some(InfoBar::new(Severity::Info, "", detail).closable(false));
            }
            match status.run {
                RunState::Broken => {
                    let queued = status.outgoing.iter().any(|o| matches!(o.state, SendState::Queued | SendState::Held));
                    let text = if queued {
                        "The last turn broke off before it finished. Waiting messages stayed queued."
                    } else {
                        "The last turn broke off before it finished. Send a message to continue."
                    };
                    Some(InfoBar::new(Severity::Warning, "", text).closable(false))
                }
                RunState::Idle | RunState::Running | RunState::Stopping => None,
            }
        }
    }
}

pub(super) fn model_chip_label(status: &Status) -> String {
    let Some(cur) = &status.model else {
        return "Model ▾".into();
    };
    let info = current_model_info(status);
    let base = info.map(|m| if m.name.is_empty() { m.id.as_str() } else { m.name.as_str() }).unwrap_or(cur.id.as_str());
    match &cur.variant {
        Some(v) if !v.is_empty() => format!("{base} · {v} ▾"),
        _ => match default_effort(status) {
            Some(v) => format!("{base} · {v} (default) ▾"),
            None => format!("{base} ▾"),
        },
    }
}

/// The model on the bar, as the provider's list has it.
pub(super) fn current_model_info(status: &Status) -> Option<&crate::opencode_chat::types::ModelInfo> {
    let cur = status.model.as_ref()?;
    status.models.iter().find(|m| m.provider == cur.provider && m.id == cur.id)
}

/// The effort the provider uses for the model on the bar when none is chosen, where that is known.
/// Every label of "Default" reads it here.
pub(super) fn default_effort(status: &Status) -> Option<&str> {
    current_model_info(status)?.default_variant.as_deref().filter(|v| !v.is_empty())
}
pub(super) fn agent_chip_label(status: &Status) -> String {
    let Some(cur) = status.agent.as_deref() else {
        return "Agent ▾".into();
    };
    let name = status
        .agents
        .iter()
        .find(|a| a.id == cur)
        .map(|a| if a.name.is_empty() { a.id.as_str() } else { a.name.as_str() })
        .unwrap_or(cur);
    format!("{name} ▾")
}

fn build_sessions_cascade(
    anchor: Rect,
    status: &Status,
    list: Option<&SessionList>,
    started_with: Option<&str>,
) -> Cascade<PickerChoice> {
    let mut nodes = vec![MarkedNode::new(Item::new(PickerChoice::Session(None), "New session"))];
    let message = match list.map(|list| &list.rows) {
        None => Some("Loading sessions…"),
        Some(Err(message)) => Some(*message),
        Some(Ok(rows)) if rows.is_empty() => Some("No sessions in this project"),
        Some(Ok(rows)) => {
            for (i, row) in rows.iter().enumerate() {
                let time = if row.updated == 0 {
                    "Time unknown".to_owned()
                } else {
                    crate::details::local_date_time(row.updated)
                };
                let title = if started_with == Some(row.id.as_str()) {
                    format!("Started with · {}", row.title)
                } else {
                    row.title.clone()
                };
                let mut item = Item::new(PickerChoice::Session(Some(row.id.clone())), title)
                    .checked(status.session.as_ref() == Some(&row.id))
                    .text_hint(time);
                item.separator_before = i == 0;
                nodes.push(MarkedNode::new(item));
            }
            None
        }
    };
    if let Some(message) = message {
        nodes.push(MarkedNode::new(Item::new(PickerChoice::Empty, message).enabled(false).sep()));
    }
    let mut cascade = Cascade::new_marked(nodes, anchor)
        .min_width(410.0)
        .keys_cancel_wait(true)
        .root_filter("Search project sessions…");
    if let Some(root) = cascade.menu_mut(0) {
        root.set_filter_undo(true);
    }
    cascade
}

fn build_model_cascade(status: &Status, anchor: Rect) -> Cascade<PickerChoice> {
    if status.models.is_empty() {
        let msg = if matches!(status.link, LinkState::Connecting | LinkState::Starting) {
            "Loading models…"
        } else {
            "No models available"
        };
        let mut nodes = vec![MarkedNode::new(Item::new(PickerChoice::Empty, msg).enabled(false))];
        if let Some(note) = &status.native_models_note {
            nodes.push(MarkedNode::new(Item::new(PickerChoice::Empty, note.clone()).enabled(false).sep()));
        }
        return Cascade::new_marked(nodes, anchor).min_width(220.0).keys_cancel_wait(true);
    }

    let mut providers: Vec<&str> = Vec::new();
    for m in &status.models {
        if !providers.contains(&m.provider.as_str()) {
            providers.push(&m.provider);
        }
    }
    let show_headings = providers.len() > 1;
    let mut nodes: Vec<MarkedNode<PickerChoice>> = Vec::new();
    for (p_idx, provider) in providers.iter().enumerate() {
        if show_headings {
            let mut h = Item::new(PickerChoice::Empty, *provider);
            if p_idx > 0 {
                h = h.sep();
            }
            nodes.push(MarkedNode::new(h.heading()));
        }
        for info in status.models.iter().filter(|m| m.provider == *provider) {
            let is_cur = status.model.as_ref().is_some_and(|m| m.provider == info.provider && m.id == info.id);
            let label = if info.name.is_empty() { info.id.clone() } else { info.name.clone() };
            if is_cur && status.native_model_unlisted {
                let cur = status.model.as_ref().unwrap().clone();
                let unlisted_label = match cur.variant.as_deref().filter(|v| !v.is_empty()) {
                    Some(v) => format!("{label} ({v}, not listed)"),
                    None => format!("{label} (not listed)"),
                };
                nodes.push(MarkedNode::new(Item::new(PickerChoice::Model(cur), unlisted_label).radio(true)));
            } else if info.variants.is_empty() {
                let choice = ModelRef { provider: info.provider.clone(), id: info.id.clone(), variant: None };
                nodes.push(MarkedNode::new(Item::new(PickerChoice::Model(choice), label).radio(is_cur)));
            } else {
                let cur_variant = status.model.as_ref().filter(|_| is_cur).and_then(|m| m.variant.as_deref());
                let mut children: Vec<MarkedNode<PickerChoice>> = Vec::with_capacity(info.variants.len() + 1);
                let default_ref = ModelRef { provider: info.provider.clone(), id: info.id.clone(), variant: None };
                let default_label = native_bar::default_effort_label(info.default_variant.as_deref());
                children.push(MarkedNode::new(
                    Item::new(PickerChoice::Model(default_ref), default_label).radio(is_cur && cur_variant.is_none()),
                ));
                for v in &info.variants {
                    let v_ref =
                        ModelRef { provider: info.provider.clone(), id: info.id.clone(), variant: Some(v.clone()) };
                    children.push(MarkedNode::new(
                        Item::new(PickerChoice::Model(v_ref), v.clone())
                            .radio(is_cur && cur_variant == Some(v.as_str())),
                    ));
                }
                let parent_label = match cur_variant {
                    Some(v) if !v.is_empty() => format!("{label} ({v})"),
                    _ => match info.default_variant.as_deref().filter(|v| is_cur && !v.is_empty()) {
                        Some(v) => format!("{label} ({v}, default)"),
                        None => label,
                    },
                };
                let item: MarkedItem<PickerChoice> =
                    Item::new(PickerChoice::Empty, parent_label).checked(is_cur).into();
                nodes.push(MarkedNode::submenu(item, children));
            }
        }
    }
    if let Some(note) = &status.native_models_note {
        nodes.push(MarkedNode::new(Item::new(PickerChoice::Empty, note.clone()).enabled(false).sep()));
    }

    let mut cascade = Cascade::new_marked(nodes, anchor).min_width(240.0).keys_cancel_wait(true);
    if status.models.len() > MODEL_SEARCH_THRESHOLD {
        cascade = cascade.root_filter("Search models…");
        if let Some(root) = cascade.menu_mut(0) {
            root.set_filter_undo(true);
        }
    }
    cascade
}

fn build_agent_cascade(status: &Status, anchor: Rect) -> Cascade<PickerChoice> {
    if status.agents.is_empty() {
        let nodes = vec![MarkedNode::new(Item::new(PickerChoice::Empty, "No agents available").enabled(false))];
        return Cascade::new_marked(nodes, anchor).min_width(160.0).keys_cancel_wait(true);
    }
    let nodes: Vec<MarkedNode<PickerChoice>> = status
        .agents
        .iter()
        .map(|a| {
            let current = status.agent.as_deref() == Some(a.id.as_str());
            let label = if a.name.is_empty() { a.id.clone() } else { a.name.clone() };
            MarkedNode::new(Item::new(PickerChoice::Agent(a.id.clone()), label).radio(current))
        })
        .collect();
    Cascade::new_marked(nodes, anchor).min_width(160.0).keys_cancel_wait(true)
}

#[cfg(test)]
pub(super) const TEST_START_SERVER_ID: u32 = ACT_START_SERVER;
#[cfg(test)]
pub(super) const TEST_OPEN_TERMINAL_ID: u32 = ACT_OPEN_TERMINAL;
#[cfg(test)]
pub(super) const TEST_REDO_ID: u32 = ACT_REDO;
