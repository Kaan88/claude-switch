//! The read-only session pane. Worker updates change its content; they never give it keyboard focus.
pub(in crate::view) mod grid;
mod handover;
pub(super) use handover::{Cut, Divider};
mod find;
pub(crate) use find::ConvFind;
mod input;
mod jump_lines;
mod markdown;
pub(super) mod motion;
mod paint;
mod rows;
mod select;
mod unread;
mod viewer;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use claude_switch_core::transcript::ItemId;
use mdshared_text::image::Image;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::theme::Palette;

use super::links::NamedFile;
use super::model::{Follow, Model};
use super::outputs::{Destination, Output};
use super::scroll;
use super::segment::{Segment, State, wrapped_rects};
use super::working::{Footer, Turn};
pub use markdown::{Panel, Reading};
use rows::{HEAD, Id, Row, Rows, Style, Tone};
use scroll::{Drag, GUTTER, Scrollbar, Surface, Visibility};
pub(in crate::view) use select::QUOTE;
use viewer::Overlay;

/// Kept by the tab across pane replacements. No anchor means follow the end.
#[derive(Clone)]
pub(crate) struct ChatAnchor {
    pub session: String,
    row: Id,
    tool_toggled: bool,
    pub(super) delta: f32,
    pub message: Option<String>,
    pub pages: u8,
    pub waiting: Option<u64>,
}

impl ChatAnchor {
    pub(super) const MAX_PAGES: u8 = 10;
    pub(in crate::view) fn item(&mut self) -> &mut ItemId {
        match &mut self.row {
            Id::Message(id) | Id::Tool(id) | Id::Group(id) | Id::Files(id) | Id::Outputs(id) => id,
            _ => unreachable!("only transcript rows can be anchored"),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Conversation,
    Tasks,
    Details(super::chat::Side),
}

#[derive(Clone, PartialEq, Eq)]
enum Action {
    Page(Page),
    Attach,
    Earlier,
    Latest,
    Stop(Turn),
    Shell(ItemId),
    ShellList,
    RunningWork,
    Output(Output),
    Agent(String),
    Back,
    Group(ItemId),
    Tool(ItemId),
    Picture(ItemId, usize),
    /// A long paste's card in a sent message: its text in the viewer.
    Pasted(ItemId, usize),
    File(NamedFile),
    ToolFile(NamedFile),
    Editor,
    Reading,
    CloseMarkdown,
    Open,
    Close,
    /// The picture viewer's side buttons: the conversation's picture before or after this one.
    Previous,
    Next,
    /// A code block's Copy button with the code: shared, so a big text is not copied on each
    /// redraw.
    CopyCode(std::sync::Arc<str>),
    /// A paste card's Copy button (draft or sent): keeps exact line endings on Windows.
    CopyPaste(std::sync::Arc<str>),
    /// Under a message: Copy (its text as shown), Rewind to here, Branch.
    CopyMessage(ItemId),
    Rewind(ItemId),
    Branch(ItemId),
    /// A jump line: scroll to the user's message.
    JumpTo(ItemId),
    /// The jump line for pages not loaded: load until one holds a message of the user's.
    JumpEarlier,
}

pub(super) struct ChatPosition {
    focused: bool,
    pub(super) anchor: Option<ChatAnchor>,
    navigated: bool,
    expanded: BTreeSet<ItemId>,
    tools: BTreeSet<ItemId>,
}

#[derive(Default)]
pub struct Ui {
    pub(super) motion: motion::ChatMotion,
    restore_row: Option<(Id, f32)>,
    navigated: bool,
    earlier_version: u64,
    /// The changed files the Details pages last listed, for the Files tab's count.
    file_count: Option<usize>,
    /// Extra height of the Session tab strip when running badges wrap.
    session_tabs_extra: f32,
    session_tabs_flex: bool,
    pub(super) cut: Cut,
    cut_top: f32,
    cut_bottom: f32,
    pub(super) cut_deadline: Option<Instant>,
    pub(super) cut_hits: Vec<(Rect, super::chat::Control)>,
    page: Page,
    area: Rect,
    body: Rect,
    rows: Vec<Row>,
    expanded: BTreeSet<ItemId>,
    tool_expanded: BTreeSet<ItemId>,
    tool_jump: Option<(ItemId, bool)>,
    chat: bool,
    /// Opt-in for in-memory chats (OpenCode native chat) to offer the Rewind/Undo action on prompts.
    memory_rewind: bool,
    /// Opt-in for native tabs so Ctrl+Shift+C copies transcript selection without changing
    /// OpenCode or Claude Code tab shortcuts.
    pub(crate) allow_shift_copy: bool,
    cache: Option<(u64, u64, f32, f32, Palette)>,
    generation: Option<u64>,
    offset: f32,
    max: f32,
    follow: Follow,
    hits: Vec<(Rect, Action)>,
    hot: Option<Action>,
    pressed: Option<Action>,
    overlay: Option<Overlay>,
    markdown: Option<markdown::Markdown>,
    scrollbar: Option<Scrollbar>,
    scroll_drag: Option<Drag>,
    scroll_hot: Option<Surface>,
    conversation_visibility: Visibility,
    markdown_visibility: Visibility,
    chat_reading: Reading,
    selection: Option<select::Selection>,
    selection_paint: select::PaintCache,
    /// Find in the conversation (Chat), while its bar is open.
    find: Option<find::ConvFind>,
    /// Which parts of the messages Switch sent from the message box were long pastes
    /// (`claude_switch_core::pastes`), shared with every conversation view.
    pastes: Option<std::sync::Arc<std::sync::Mutex<claude_switch_core::pastes::Records>>>,
    /// The conversation's bar is not the one in use (the drawer has the keyboard): no marks, no search.
    find_hidden: bool,
    /// Counts the layouts of the rows: what was found in one names rows of that one only.
    pub(super) rows_gen: u64,
    /// The message a right-click menu was opened on.
    menu_row: Option<Id>,
    /// The message with buttons the pointer is over (or over its buttons): they show.
    pointed: Option<ItemId>,
    /// The foot of the conversation kept for the round "jump to latest" button while it shows:
    /// no text is drawn (or taken by the pointer) under it.
    covered: f32,
    dragging: bool,
    /// What a double click (a word) or a triple click (a whole row) took: a drag from it goes
    /// by whole words (`false`) or whole rows (`true`).
    snap: Option<(select::Selection, bool)>,
    start: Option<(f32, f32, String)>,
    pub(super) focused: bool,
    agent_origin: Option<Page>,
    busy_visible: bool,
    chat_scroll_wake: Option<Instant>,
    mouse: (f32, f32),
    working: Option<Footer>,
    /// What runs now, after the working line's time (an OpenCode chat's running command).
    working_detail: Option<String>,
    /// The code block or paste copied last, so its button can say so without copying big text.
    copied: Option<Arc<str>>,
    /// The docked Markdown panel's width and reading width, the window's, given by the host.
    panel: markdown::Panel,
    /// The area the panel and the conversation share while the panel is docked: where the
    /// divider is dragged.
    panel_area: Option<Rect>,
    /// The panel's width or reading width changed here, for the host to keep.
    panel_changed: bool,
    /// The left edge and width of the conversation's text in the last frame (Chat's reading
    /// column), which the lines above and below the conversation follow.
    column: (f32, f32),
    /// The newest message there was while the view last followed the latest.
    seen: Option<ItemId>,
    /// Chat shows a card that says what Claude waits for: the working line does not repeat it.
    working_hidden: bool,
    /// A popup painted later can cover the line without changing its layout.
    pub(super) working_covered: bool,
    pub(super) working_visible: bool,
    /// The running shell call the CLI offers to move to the background, and whether that key is
    /// on its way: its line in the conversation carries the button.
    offer: Option<(ItemId, bool)>,
    /// Where the last frame drew that button.
    offer_rect: Option<Rect>,
    offer_entering: bool,
    /// The pending call a card asks about: its line says it waits, not that it runs.
    awaiting: Option<ItemId>,
    /// The colours of added and removed lines, from the terminal's theme.
    diff: Option<super::look::Diff>,
    /// The terminal.s font and colours, which command output is drawn in.
    grid: grid::Look,
    /// Chat's Details panel is closed: the working line shows the task list's progress, and a
    /// click on it opens the panel.
    progress: bool,
    /// Where the last frame drew that progress.
    progress_rect: Option<Rect>,
    /// How many subagents and worker jobs run, for the working line's button (a native tab).
    running_work: (usize, usize),
    /// What Chat says in place of an empty conversation: a quiet line, or nothing (a new
    /// session's greeting is the host's).
    empty_line: Option<&'static str>,
    /// The Sessions details' read-only conversation: no heading, no page tabs, no shell button.
    embedded: bool,
    /// Chat's messages waiting in Claude Code's queue, drawn after the last message.
    queued: super::chat::QueuedShown,
    /// Where the last frame drew their Send now.
    queued_rect: Option<Rect>,
    /// A JSON tab's: where the last frame drew each message's Send now and Cancel.
    queued_each: Vec<(Option<Rect>, Option<Rect>)>,
    pub(super) pending_cancel: Vec<(u64, Rect)>,
    /// The marks at Chat's right edge for the user's messages (`jump_lines`).
    jump: jump_lines::JumpLines,
    /// The "Unread since" line of a tab shown again (`unread`).
    unread: unread::Unread,
    /// Lay the rows out again though nothing in `cache` changed, keeping their shaped text.
    relayout: bool,
    /// The row opened or closed since the last layout, which says whether the view is still at
    /// the end.
    refollow: Option<Id>,
    /// A click that opened or closed a row stopped following the end, and the reader has not
    /// moved since: a message they send brings the end back (`sent`).
    pub(in crate::view) fold_paused: bool,
}

#[derive(Debug, PartialEq)]
pub(super) enum Release {
    ViewChild(Option<String>),
    Miss,
    Handled,
    ClipboardError(&'static str),
    Stop(Turn),
    Shell(ItemId),
    ShellList,
    /// The count of running agents and workers was clicked: where it stands.
    RunningWork(Rect),
    /// Rewind to the prompt, as the right-click menu's "Rewind to here…".
    Rewind(ItemId),
    /// A new session from a copy of the conversation cut at the message.
    Branch(ItemId),
    /// In-memory conversation: text copied by a code or message button, for the host.
    Copy(String),
    /// In-memory conversation: URL clicked in a message, for the host.
    OpenLink(String),
}

const PAD: f32 = 12.0;
/// Chat's side padding: the composer's box and the cards reach `look::INSET` past the reading
/// column on each side and still keep the window's margin.
const CHAT_PAD: f32 = PAD + super::look::INSET;
/// Under this conversation column Chat keeps only the window's own margin at its sides, as the
/// Session view does: the column keeps the room.
const CHAT_PAD_NARROW: f32 = 560.0;

/// Chat's side padding in a conversation area `width` wide.
pub(super) fn chat_pad(width: f32) -> f32 {
    if width - 2.0 * CHAT_PAD < CHAT_PAD_NARROW { PAD } else { CHAT_PAD }
}
/// The round "jump to latest" button.
const JUMP: f32 = 34.0;
/// The foot of the conversation it keeps while it shows.
const COVER: f32 = JUMP + 20.0;
/// A queued message: its bubble, the word under it and the gap after; then the row of Send now.
const QUEUED_BUBBLE: f32 = 34.0;
/// The characters of a queued message its bubble shows at most.
const BUBBLE_CHARS: usize = 160;
const QUEUED_ROW: f32 = QUEUED_BUBBLE + 26.0;
const QUEUED_FOOT: f32 = 34.0;

impl Ui {
    fn pad(&self) -> f32 {
        if self.chat { chat_pad(self.area.w) } else { PAD }
    }

    #[cfg(test)]
    pub(super) fn scrollbar_top(&self) -> (f32, f32) {
        let track = self.scrollbar.unwrap().track;
        (track.cx(), track.y + 1.0)
    }

    /// Where the conversation's text goes in a Chat conversation area at `x`, `width` wide:
    /// `(left, width)`. The composer and the cards are laid out on it before the frame is drawn.
    pub(super) fn column_for(&self, x: f32, width: f32) -> (f32, f32) {
        // Chat's column whatever this pane last drew as: the layout is Chat's.
        let pad = chat_pad(width);
        self.reading_column(x + pad, (width - 2.0 * pad).max(1.0))
    }

    pub(super) fn detail_side(&self) -> Option<super::chat::Side> {
        if let Page::Details(side) = self.page { Some(side) } else { None }
    }

    pub(super) fn show_details(&mut self, side: super::chat::Side) {
        self.show(Page::Details(side));
    }
    /// The record of which parts of sent messages were long pastes, which decides where a sent
    /// message shows a card.
    pub(in crate::view) fn set_pastes(
        &mut self,
        pastes: std::sync::Arc<std::sync::Mutex<claude_switch_core::pastes::Records>>,
    ) {
        self.pastes = Some(pastes);
        self.cache = None;
    }

    /// Keep follow intent and the reader's offset, discard animation history.
    pub(crate) fn suspend_motion(&mut self) {
        self.motion = Default::default();
    }

    pub(in crate::view) fn reading_offset(&self) -> Option<f32> {
        (!self.follow.active()).then_some(self.offset)
    }

    pub(in crate::view) fn restore_reading_offset(&mut self, offset: f32) {
        self.offset = offset;
        self.follow.pause();
        self.fold_paused = false;
        self.suspend_motion();
    }

    pub(in crate::view) fn anchor(&self, session: &str) -> Option<ChatAnchor> {
        if self.follow.active() || !self.chat || self.page != Page::Conversation {
            return None;
        }
        let row = self.rows.get(self.rows.partition_point(|r| r.bottom() <= self.offset))?;
        if matches!(row.id, Id::Empty | Id::Task(_)) {
            return None;
        }
        Some(ChatAnchor {
            session: session.to_owned(),
            row: row.id.clone(),
            tool_toggled: matches!(row.id, Id::Tool(id) if self.tool_expanded.contains(&id)),
            delta: self.offset - row.top,
            message: None,
            pages: 0,
            waiting: None,
        })
    }

    fn navigate(&mut self) {
        self.cancel_unread_scroll();
        self.navigated = true;
        self.fold_paused = false;
        self.restore_row = None;
    }

    pub(in crate::view) fn navigated(&self) -> bool {
        self.navigated
    }

    pub(in crate::view) fn restore_history(&mut self, model: &Model, pending: &mut Option<ChatAnchor>) {
        let Some(mut anchor) = pending.take() else { return };
        if self.navigated {
            return;
        }
        let item = *anchor.item();
        if model.items.contains_key(&item) {
            self.restore_anchor(anchor);
        } else if model.has_earlier
            && model.error.is_none()
            && model.items.keys().next().is_none_or(|first| item < *first)
        {
            if anchor.waiting != Some(model.earlier_version) {
                if anchor.pages >= ChatAnchor::MAX_PAGES {
                    return;
                }
                anchor.pages += 1;
                anchor.waiting = Some(model.earlier_version);
                model.earlier();
            }
            *pending = Some(anchor);
        }
    }

    pub(in crate::view) fn restore_anchor(&mut self, anchor: ChatAnchor) {
        if let Id::Tool(id) = anchor.row
            && anchor.tool_toggled
        {
            self.tool_expanded.insert(id);
        }
        self.cache = None;
        self.restore_row = Some((anchor.row, anchor.delta));
        self.suspend_motion();
    }

    pub fn set_chat(&mut self, chat: bool) {
        if self.chat != chat {
            self.navigated = false;
            self.restore_row = None;
            self.chat = chat;
            self.motion = Default::default();
            self.cache = None;
            self.scroll_drag = None;
        }
    }

    /// Enables the under-prompt Rewind/Undo action on an in-memory conversation model.
    pub(in crate::view) fn set_memory_rewind(&mut self, allow: bool) {
        if self.memory_rewind != allow {
            self.memory_rewind = allow;
            self.cache = None;
        }
    }

    #[cfg(test)]
    pub(super) fn offset(&self) -> f32 {
        self.offset
    }

    #[cfg(test)]
    pub(super) fn test_paste(&self) -> Option<(Rect, &str, usize)> {
        let (rect, _) = self.hits.iter().find(|(_, a)| matches!(a, Action::Pasted(..)))?;
        let row = self.rows.iter().find(|r| !r.pastes.is_empty())?;
        Some((*rect, row.copy_source()?, row.pastes.len()))
    }

    #[cfg(test)]
    pub(super) fn test_paste_viewer_copy(&self) -> Option<&str> {
        self.hits.iter().find_map(|(_, action)| match action {
            Action::CopyPaste(text) => Some(text.as_ref()),
            _ => None,
        })
    }

    #[cfg(test)]
    pub(super) fn test_back_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, a)| matches!(a, Action::Back).then_some(*r))
    }

    #[cfg(test)]
    pub(super) fn test_earlier_rect(&self) -> Option<Rect> {
        self.hits.iter().rev().find_map(|(r, a)| matches!(a, Action::Earlier).then_some(*r))
    }

    #[cfg(test)]
    pub(super) fn test_code_copy_rect(&self) -> Option<Rect> {
        self.hits.iter().rev().find_map(|(r, a)| matches!(a, Action::CopyCode(_)).then_some(*r))
    }

    /// The rows that open a subagent, in the order drawn, with whose they are.
    #[cfg(test)]
    pub(super) fn test_agent_rects(&self) -> Vec<(Rect, String)> {
        let agent = |(r, a): &(Rect, Action)| match a {
            Action::Agent(id) => Some((*r, id.clone())),
            _ => None,
        };
        self.hits.iter().filter_map(agent).collect()
    }

    /// The text the viewer shows, once it was read.
    #[cfg(test)]
    pub(super) fn test_viewer(&self) -> Option<bool> {
        self.markdown.as_ref().map(markdown::Markdown::loaded)
    }

    #[cfg(test)]
    pub(super) fn test_activity_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, a)| matches!(a, Action::Group(_)).then_some(*r))
    }
    #[cfg(test)]
    pub(super) fn test_picture_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, a)| matches!(a, Action::Picture(..)).then_some(*r))
    }

    #[cfg(test)]
    pub(super) fn test_edit_card_rect(&self) -> Option<Rect> {
        self.hits.iter().rev().find_map(|(r, a)| matches!(a, Action::Tool(_)).then_some(*r))
    }

    #[cfg(test)]
    pub(super) fn test_content_height(&self) -> f32 {
        self.rows.last().map_or(0.0, |r| r.bottom())
    }

    #[cfg(test)]
    pub(super) fn test_link_point(&self, url: &str) -> Option<(f32, f32)> {
        for row in &self.rows {
            let Some(body) = &row.body else { continue };
            let x0 = self.body.x + row.geo.tx;
            let y0 = self.body.y + row.top - self.offset + row.geo.ty;
            let mut dy = 4.0;
            while dy < body.height() {
                let mut dx = 4.0;
                while dx < row.geo.tw {
                    if body.point(dx, dy).1 == Some(url) {
                        return Some((x0 + dx, y0 + dy));
                    }
                    dx += 14.0;
                }
                dy += 10.0;
            }
        }
        None
    }

    pub(super) fn switch_chat_transcript(
        &mut self,
        anchor: Option<ChatAnchor>,
        restore: Option<ChatPosition>,
    ) -> ChatPosition {
        let saved = ChatPosition {
            focused: self.focused,
            anchor,
            navigated: std::mem::take(&mut self.navigated),
            expanded: std::mem::take(&mut self.expanded),
            tools: std::mem::take(&mut self.tool_expanded),
        };
        self.restore_row = None;
        self.suspend_motion();
        self.show(Page::Conversation);
        self.find_close();
        // A read-only child takes keyboard focus immediately, even from the side panel.
        self.focused = restore.as_ref().is_none_or(|pos| pos.focused);
        if let Some(pos) = restore {
            self.navigated = pos.navigated;
            if let Some(anchor) = pos.anchor {
                self.restore_anchor(anchor);
            }
            self.expanded = pos.expanded;
            self.tool_expanded = pos.tools;
        }
        saved
    }
    /// Draws the conversation alone, for the Sessions details: no heading, no Attach, no pages.
    pub fn set_embedded(&mut self) {
        self.embedded = true;
        self.cache = None;
    }

    pub fn set_chat_reading(&mut self, reading: Reading) {
        if self.chat_reading != reading {
            self.chat_reading = reading;
            self.cache = None;
        }
    }

    pub fn chat_conversation(&mut self, model: &mut Model) {
        self.set_chat(true);
        self.show(Page::Conversation);
        model.select_agent(None);
    }

    /// What the working line says, when Claude Code works or waits.
    pub(super) fn working(&self) -> Option<&Footer> {
        self.working.as_ref()
    }

    /// Chat hides the working line while a card says the same ("Waiting for your answer").
    pub(super) fn hide_working(&mut self, hidden: bool) {
        self.working_hidden = hidden;
    }

    /// The running shell call whose line offers "Run in background", and whether the key is on
    /// its way (the button is then dimmed).
    pub(super) fn set_offer(&mut self, offer: Option<(ItemId, bool)>) {
        if self.offer.map(|(id, _)| id) != offer.map(|(id, _)| id) {
            self.cache = None;
        }
        self.offer = offer;
    }

    /// The pending call a card asks about (it waits; it does not run yet).
    pub(super) fn set_awaiting(&mut self, item: Option<ItemId>) {
        if self.awaiting != item {
            self.awaiting = item;
            self.cache = None;
        }
    }

    /// The colours of added and removed lines, from the window's terminal theme.
    pub fn set_file_count(&mut self, count: Option<usize>) {
        self.file_count = count;
    }

    pub fn set_diff_colours(&mut self, diff: super::look::Diff) {
        self.diff = Some(diff);
    }

    /// The terminal theme.s colours, which command output is drawn in.
    pub fn set_terminal_colours(&mut self, scheme: mdshared_ui::termview::Scheme) {
        self.grid.scheme = Some(scheme);
    }

    /// What Chat shows for a conversation with nothing in it: one quiet line (a transcript still
    /// being read), or nothing at all. The Session view keeps its card.
    pub(super) fn set_empty_line(&mut self, line: Option<&'static str>) {
        self.empty_line = line;
    }

    fn visible_empty_line<'a>(&self, model: &'a Model) -> Option<&'a str> {
        if self.chat && self.rows.is_empty() && self.working_room(model) == 0.0 && self.cut_top + self.cut_bottom == 0.0
        {
            model.missing_notice.as_deref().or(self.empty_line)
        } else {
            None
        }
    }

    /// Chat's Details panel is closed: the task list's progress ("2 of 3") stands at the right
    /// end of the working line.
    pub(super) fn show_progress(&mut self, shown: bool) {
        self.progress = shown;
    }

    /// Where the last frame drew the task list's progress, for the host to take its click.
    pub(super) fn progress_rect(&self) -> Option<Rect> {
        self.progress_rect
    }

    /// The working line ends with how many `agents` and `workers` run, a button that lists them.
    pub(super) fn set_running_work(&mut self, agents: usize, workers: usize) {
        self.running_work = (agents, workers);
    }

    #[cfg(test)]
    pub(super) fn running_work_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, action)| (*action == Action::RunningWork).then_some(*r))
    }

    /// Where the last frame drew "Run in background", for the host to take its click.
    pub(super) fn offer_rect(&self) -> Option<Rect> {
        self.offer_rect.filter(|_| !self.offer_entering && self.offer.is_some_and(|(_, busy)| !busy))
    }

    /// Chat's messages waiting in Claude Code's queue: each a quiet bubble after the last
    /// message, with Send now under them.
    pub(super) fn set_queued(&mut self, queued: super::chat::QueuedShown) {
        self.queued = queued;
    }

    /// Where the last frame drew Send now under the queued messages, for the host to take its
    /// click (none while its keys are on their way).
    pub(super) fn queued_rect(&self) -> Option<Rect> {
        self.queued_rect.filter(|_| !self.queued.sending)
    }

    /// A JSON tab's queued messages: where the last frame drew each one's Send now and Cancel,
    /// in the order of the messages.
    pub(super) fn queued_each(&self) -> &[(Option<Rect>, Option<Rect>)] {
        &self.queued_each
    }

    /// The room the queued messages take after the last message. A JSON tab's have their controls
    /// on their own rows, and no Send now for all below them.
    fn queued_room(&self, m: &Model) -> f32 {
        let shown = self.chat && self.page == Page::Conversation && m.agent.is_none();
        let n = self.queued.messages.len() + self.queued.pending.len();
        let foot = if self.queued.each.is_empty() && !self.queued.messages.is_empty() { QUEUED_FOOT } else { 8.0 };
        if shown && n > 0 { n as f32 * QUEUED_ROW + foot } else { 0.0 }
    }

    /// The last frame drew "Run in background" on the command's line (dimmed or not): it is in
    /// view, so no card has to offer it.
    pub(super) fn offer_drawn(&self) -> bool {
        self.offer_rect.is_some()
    }

    /// The room Chat's working line takes after the last message.
    fn working_room(&self, m: &Model) -> f32 {
        let shown = self.chat
            && self.page == Page::Conversation
            && m.agent.is_none()
            && self.working.is_some()
            && !self.working_hidden;
        if shown { super::working::CHAT_LINE } else { 0.0 }
    }

    pub(super) fn set_working(&mut self, footer: Option<Footer>) -> bool {
        if self.working == footer {
            false
        } else {
            self.working = footer;
            true
        }
    }

    #[cfg(test)]
    pub(in crate::view) fn working_label(&self) -> Option<&str> {
        self.working.as_ref().map(|w| w.label.as_str())
    }

    /// What runs now, said after the working line's time ("Running cargo test · 12s").
    pub(super) fn set_working_detail(&mut self, detail: Option<String>) -> bool {
        if self.working_detail == detail {
            false
        } else {
            self.working_detail = detail;
            true
        }
    }

    /// The left edge and width of the conversation's text between `x` and `x + width`: in Chat,
    /// the reading column beside the docked panel; elsewhere the whole width.
    fn text_column(&self, x: f32, width: f32) -> (f32, f32) {
        if self.chat { self.reading_column(x, width) } else { (x, width) }
    }

    /// Chat's reading column between `x` and `x + width`, beside the docked panel.
    fn reading_column(&self, x: f32, width: f32) -> (f32, f32) {
        let row = Rect::new(x, 0.0, width, 1.0);
        let content = if self.markdown.is_some() { self.panel.split(row).0 } else { row };
        if content.w <= GUTTER {
            return (x, width);
        }
        let column = self.chat_reading.place(Rect::new(content.x, 0.0, content.w - GUTTER, 1.0));
        (column.x, column.w)
    }

    /// Where the last frame put the conversation's text: `(left, width)`.
    pub(super) fn column(&self) -> (f32, f32) {
        self.column
    }

    pub(super) fn footer_height(&self, width: f32, main: bool) -> f32 {
        if self.chat {
            // Chat has no strip: the working line is the conversation's last row, Stop is the
            // composer's, and "jump to latest" floats over the conversation.
            return 0.0;
        }
        if self.page == Page::Conversation && main && self.working.is_some() && width - 2.0 * PAD < 440.0 {
            49.0
        } else {
            40.0
        }
    }

    #[allow(clippy::too_many_arguments)] // Frame inputs from the host; the pane does not hold the host context.
    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        area: Rect,
        m: &mut Model,
        mouse: (f32, f32),
        now: Instant,
        motion: bool,
    ) {
        self.jump.visible = false;
        self.working_visible = false;
        self.cut_hits.clear();
        self.cut_deadline = None;
        self.mouse = mouse;
        self.busy_visible = false;
        self.chat_scroll_wake = None;
        if self.generation.replace(m.generation).is_some_and(|g| g != m.generation) {
            self.pointer_lost();
            // Item ids can repeat in another transcript.
            self.jump = Default::default();
            self.copied = None;
            self.expanded.clear();
            self.tool_expanded.clear();
            self.find_opened_none();
            self.tool_jump = None;
            self.selection = None;
            self.overlay = None;
            self.markdown = None;
            self.scroll_drag = None;
            self.cache = None;
        }
        self.area = area;
        self.hits.clear();
        let clip = p.clip(area);
        p.fill(area, pal.page);
        let pad = self.pad();
        let x = area.x + pad;
        let width = (area.w - 2.0 * pad).max(1.0);
        if !self.chat && !self.embedded {
            p.text(Face::Semibold, 17.0, x, area.y + 22.0, "Session view", pal.text, (width - 116.0).max(1.0));
            self.button(
                p,
                pal,
                Rect::new(area.right() - PAD - 110.0, area.y + 7.0, 110.0, 28.0),
                "Attach picture…",
                Action::Attach,
                false,
            );
        }
        let tabs_y = area.y + 44.0;
        if !self.chat && !self.embedded {
            self.draw_session_tabs(p, pal, Rect::new(x, tabs_y, width, 29.0), m);
        }
        if self.detail_side().is_some() {
            self.scrollbar = None;
            self.body = Rect::default();
            p.restore(clip);
            return;
        }
        let mut top = if self.chat {
            area.y + 7.0
        } else if self.embedded {
            area.y + 4.0
        } else {
            tabs_y + self.session_tabs_extra + 38.0
        };
        // Lines above and below the conversation start where its text does.
        self.column = self.text_column(x, width);
        let (cx, cw) = self.column;
        if self.page == Page::Conversation
            && let Some(agent) = &m.agent
        {
            self.button(p, pal, Rect::new(x, top, 64.0, 26.0), "‹  Back", Action::Back, false);
            let shown = m.agents.iter().find(|a| a.id == *agent);
            // An agent of a workflow run is named by its label there, and its state is the run's.
            let flow = shown.is_none().then(|| super::chat::side::agent_header(m, agent)).flatten();
            let child = m.native_children.as_ref().and_then(|rows| rows.iter().find(|r| r.id == *agent));
            let header = child.map(|r| (r.header(), r.state.active()));
            let title = shown
                .and_then(|a| a.description.as_deref())
                .or(flow.as_ref().map(|(label, ..)| label.as_str()))
                .or(header.as_ref().map(|((title, _), _)| title.as_str()))
                .unwrap_or(agent);
            // The agent's state after its task, in the same words as Details and the Agents page.
            let state = shown
                .map(|a| m.agent_status(a))
                .map(|s| (format!("{}  {}", s.mark(), s.word), s.active()))
                .or(flow.as_ref().map(|(_, mark, word, active)| (format!("{mark}  {word}"), *active)))
                .or(header.as_ref().map(|((_, facts), active)| (facts.clone(), *active)));
            let room = (width - 72.0).max(1.0);
            let word = state.as_ref().map_or(0.0, |(label, _)| p.measure(Face::Ui, 12.0, label) + 14.0);
            let used = p.measure(Face::Semibold, 13.0, title).min((room - word).max(room * 0.5));
            p.text(Face::Semibold, 13.0, x + 72.0, top + 13.0, title, pal.text, used);
            // An OpenCode agent's state, model and effort keep at least half the line.
            if let Some((label, active)) = state.filter(|_| word < room || header.is_some()) {
                let ink = if active { pal.accent } else { pal.muted };
                p.text(Face::Ui, 12.0, x + 72.0 + used + 14.0, top + 13.0, &label, ink, room - used - 14.0);
            }
            top += 34.0;
        }
        if let Some(error) = &m.error {
            p.text(Face::Ui, 12.0, cx, top + 10.0, error, pal.warn, cw);
            top += 24.0;
        }
        // The track must retain its length when paging or dragging toggles follow.
        let shell_count = if self.page == Page::Conversation && !self.chat && !self.embedded && m.agent.is_none() {
            m.running.commands()
        } else {
            0
        };
        let shell_h = if shell_count > 0 { 26.0 } else { 0.0 };
        let footer = area.bottom() - self.footer_height(area.w, m.agent.is_none()) - shell_h;
        if self.page == Page::Conversation && m.has_earlier && !(self.markdown.is_some() && width < 640.0) {
            let h = if self.chat { 21.0 } else { 26.0 };
            self.button(p, pal, Rect::new(cx, top, 106.0, h), "Load earlier", Action::Earlier, false);
            top += h + 6.0;
        }
        let full = Rect::new(x, top, width, (footer - top).max(0.0));
        let (content, dock) = if self.markdown.is_some() {
            let (content, grip, dock) = self.panel.split(full);
            self.panel_area = grip.map(|_| full);
            if let Some(grip) = grip {
                self.draw_divider(p, pal, grip);
            }
            (content, Some(dock))
        } else {
            self.panel_area = None;
            (full, None)
        };
        let visible = content.w > GUTTER;
        self.scrollbar = None;
        self.body = Rect::default();
        self.offer_rect = None;
        self.progress_rect = None;
        self.queued_rect = None;
        self.queued_each.clear();
        self.pending_cancel.clear();
        if visible {
            let body = Rect::new(content.x, top, (content.w - GUTTER).max(0.0), content.h);
            self.body = if self.chat { self.chat_reading.place(body) } else { body };
            self.measure_cut(p, m);
            self.layout(m, pal, p.scale);
            self.follow_jump_wanted(m);
            self.find_frame(m, pal, p.scale, now);
            self.covered = if self.jump_shown() { COVER } else { 0.0 };
            if let Some(line) = self.visible_empty_line(m) {
                p.text(Face::Ui, 13.0, self.body.x, self.body.y + 14.0, line, pal.muted, self.body.w);
            }
            if self.embedded && self.rows.is_empty() {
                let line = if m.loaded { "No messages to show." } else { "Reading the conversation\u{2026}" };
                p.text(Face::Ui, 13.0, self.body.x, self.body.y + 14.0, line, pal.muted, self.body.w);
            }
            self.paint_rows(p, pal, m);
            self.paint_unread(p, pal);
            self.paint_cut(p, pal, now, motion);
            self.paint_queued(p, pal, m);
            self.paint_working(p, pal, m);
            // In the window's margin right of the conversation (and its scrollbar).
            let strip = Rect::new(full.right() + 1.0, self.body.y, (pad - 2.0).max(0.0), self.shown_body().h);
            self.paint_jump_lines(p, pal, m, strip);
            self.scrollbar =
                Scrollbar::new(Rect::new(self.body.right() + 1.0, top, GUTTER - 1.0, self.body.h), self.max);
            if let Some(bar) = self.scrollbar {
                let dragging = self.scroll_drag.is_some_and(|d| d.surface == Surface::Conversation);
                let hot = dragging || bar.track.contains(mouse.0, mouse.1);
                let alpha = self.conversation_visibility.observe(self.offset, hot, now, motion);
                bar.draw(p, pal, self.offset, hot, dragging, alpha);
            } else {
                self.conversation_visibility = Visibility::default();
            }
        } else {
            self.conversation_visibility = Visibility::default();
        }
        if let Some(dock) = dock {
            self.draw_markdown(p, pal, dock, m);
            if let Some(pane) = &self.markdown
                && let Some(bar) = pane.scroll
            {
                let dragging = self.scroll_drag.is_some_and(|d| d.surface == Surface::Markdown);
                let hot = dragging || bar.track.contains(mouse.0, mouse.1);
                let alpha = self.markdown_visibility.observe(pane.offset(), hot, now, motion);
                bar.draw(p, pal, pane.offset(), hot, dragging, alpha);
            } else {
                self.markdown_visibility = Visibility::default();
            }
        } else {
            self.markdown_visibility = Visibility::default();
        }
        if !self.chat {
            p.fill(Rect::new(x, footer, width, p.px()), pal.line);
        }
        if self.page == Page::Conversation && self.chat {
            self.jump_button(p, pal, m, visible);
        }
        if self.page == Page::Conversation && !self.chat {
            self.conversation_footer(
                p,
                pal,
                Rect::new(cx, footer, cw, area.bottom() - footer - shell_h),
                visible,
                m.agent.is_none(),
            );
            if shell_count > 0 {
                self.button(
                    p,
                    pal,
                    Rect::new(x, area.bottom() - 25.0, 136.0, 22.0),
                    &super::shells::running_label(shell_count),
                    Action::ShellList,
                    false,
                );
            }
        } else {
            let count =
                if self.page == Page::Details(super::chat::Side::Agents) { m.agents.len() } else { m.tasks.len() };
            p.text(
                Face::Ui,
                12.0,
                x,
                footer + 20.0,
                &format!(
                    "{count} {}",
                    if self.page == Page::Details(super::chat::Side::Agents) { "agents" } else { "tasks" }
                ),
                pal.muted,
                width,
            );
        }
        if self.chat && motion {
            for start in
                [self.conversation_visibility.fade_start(), self.markdown_visibility.fade_start()].into_iter().flatten()
            {
                if now >= start {
                    self.busy_visible = true;
                } else {
                    self.hold_scroll_until(start);
                }
            }
        }
        if let Some(overlay) = &mut self.overlay {
            overlay.refresh(m);
        }
        p.restore(clip);
    }

    fn layout(&mut self, m: &Model, pal: &Palette, scale: f32) {
        let pastes_rev = self
            .pastes
            .as_ref()
            .map_or(0, |records| records.lock().unwrap_or_else(std::sync::PoisonError::into_inner).revision());
        let key = (m.revision, pastes_rev, self.body.w, scale, *pal);
        // Prepending history shifts the coordinate system, not the end of the conversation.
        let prepended = std::mem::replace(&mut self.earlier_version, m.earlier_version) != m.earlier_version;
        let resized = prepended || self.cache.is_some_and(|(_, _, w, s, _)| w != self.body.w || s != scale);
        if std::mem::take(&mut self.relayout) || self.cache.as_ref() != Some(&key) {
            let anchor = self
                .rows
                .get(self.rows.partition_point(|r| r.bottom() <= self.offset))
                .map(|r| (r.id.clone(), self.offset - r.top));
            let summaries = self.rows.iter_mut().filter_map(|r| Some((r.id.clone(), r.summary.take()?))).collect();
            let previous =
                if self.cache.is_some_and(|(_, _, w, s, colors)| w == self.body.w && s == scale && colors == *pal) {
                    self.rows.drain(..).filter_map(|r| Some((r.id, r.body?))).collect()
                } else {
                    Default::default()
                };
            let cells = self.grid.font.metrics(grid::FONT_SIZE, scale);
            let mut r = Rows {
                previous,
                summaries,
                list: Vec::new(),
                end: self.cut_top,
                width: self.body.w,
                pal,
                scale,
                chat: self.chat,
                offer: self.offer.map(|(id, _)| id),
                awaiting: self.awaiting,
                unread: self.unread_marker(m),
                actions: rows::MessageActions::of(m, self.chat)
                    .with_memory_rewind(m, self.memory_rewind)
                    // A subagent's transcript holds another file's offsets.
                    .with_pastes(self.pastes.as_ref(), m.session_id().filter(|_| m.agent.is_none())),
                cells,
            };
            match self.page {
                Page::Conversation => {
                    if m.native_children.is_some()
                        && let Some((Id::Tool(id), _)) = self.restore_row
                    {
                        self.expanded.extend(rows::tool_part(m, id).and_then(|part| part.group_start()));
                    }
                    r.conversation(m, &self.expanded, &self.tool_expanded, self.cut.hidden);
                    if r.list.is_empty() && !self.chat && !self.embedded {
                        r.empty(
                            "Waiting for messages",
                            "The conversation appears here when its transcript is available.",
                        );
                    }
                }
                Page::Tasks => r.tasks(m),
                Page::Details(_) => unreachable!("shared Details draws outside transcript rows"),
            }
            self.unread_laid_out(&r.unread, m);
            self.rows = r.list;
            if self.chat {
                self.motion.layout(m, &self.rows);
            }
            self.rows_gen += 1;
            self.cache = Some(key);
            if let Some((id, delta)) = anchor
                && let Some(row) = self.rows.iter().find(|r| r.id == id)
            {
                let corrected = row.top + delta;
                self.motion.shift_wheel(corrected - self.offset);
                self.offset = corrected;
            }
        }
        self.max = (self.rows_end() + self.queued_room(m) + self.working_room(m) - self.body.h).max(0.0);
        if let Some(id) = self.refollow.take() {
            self.offset = self.offset.clamp(0.0, self.max);
            self.follow.scrolled(self.offset, self.max);
            // The "jump to latest" button may show from now on: a line at the foot of the
            // conversation moves up just enough not to be under it.
            if self.jump_shown()
                && let Some(row) = self.rows.iter().find(|r| r.id == id)
            {
                let (end, foot) = (row.top + row.head, self.offset + self.body.h);
                if row.top < foot && end > foot - COVER {
                    self.offset = (end - foot + COVER + self.offset).min(self.max);
                    self.follow.scrolled(self.offset, self.max);
                }
            }
            self.fold_paused &= !self.follow.active();
        }
        if let Some((id, pending)) = &mut self.tool_jump
            && *pending
            && self.body.h > 0.0
            && let Some(row) = self.rows.iter().find(|r| r.id == Id::Tool(*id))
        {
            self.offset = (row.top - 12.0).max(0.0);
            *pending = false;
        }
        // A tab that followed the end opens at its "Unread since" line, unless the end shows it
        // or the owner scrolled meanwhile.
        if self.body.h > 0.0
            && let Some(target) = self.unread_scroll(m)
            && self.follow.active()
        {
            self.motion.cancel_follow();
            self.follow.pause();
            self.offset = target;
        }
        if let Some((id, delta)) = self.restore_row.take() {
            if let Some(row) = self.rows.iter().find(|r| r.id == id) {
                // The message footer is part of the row too.
                self.offset = (row.top + delta).min(row.bottom());
                self.follow.pause();
            } else {
                self.follow.latest();
            }
        }
        if let Some((offset, done)) = self.motion.wheel_offset(self.max) {
            self.offset = offset;
            if done {
                self.follow.scrolled(offset, self.max);
            }
            return;
        }
        let following = self.page == Page::Conversation && self.follow.active();
        let end = if self.chat { self.motion.follow(self.max, following, resized) } else { self.max };
        self.offset = if following { end } else { self.offset.clamp(0.0, self.max) };
    }

    /// Where the conversation's rows end, with a little air under the last.
    fn rows_end(&self) -> f32 {
        self.rows.last().map_or(self.cut_top, |r| r.bottom() + 4.0) + self.cut_bottom
    }

    /// Chat's working line after the last message, where the next text will appear.
    fn paint_working(&mut self, p: &mut Painter, pal: &Palette, m: &Model) {
        if self.working_room(m) == 0.0 {
            return;
        }
        let Some(work) = &self.working else { return };
        let body = self.shown_body();
        let y = body.y + self.rows_end() + self.queued_room(m) - self.offset;
        let clip = p.clip(body);
        let cy = y + super::working::CHAT_LINE / 2.0 + 2.0;
        let mut room = body.w;
        if self.progress && !m.tasks.is_empty() && body.w >= 320.0 {
            use claude_switch_core::transcript::TaskStatus;
            let done = m.tasks.iter().filter(|t| t.status == TaskStatus::Completed).count();
            let label = format!("{done} of {}", m.tasks.len());
            let w = p.measure(Face::Ui, 12.0, &label) + 34.0;
            let r = Rect::new(body.right() - w, cy - 12.0, w, 24.0);
            let hot = r.contains(self.mouse.0, self.mouse.1);
            p.frame(r, 12.0, if hot { pal.hover } else { pal.page }, super::look::edge(pal));
            p.icon(mdshared_ui::glyph::TASK, 12.0, r.x + 14.0, cy, pal.muted);
            p.text(Face::Ui, 12.0, r.x + 24.0, cy, &label, if hot { pal.text } else { pal.muted }, w);
            self.progress_rect = intersection(r, body);
            room -= w + 12.0;
        }
        let (agents, workers) = self.running_work;
        if agents + workers > 0 {
            let part = |n: usize, word: &str| match n {
                0 => None,
                1 => Some(format!("1 {word}")),
                n => Some(format!("{n} {word}s")),
            };
            let label = if body.w >= 320.0 {
                [part(agents, "agent"), part(workers, "worker")].into_iter().flatten().collect::<Vec<_>>().join(" · ")
            } else {
                (agents + workers).to_string()
            };
            let w = p.measure(Face::Ui, 12.0, &label) + 34.0;
            let r = Rect::new(body.x + room - w, cy - 12.0, w, 24.0);
            if let Some(hit) = intersection(r, body).filter(|_| room > w + 40.0) {
                let hot = hit.contains(self.mouse.0, self.mouse.1);
                p.frame(r, 12.0, if hot { pal.hover } else { pal.page }, super::look::edge(pal));
                p.icon(rows::Kind::Agent.icon(), 12.0, r.x + 14.0, cy, pal.muted);
                p.text(Face::Ui, 12.0, r.x + 24.0, cy, &label, if hot { pal.text } else { pal.muted }, w);
                self.hits.push((hit, Action::RunningWork));
                room -= w + 12.0;
            }
        }
        self.working_visible = !self.working_covered
            && !self.overlay_open()
            && room > 0.0
            && body.h > 0.0
            && cy >= body.y
            && cy <= body.bottom();
        if m.native_children.is_some() && work.label == "Waiting for subagents" {
            p.text(Face::Ui, 13., body.x + 4., cy, &work.label, pal.muted, room);
            p.restore(clip);
            return;
        }
        let pulse = self.working_visible && !super::chat::question::waits_for_user(&work.label);
        let alpha = if pulse { self.motion.working() } else { 1.0 };
        let bounds = Rect::new(body.x, cy - 13.0, room, 26.0);
        let detail = self.working_detail.as_deref();
        mdshared_ui::anim::pop(p, bounds, alpha, (0.0, 0.0), |p| {
            let text = mdshared_ui::gfx::mix(pal.text, pal.accent, 1.0 - alpha);
            let end = super::working::draw_chat_line(p, &Palette { text, ..*pal }, body.x, cy, &work.label, room);
            if let Some(detail) = detail {
                super::working::draw_detail(p, pal, end, cy, detail, body.x + room);
            }
        });
        p.restore(clip);
    }

    /// Chat's messages waiting in Claude Code's queue, after the last message and before the
    /// working line: each a quiet bubble at the right, as your messages stand, with "Queued —
    /// waiting for its turn" under it, then Send now (Claude Code's own key for its queue).
    fn paint_queued(&mut self, p: &mut Painter, pal: &Palette, m: &Model) {
        if self.queued_room(m) == 0.0 {
            return;
        }
        let body = self.shown_body();
        let clip = p.clip(body);
        let edge = super::look::edge(pal);
        let mut y = body.y + self.rows_end() - self.offset + 4.0;
        let max_w = (body.w * 0.78).floor();
        let native = self
            .queued
            .messages
            .iter()
            .enumerate()
            .map(|(i, (text, picture))| (text, *picture, self.queued.each.get(i).copied(), None));
        let pending = self.queued.pending.iter().map(|(id, text, cancel)| {
            (text, false, Some(super::chat::QueuedEach { send_now: false, asked: !cancel }), Some(*id))
        });
        let send_all = !self.queued.messages.is_empty() && self.queued.each.is_empty();
        let footer_y = y + self.queued.messages.len() as f32 * QUEUED_ROW;
        for (i, (text, picture, each, pending_id)) in native.chain(pending).enumerate() {
            if send_all && i == self.queued.messages.len() {
                y += QUEUED_FOOT;
            }
            // The start of the message, on one line: a long one (a paste) is not read whole for it.
            let words = text.split_whitespace().scan(0usize, |chars, word| {
                *chars += word.chars().count() + 1;
                (*chars <= BUBBLE_CHARS).then_some(word)
            });
            let line = words.collect::<Vec<_>>().join(" ");
            let line = match (picture, line.is_empty()) {
                (true, true) => "[Picture]".to_owned(),
                (true, false) => format!("[Picture] {line}"),
                _ => line,
            };
            let w = (p.measure(Face::Ui, 13.5, &line) + 32.0).max(80.0).min(max_w);
            let r = Rect::new(body.right() - w, y, w, QUEUED_BUBBLE);
            let entrance = if i + 1 == self.queued.messages.len() + self.queued.pending.len()
                && r.y < body.bottom()
                && r.bottom() > body.y
            {
                self.motion.outgoing()
            } else {
                Default::default()
            };
            entrance.draw(p, r, |p| {
                p.frame(r, (QUEUED_BUBBLE / 2.0).min(16.0), pal.page, edge);
                p.text(Face::Ui, 13.5, r.x + 16.0, r.cy(), &line, pal.muted, (r.w - 32.0).max(0.0));
            });
            let note = match each {
                Some(e) if pending_id.is_some() && e.asked => "Waiting to return to the message box",
                Some(e) if e.asked => "Waiting for Claude Code…",
                _ => "Queued — waiting for its turn",
            };
            let nw = p.measure(Face::Ui, 11.5, note);
            let ny = r.bottom() + 11.0;
            p.icon(mdshared_ui::glyph::RECENT, 11.0, body.right() - nw - 14.0, ny, pal.faint);
            p.text(Face::Ui, 11.5, body.right() - nw - 4.0, ny, note, pal.faint, nw + 2.0);
            if let Some(e) = each {
                // JSON mode: each message has its own Cancel (its text comes back into the box)
                // and, where the version offers it, Send now; to the left of its note.
                let mut x = body.right() - nw - 28.0;
                let mut link = |p: &mut Painter, label: &str| {
                    let w = p.measure(Face::Semibold, 11.5, label) + 16.0;
                    x -= w;
                    let lr = Rect::new(x, ny - 10.0, w, 20.0);
                    x -= 4.0;
                    let hot = lr.contains(self.mouse.0, self.mouse.1);
                    p.frame(lr, 10.0, if hot { pal.hover } else { pal.page }, edge);
                    p.text_center(Face::Semibold, 11.5, lr, label, if hot { pal.text } else { pal.muted });
                    intersection(lr, body)
                };
                let rects = if e.asked {
                    (None, None)
                } else {
                    let cancel = link(p, "Cancel");
                    let now = if e.send_now { link(p, "Send now") } else { None };
                    (now, cancel)
                };
                if let Some(id) = pending_id {
                    if let Some(rect) = rects.1 {
                        self.pending_cancel.push((id, rect));
                    }
                } else {
                    self.queued_each.push(rects);
                }
            }
            y += QUEUED_ROW;
        }
        if !send_all {
            p.restore(clip);
            return;
        }
        // Claude Code hands every queued message in at once: one Send now for them all.
        let label = match (self.queued.sending, self.queued.messages.len()) {
            (true, _) => "Sending now…",
            (false, 1) => "Send now",
            _ => "Send all now",
        };
        let w = p.measure(Face::Semibold, 12.0, label) + 24.0;
        let r = Rect::new(body.right() - w, footer_y - 4.0, w, 26.0);
        let hot = !self.queued.sending && r.contains(self.mouse.0, self.mouse.1);
        p.frame(r, 13.0, if hot { pal.hover } else { pal.page }, edge);
        let ink = if self.queued.sending { pal.muted } else { pal.text };
        p.text_center(Face::Semibold, 12.0, r, label, ink);
        self.queued_rect = intersection(r, body);
        p.restore(clip);
    }

    pub(super) fn jump_to_tool(&mut self, model: &Model, id: ItemId) -> bool {
        self.navigate();
        let Some(part) = rows::tool_part(model, id) else { return false };
        let run = part.group_start();
        if self.page != Page::Conversation {
            self.show(Page::Conversation);
        } else {
            self.close_markdown();
        }
        self.expanded.extend(run);
        // Command output starts open, and a mark in the set folds it: leave such a row as it is.
        let starts_open = model.items.get(&id).is_some_and(rows::starts_open);
        if starts_open {
            self.tool_expanded.remove(&id);
        } else {
            self.tool_expanded.insert(id);
        }
        self.motion.cancel_follow();
        self.tool_jump = Some((id, true));
        self.cache = None;
        self.selection = None;
        self.follow.pause();
        true
    }

    /// Chat's "jump to latest": a round button over the foot of the conversation, only while the
    /// view does not follow; a dot on it once newer messages arrived.
    /// The round "jump to latest" button shows: Chat's conversation, scrolled back, tall enough.
    fn jump_shown(&self) -> bool {
        self.page == Page::Conversation && self.chat && !self.follow.active() && self.body.h >= JUMP + 24.0
    }

    /// The conversation's area where rows are drawn: the body without the foot the jump button
    /// keeps while it shows.
    pub(super) fn shown_body(&self) -> Rect {
        let body = self.body;
        Rect::new(body.x, body.y, body.w, (body.h - self.covered).max(0.0))
    }

    fn jump_button(&mut self, p: &mut Painter, pal: &Palette, m: &Model, visible: bool) {
        let newest = m.items.keys().next_back().copied();
        if self.follow.active() || !visible {
            self.seen = newest;
            return;
        }
        let body = self.body;
        if !self.jump_shown() {
            return;
        }
        let r = Rect::new((body.cx() - JUMP / 2.0).round(), body.bottom() - JUMP - 10.0, JUMP, JUMP);
        let hot = r.contains(self.mouse.0, self.mouse.1);
        let pressed = hot && self.pressed == Some(Action::Latest);
        let fill = if pressed {
            pal.press
        } else if hot {
            pal.hover
        } else {
            super::look::raised(pal)
        };
        p.shadow_with(r, JUMP / 2.0, pal.dark, 0.9);
        p.frame(r, JUMP / 2.0, fill, super::look::edge(pal));
        p.icon(mdshared_ui::glyph::DOWN, 15.0, r.cx(), r.cy() + 0.5, pal.text);
        // Before the view ever followed, nothing counts as new.
        if self.seen.is_some_and(|seen| newest > Some(seen)) {
            let dot = Rect::new(r.right() - 10.0, r.y + 1.0, 9.0, 9.0);
            p.rbox(dot, 4.5, pal.page);
            p.rbox(dot.inset(1.5), 3.0, pal.accent);
        }
        self.hits.push((r, Action::Latest));
    }

    fn button(&mut self, p: &mut Painter, pal: &Palette, r: Rect, label: &str, act: Action, selected: bool) {
        self.button_state(r, act, selected).background(p, pal, r);
        p.text_center(Face::Semibold, 12.0, r, label, if selected { pal.accent } else { pal.text });
    }

    pub(super) fn session_details_area(&self, area: Rect) -> Rect {
        let offset = 31.0 + self.session_tabs_extra;
        Rect::new(area.x, area.y + offset, area.w, (area.h - offset).max(0.0))
    }

    fn draw_session_tabs(&mut self, p: &mut Painter, pal: &Palette, row: Rect, m: &Model) {
        use super::chat::Side;
        use Page::{Conversation, Details, Tasks};
        let tabs = [
            Conversation,
            Tasks,
            Details(Side::Agents),
            Details(Side::Shells),
            Details(Side::Files),
            Details(Side::Outputs),
        ]
        .map(|page| {
            let side = match page {
                Conversation => return (page, "Conversation", None, false),
                Tasks => Side::Tasks,
                Details(side) => side,
            };
            let (name, count) = side.tab(m, self.file_count);
            let reserve = count.is_some() && (side == Side::Shells || row.w >= 365.0);
            (page, name, count, reserve)
        });
        // The proportions depend on labels and available width, so starting work doesn't move a tab.
        let needs =
            tabs.map(|(_, name, _, reserve)| p.measure(Face::Semibold, 12.0, name) + if reserve { 29.0 } else { 4.0 });
        let need = needs.iter().sum::<f32>();
        let widths = needs.map(|want| row.w * want / need);
        let tabs = tabs.map(|(page, name, count, reserve)| {
            let count = count.filter(|c| c.running > 0 || (reserve && row.w >= need - 5.0));
            (page, Segment::new(p, name, count))
        });
        // Allow one device pixel of headroom before switching back at a resize boundary.
        let margin = if self.session_tabs_flex { p.px() } else { 0.0 };
        self.session_tabs_flex = tabs
            .iter()
            .zip(widths)
            .any(|((_, segment), width)| segment.running() && segment.width() + margin > width - 2.0);
        let rects = if self.session_tabs_flex {
            wrapped_rects(row, p.px(), &tabs)
        } else {
            let mut x = row.x;
            widths
                .map(|width| {
                    let r = Rect::new(x, row.y, (width - 2.0).max(1.0), row.h);
                    x += width;
                    r
                })
                .to_vec()
        };
        self.session_tabs_extra = rects.last().unwrap().y - row.y;
        for ((page, segment), r) in tabs.into_iter().zip(rects) {
            let state = self.button_state(r, Action::Page(page), page == self.page);
            segment.draw(p, pal, r, state);
        }
    }

    fn button_state(&mut self, r: Rect, act: Action, selected: bool) -> State {
        let hot = r.contains(self.mouse.0, self.mouse.1);
        let pressed = self.pressed.as_ref() == Some(&act);
        self.hits.push((r, act));
        State { selected, hot, pressed }
    }

    pub(super) fn overlay_bounds(window: Rect) -> Rect {
        Rect::new(window.x + window.w * 0.065, window.y + window.h * 0.07, window.w * 0.87, window.h * 0.86)
    }

    pub fn draw_overlay(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        window: Rect,
        m: &Model,
        mouse: (f32, f32),
        radius: f32,
    ) {
        let Some(overlay) = &mut self.overlay else { return };
        self.mouse = mouse;
        self.hits.clear();
        let bounds = Self::overlay_bounds(window);
        overlay.bounds = bounds;
        p.frame(bounds, radius, pal.popup, pal.popup_line);
        let frame = Rect::new(bounds.x + 14.0, bounds.y + 13.0, (bounds.w - 28.0).max(1.0), (bounds.h - 66.0).max(1.0));
        if let Some(image) = &overlay.image {
            paint_image(p, image, frame, 4.0, true);
        } else {
            let hint = m.picture_failed(overlay.id, overlay.index, true).unwrap_or("Loading picture…");
            p.text_center(Face::Ui, 14.0, frame, m.error.as_deref().unwrap_or(hint), pal.muted);
        }
        let y = bounds.bottom() - 41.0;
        let open = Rect::new(bounds.x + 14.0, y, 164.0, 29.0);
        let close = Rect::new(bounds.right() - 86.0, y, 72.0, 29.0);
        self.hits.push((frame, Action::Close));
        self.button(p, pal, open, "Open in system viewer", Action::Open, false);
        self.button(p, pal, close, "Close", Action::Close, false);
        self.draw_steps(p, pal, frame, open, close);
    }

    pub fn overlay_open(&self) -> bool {
        self.overlay.is_some()
    }
    pub(super) fn hide_conversation(&mut self) {
        self.jump.visible = false;
        self.working_visible = false;
        self.busy_visible = false;
        self.chat_scroll_wake = None;
        self.conversation_visibility = Visibility::default();
        self.markdown_visibility = Visibility::default();
    }

    pub fn animating(&self) -> bool {
        (self.motion.moving() || self.busy_visible || !self.chat && self.scroll_deadline().is_some())
            && !self.overlay_open()
    }

    pub(super) fn hold_scroll_until(&mut self, start: Instant) {
        self.chat_scroll_wake = Some(self.chat_scroll_wake.map_or(start, |at| at.min(start)));
    }

    /// A minimized window may not paint after this tick. Consume both the
    /// start and the end of a scrollbar fade before timers are armed again.
    pub(super) fn scroll_tick(&mut self, now: Instant) -> bool {
        let wake = self.chat_scroll_wake.take_if(|at| *at <= now).is_some();
        let conversation = self.conversation_visibility.expire(now);
        let markdown = self.markdown_visibility.expire(now);
        let find = self.take_find_wake(now);
        wake || conversation || markdown || find
    }

    pub fn scroll_deadline(&self) -> Option<Instant> {
        [
            self.chat_scroll_wake,
            self.conversation_visibility.deadline(),
            self.markdown_visibility.deadline(),
            self.find_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

fn paint_image(p: &mut Painter, im: &Image, frame: Rect, radius: f32, enlarge: bool) {
    let scale = (frame.w / im.width as f32).min(frame.h / im.height as f32);
    let scale = if enlarge { scale } else { scale.min(1.0 / p.scale) };
    let (w, h) = (im.width as f32 * scale, im.height as f32 * scale);
    p.image(
        &im.rgba,
        im.width,
        im.height,
        Rect::new(frame.x + (frame.w - w) * 0.5, frame.y + (frame.h - h) * 0.5, w, h),
        radius,
        1.0,
    );
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (w, h) = (a.right().min(b.right()) - x, a.bottom().min(b.bottom()) - y);
    (w > 0.0 && h > 0.0).then(|| Rect::new(x, y, w, h))
}
