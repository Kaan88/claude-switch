//! Shared Chat/Session projection. Stable row identities preserve the reader's scroll anchor.
use std::collections::{BTreeMap, BTreeSet};

use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind, ToolCard, ToolState, timestamp_ms};
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::theme::Palette;

use super::super::links::{Files, NamedFile};
use super::super::model::{Group, Model, TaskState};
use super::super::outputs::{Destination, Output};
use super::super::preview::Preview;
use super::super::text::TextLayout;
use super::grid::{Grid, Look};
use mdshared_ui::termview::Metrics;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Id {
    Message(ItemId),
    Tool(ItemId),
    Group(ItemId),
    Files(ItemId),
    Outputs(ItemId),
    Task(usize),
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Style {
    Prompt,
    Answer,
    /// One call, or a notice: a line of its own, or a step of an open run.
    Tool,
    /// A run of calls: one line in words that opens into its steps.
    Group,
    /// A file edit: its path and counts, opening into the diff.
    Edit,
    Files,
    Card,
}

/// What a call was, for the words of a run and a step's icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Command,
    Read,
    Search,
    Web,
    Agent,
    Tasks,
    Edit,
    Thought,
    /// A Code Mode script; the calls it makes have rows of their own.
    Code,
    Other,
}

impl Kind {
    pub fn icon(self) -> &'static str {
        use mdshared_ui::glyph;
        match self {
            Kind::Command => crate::view::look::TERMINAL,
            Kind::Read => glyph::DOC,
            Kind::Search => glyph::SEARCH,
            Kind::Web => glyph::GLOBE,
            Kind::Agent => crate::view::look::AGENT,
            Kind::Tasks => glyph::TASK,
            Kind::Edit => glyph::EDIT,
            Kind::Thought => glyph::INFO,
            Kind::Code | Kind::Other => glyph::SLIDERS,
        }
    }
}

/// How a call reads: what it did, what it is doing, and what it waits to do.
struct Words {
    kind: Kind,
    done: String,
    doing: String,
    base: String,
    /// Its target is a command, a path or a pattern: set in the mono face on a step.
    mono: bool,
    /// The words say it all: no target after them.
    bare: bool,
}

fn words(name: &str) -> Words {
    let w = |kind, done: &str, doing: &str, base: &str, mono| Words {
        kind,
        done: done.into(),
        doing: doing.into(),
        base: base.into(),
        mono,
        bare: false,
    };
    match name {
        "Bash" | "PowerShell" => w(Kind::Command, "Ran", "Running", "run", true),
        "REPL" => w(Kind::Code, "Ran code", "Running code", "run code", false),
        "Read" | "NotebookRead" => w(Kind::Read, "Read", "Reading", "read", true),
        "Grep" => w(Kind::Search, "Searched for", "Searching for", "search for", true),
        "Glob" => w(Kind::Search, "Listed", "Listing", "list", true),
        "WebFetch" => w(Kind::Web, "Fetched", "Fetching", "fetch", false),
        "WebSearch" => w(Kind::Web, "Searched the web for", "Searching the web for", "search the web for", false),
        "WebResearch" => {
            w(Kind::Web, "Researched the web for", "Researching the web for", "research the web for", false)
        }
        "Agent" | "Task" => w(Kind::Agent, "Agent", "Agent", "start agent", false),
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "mcp__ccd_turn__update_plan" => Words {
            bare: true,
            ..w(Kind::Tasks, "Updated the task list", "Updating the task list", "update the task list", false)
        },
        "Edit" | "MultiEdit" | "NotebookEdit" => w(Kind::Edit, "Edited", "Editing", "edit", true),
        "Write" => w(Kind::Edit, "Wrote", "Writing", "write", true),
        "AskUserQuestion" => {
            Words { bare: true, ..w(Kind::Other, "Asked a question", "Asking a question", "ask a question", false) }
        }
        _ => {
            let name = one_line(name, 160);
            w(Kind::Other, &name, &name, &format!("use {name}"), false)
        }
    }
}

/// "Ran a command, read 3 files, searched the code": what a run of calls did, by kind, in the
/// order the kinds first came.
fn summary(kinds: &[Kind]) -> String {
    let only_tasks = kinds.iter().all(|k| *k == Kind::Tasks);
    let mut parts: Vec<String> = Vec::new();
    let mut seen: Vec<Kind> = Vec::new();
    for &kind in kinds {
        // The task list has the panel; beside other work it is not worth a word here. Nor is a
        // thought beside the calls it led to, nor Code Mode's script beside the calls it made.
        let small = |k: &Kind| matches!(k, Kind::Tasks | Kind::Thought | Kind::Code);
        let aside = small(&kind) && !only_tasks;
        if seen.contains(&kind) || aside && !kinds.iter().all(small) {
            continue;
        }
        seen.push(kind);
        let n = kinds.iter().filter(|k| **k == kind).count();
        parts.push(match (kind, n) {
            (Kind::Command, 1) => "ran a command".into(),
            (Kind::Command, n) => format!("ran {n} commands"),
            (Kind::Read, 1) => "read a file".into(),
            (Kind::Read, n) => format!("read {n} files"),
            (Kind::Search, 1) => "searched the code".into(),
            (Kind::Search, n) => format!("searched the code {n} times"),
            (Kind::Web, 1) => "looked at a web page".into(),
            (Kind::Web, n) => format!("looked at {n} web pages"),
            (Kind::Agent, 1) => "ran an agent".into(),
            (Kind::Agent, n) => format!("ran {n} agents"),
            (Kind::Edit, 1) => "edited a file".into(),
            (Kind::Edit, n) => format!("edited {n} files"),
            (Kind::Tasks, _) => "updated the task list".into(),
            (Kind::Thought, _) => "thought".into(),
            (Kind::Code, _) => "ran code".into(),
            (Kind::Other, 1) => "used a tool".into(),
            (Kind::Other, n) => format!("used {n} tools"),
        });
    }
    let mut text = parts.join(", ");
    if let Some(first) = text.chars().next() {
        text = first.to_uppercase().collect::<String>() + &text[first.len_utf8()..];
    }
    text
}

/// A part of a group of tool calls as the conversation shows it.
pub(super) enum Part<'a> {
    /// Calls (and thoughts) said in one line; a single call reads as itself.
    Run(&'a [ItemId]),
    /// A row of its own: a file edit, a plan, what a slash or shell command printed.
    Solo(&'a [ItemId]),
}

impl Part<'_> {
    pub(super) fn group_start(&self) -> Option<ItemId> {
        match self {
            Part::Run(run) if run.len() > 1 => run.first().copied(),
            _ => None,
        }
    }
}

/// Resolve an anchor or jump against the same runs the current layout uses.
pub(super) fn tool_part(model: &Model, id: ItemId) -> Option<Part<'_>> {
    let ids = model.groups.iter().find_map(|group| match group {
        Group::Tools(ids) if ids.binary_search(&id).is_ok() => Some(ids),
        _ => None,
    })?;
    parts(model, ids).into_iter().find(|part| match part {
        Part::Run(run) | Part::Solo(run) => run.contains(&id),
    })
}

/// Splits a group of tool calls into runs and the rows that stand alone between them.
pub(super) fn parts<'a>(model: &Model, ids: &'a [ItemId]) -> Vec<Part<'a>> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, id) in ids.iter().enumerate() {
        // A call that is not loaded (it cannot be, in a group) would only be skipped when drawn.
        if model.items.get(id).is_some_and(|item| {
            solo(item)
                || model.native_children.is_some()
                    && matches!(&item.kind, ItemKind::Tool { name, .. } if matches!(name.as_str(), "Agent" | "Task"))
        }) {
            if start < i {
                out.push(Part::Run(&ids[start..i]));
            }
            out.push(Part::Solo(&ids[i..=i]));
            start = i + 1;
        }
    }
    if start < ids.len() {
        out.push(Part::Run(&ids[start..]));
    }
    out
}

/// The call is a row of its own: an edit that went through (or waits), a plan, and what a slash
/// command or a shell-mode command printed, which keep their open output.
fn solo(item: &Item) -> bool {
    match &item.kind {
        ItemKind::Tool { card: Some(ToolCard::Edit { .. }), state, denial, .. } => {
            *state != ToolState::Failed && denial.is_none()
        }
        ItemKind::Tool { card: Some(ToolCard::Plan(_) | ToolCard::Output { .. }), .. } => true,
        _ => false,
    }
}

/// The row starts open and a click folds it: longer output of a slash or shell-mode command.
pub(super) fn starts_open(item: &Item) -> bool {
    matches!(&item.kind, ItemKind::Tool { card: Some(ToolCard::Output { text, .. }), summary, file_path, .. }
        if !text.trim().is_empty() && !(file_path.is_none() && summary.is_empty() && one_liner(text)))
}

/// One line of a diff: its number in the file (the old file's for a removed line), its sign and
/// its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DiffLine {
    pub number: Option<usize>,
    pub sign: char,
}

/// A hunk's first line in the diff is marked so a gap can be drawn before it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Diff {
    pub lines: Vec<DiffLine>,
    /// Where hunks after the first begin.
    pub breaks: Vec<usize>,
    /// Lines of the patch that are not shown.
    pub more: usize,
}

/// The most lines an open diff shows.
const DIFF_LINES: usize = 60;

/// An edit's diff: from the patch Claude Code recorded with the result when there is one (line
/// numbers, lines around the change), else the changed lines alone. Returns the lines' text too.
fn diff_of(card: &ToolCard) -> (Diff, Vec<String>) {
    let ToolCard::Edit { added, removed, lines, .. } = card else { return Default::default() };
    let patch = card.hunks();
    let mut diff = Diff::default();
    let mut texts = Vec::new();
    if patch.is_empty() {
        // The reader's preview: "− old" and "+ new", at most ten of each.
        for line in lines.iter().take(DIFF_LINES) {
            let mut chars = line.chars();
            let sign = if chars.next() == Some('+') { '+' } else { '-' };
            let text = chars.as_str();
            texts.push(text.strip_prefix(' ').unwrap_or(text).to_owned());
            diff.lines.push(DiffLine { number: None, sign });
        }
        diff.more = (added + removed).saturating_sub(diff.lines.len());
        return (diff, texts);
    }
    for hunk in patch {
        if !diff.lines.is_empty() {
            diff.breaks.push(diff.lines.len());
        }
        let (mut old, mut new) = (hunk.old_start, hunk.new_start);
        for line in &hunk.lines {
            let sign = line.chars().next().unwrap_or(' ');
            let number = if sign == '-' { old } else { new };
            old += usize::from(sign != '+');
            new += usize::from(sign != '-');
            if diff.lines.len() < DIFF_LINES {
                texts.push(line[sign.len_utf8()..].to_owned());
                diff.lines.push(DiffLine { number: Some(number), sign });
            } else {
                diff.more += 1;
            }
        }
        diff.more += hunk.more;
    }
    (diff, texts)
}

pub(super) const HEAD: f32 = 31.0;
/// A tool line in the Session view: low, so a run of calls reads as a quiet note.
pub(super) const TOOL_H: f32 = 22.0;
/// A tool line in Chat.
pub(super) const CHAT_TOOL_H: f32 = 26.0;
/// An edit's row: its path and counts.
pub(super) const EDIT_H: f32 = 34.0;
/// A step's text and an opened call's detail start this far in: past the timeline's icons.
pub(super) const STEP_INDENT: f32 = 26.0;
/// The padding of the box around an opened call's output.
pub(super) const BOX_PAD: (f32, f32) = (12.0, 8.0);
/// A diff's rows, as a multiple of its text's size.
pub(super) const DIFF_SPACING: f32 = 1.6;
/// Where a diff's text starts in its row, after the line number and the sign.
pub(super) const DIFF_TEXT: f32 = 66.0;

/// The height of a tool line.
pub(super) fn tool_h(chat: bool) -> f32 {
    if chat { CHAT_TOOL_H } else { TOOL_H }
}
/// A thumbnail's slot: a picture keeps its aspect within it, about 240 px on the long side.
pub(super) const THUMB_W: f32 = 240.0;
pub(super) const THUMB_H: f32 = 180.0;
const THUMB_GAP: f32 = 8.0;
/// One line of thumbnails: the slot, its caption and the gap below.
pub(super) const PIC: f32 = THUMB_H + 30.0;
pub(super) const CHIP_H: f32 = 26.0;
const INSET: f32 = 12.0;
/// A prompt bubble's padding: its text sits this far inside it.
const BUBBLE_PAD: f32 = 14.0;
const BUBBLE_TOP: f32 = 10.0;
const AFTER_TOOLS: f32 = 8.0;
/// A little more air between an answer and the tool lines under it.
const UNDER_ANSWER: f32 = 3.0;
/// The footer under a message in Chat: the button height and the room kept for the time and
/// buttons, whether the buttons show or not.
pub(super) const ACTION_H: f32 = 24.0;
pub(super) const ACTIONS_ROOM: f32 = ACTION_H + 8.0;

/// The buttons under a message in Chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Actions {
    /// "Rewind to here", as the right-click menu offers it: a prompt the CLI's rewind list shows.
    pub rewind: bool,
    /// The newest answer: its buttons always show; the others' while the pointer is over them.
    pub newest: bool,
    /// Branch: the message's turn has ended, so a copy cut there can go on
    /// (`Model::branch_cut`).
    pub branch: bool,
}

/// Which messages carry buttons in Chat, and which show a long paste as a card, worked out once
/// per layout.
#[derive(Default)]
pub(super) struct MessageActions {
    opencode: Option<BTreeSet<ItemId>>,
    /// Each OpenCode reply's decision about Magic Context tags, kept in the model.
    tag_slots: BTreeMap<ItemId, std::rc::Rc<super::super::preview::tags::Slot>>,
    /// Off in the Session view and in a subagent's transcript (its items are not the session's).
    pub on: bool,
    /// Rewind to here: Claude Code transcripts (and opt-in in-memory chats).
    pub rewind: bool,
    /// Native prompts can rewind at the same stable IDs used to branch.
    pub native_actions: bool,
    /// The newest answer: its buttons always show; the other answers' while the pointer is over them.
    pub newest: Option<ItemId>,
    /// The messages a branch can be made at.
    pub branch: BTreeSet<ItemId>,
    /// OpenCode supplies exact paste ranges on the prompt itself.
    inline_pastes: bool,
    /// The record of which parts of sent messages were pasted (`claude_switch_core::pastes`),
    /// and the session whose items are shown.
    pastes: Option<(String, std::sync::Arc<std::sync::Mutex<claude_switch_core::pastes::Records>>)>,
}

impl MessageActions {
    pub fn of(m: &Model, chat: bool) -> Self {
        if !chat {
            return Self::default();
        }
        let newest = newest_answer(&m.items);
        let opencode = m.is_memory().then(|| m.streaming.clone());
        let tag_slots = if m.is_memory() { m.tag_slots.clone() } else { BTreeMap::new() };
        if m.agent.is_some() {
            return Self { opencode, tag_slots, ..Self::default() };
        }
        let (rewind, branch) = if m.is_memory() {
            (false, BTreeSet::new())
        } else {
            (true, super::super::model::branch_points(&m.items, &m.chat).map(|(id, _)| id).collect())
        };
        Self {
            on: true,
            opencode,
            tag_slots,
            rewind,
            native_actions: false,
            newest,
            branch,
            inline_pastes: m.is_memory(),
            pastes: None,
        }
    }

    /// Opts the native pane into rewind and branch for its stored messages.
    pub fn with_memory_rewind(mut self, m: &Model, allow: bool) -> Self {
        if allow && m.is_memory() && self.on {
            self.rewind = true;
            self.native_actions = true;
            self.branch = m.items.keys().copied().filter(|id| m.native_branch(*id).is_some()).collect();
        }
        self
    }

    /// The same, with the record of pastes for the session `session` whose items are shown.
    pub fn with_pastes(
        mut self,
        records: Option<&std::sync::Arc<std::sync::Mutex<claude_switch_core::pastes::Records>>>,
        session: Option<&str>,
    ) -> Self {
        self.pastes =
            records.zip(session).map(|(records, session)| (session.to_owned(), std::sync::Arc::clone(records)));
        self
    }

    /// The parts of the message `id` (its text `text`) that Switch recorded as long pastes, in
    /// the order of the text; none when it recorded none.
    fn recorded(&self, id: &ItemId, text: &str) -> Vec<std::ops::Range<usize>> {
        let Some((session, records)) = &self.pastes else { return Vec::new() };
        let records = records.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        records
            .ranges(session, id.offset)
            .map_or_else(Vec::new, |ranges| claude_switch_core::pastes::valid(text, ranges))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Geometry {
    pub x: f32,
    pub w: f32,
    pub tx: f32,
    pub tw: f32,
    pub ty: f32,
}

impl Geometry {
    fn new(style: Style, w: f32, prompt_w: f32) -> Self {
        // One column: answers, tool lines and chips start at its left edge; only the user's
        // bubble is set apart, on the right.
        let (x, width, pad, ty) = match style {
            Style::Prompt => {
                let width = prompt_w.clamp(1.0, Self::prompt_max(w));
                (w - width, width, BUBBLE_PAD, BUBBLE_TOP)
            }
            Style::Answer => (0.0, w, 0.0, 0.0),
            // A tool row's text is placed when its row is made (`Rows::place_detail`).
            Style::Tool | Style::Group | Style::Edit => (0.0, w, 0.0, 0.0),
            Style::Files => (0.0, w, 0.0, 0.0),
            Style::Card => (0.0, w, INSET, HEAD),
        };
        let pad = pad.min(width * 0.20);
        Self { x, w: width, tx: x + pad, tw: (width - 2.0 * pad).max(1.0), ty }
    }

    fn prompt_max(w: f32) -> f32 {
        (w * 0.80).max(1.0)
    }
}

/// The height of a Files row's chips, nothing when it holds only pictures.
pub(super) fn chips_height(row: &Row) -> f32 {
    (row.files.len() + row.outputs.len()).checked_sub(1).map_or(0.0, |last| chip_rect(row.geo, last).bottom())
}

pub(super) fn chip_rect(geo: Geometry, index: usize) -> Rect {
    let columns = (geo.w / 158.0).floor().max(1.0) as usize;
    let slot = (geo.w / columns as f32).min(178.0);
    Rect::new(
        geo.x + (index % columns) as f32 * slot,
        (index / columns) as f32 * CHIP_H,
        (slot - 5.0).max(1.0),
        CHIP_H - 4.0,
    )
}

/// Thumbnails flow left to right in lines; `width` is the room for them.
pub(super) fn thumb_rect(width: f32, index: usize) -> Rect {
    let columns = ((width + THUMB_GAP) / (THUMB_W + THUMB_GAP)).floor().max(1.0) as usize;
    Rect::new(
        (index % columns) as f32 * (THUMB_W + THUMB_GAP),
        4.0 + (index / columns) as f32 * PIC,
        width.clamp(1.0, THUMB_W),
        THUMB_H,
    )
}

pub(super) fn thumbs_height(width: f32, count: usize) -> f32 {
    count.checked_sub(1).map_or(0.0, |last| thumb_rect(width, last).y - 4.0 + PIC)
}

/// The width a line of `count` thumbnails needs, at most `room`.
fn thumbs_width(room: f32, count: usize) -> f32 {
    let columns = ((room + THUMB_GAP) / (THUMB_W + THUMB_GAP)).floor().max(1.0);
    let n = (count as f32).min(columns);
    if count == 0 { 0.0 } else { (n * (THUMB_W + THUMB_GAP) - THUMB_GAP).min(room) }
}

/// A picture in the conversation, with its caption.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Thumb {
    pub id: ItemId,
    pub index: usize,
    pub caption: String,
}

fn thumbs(id: ItemId, count: usize, caption: impl Fn(usize) -> String) -> impl Iterator<Item = Thumb> {
    (0..count).map(move |index| Thumb { id, index, caption: caption(index) })
}

/// A long paste in a message the user sent, shown as a card (owner, 2026-12-13): its first line,
/// "Pasted text · 40 lines", and its text for the viewer. The first line and the count of lines
/// are made once, when the row is: a big paste is not counted again on each redraw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PasteCard {
    pub first: String,
    pub lines: usize,
    detail: String,
    /// Shared with the viewer, which Copy gives.
    pub text: std::sync::Arc<str>,
}

impl PasteCard {
    pub fn new(text: &str) -> Self {
        let (first, lines) = crate::view::chat::paste_summary(text);
        let detail = if lines > 1 { format!("Pasted text · {lines} lines") } else { "Pasted text".to_owned() };
        PasteCard { first: one_line(first, 200), lines, detail, text: std::sync::Arc::from(text) }
    }

    /// "Pasted text · 40 lines" under the first line.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// A paste card's size in a message's bubble, and the room under each.
pub(super) const PASTE_W: f32 = 280.0;
pub(super) const PASTE_H: f32 = 44.0;
pub(super) const PASTE_GAP: f32 = 6.0;

/// The height the cards of a message take above its text (with the gap under the last when there
/// is text under them).
pub(super) fn pastes_height(count: usize, text: bool) -> f32 {
    if count == 0 {
        return 0.0;
    }
    count as f32 * (PASTE_H + PASTE_GAP) - if text { 0.0 } else { PASTE_GAP }
}

/// What the user typed around the pastes of a message: `text` without the `pastes` ranges and
/// the line breaks Claude Code puts between typed text and a paste, a paragraph between two
/// typed parts.
pub(super) fn typed_text(text: &str, pastes: &[std::ops::Range<usize>]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut at = 0;
    for range in pastes {
        let Some(before) = text.get(at..range.start).filter(|_| range.start <= range.end && range.end <= text.len())
        else {
            break;
        };
        parts.push(before.trim_end_matches('\n'));
        at = range.end;
    }
    let rest = text.get(at..).unwrap_or("");
    parts.push(rest.trim_start_matches('\n'));
    let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join("\n\n")
}

/// The summary a compaction left, kept with its row also while that is closed and has no body:
/// for Copy message, and for find. Its text as an open row shows it is read once, when find asks.
pub(super) struct Summary {
    raw: String,
    text: std::cell::OnceCell<String>,
}

impl Summary {
    fn text(&self) -> &str {
        self.text.get_or_init(|| Preview::text_of(&self.raw))
    }
}

pub(super) struct Row {
    pub target_file: Option<NamedFile>,
    pub id: Id,
    pub style: Style,
    pub geo: Geometry,
    pub top: f32,
    pub h: f32,
    pub title: String,
    pub stamp: String,
    pub body: Option<Body>,
    /// A sent message's long pastes, as cards above its text.
    pub pastes: Vec<PasteCard>,
    /// What Copy gives for a message whose text is not all shown (its pastes are cards).
    pub source: Option<String>,
    pub summary: Option<std::rc::Rc<Summary>>,
    pub pictures: Vec<Thumb>,
    pub files: Vec<NamedFile>,
    pub outputs: Vec<Output>,
    pub background: bool,
    pub target: String,
    pub duration: String,
    pub command_start: Option<i64>,
    pub open: bool,
    pub agent: Option<String>,
    pub tone: Tone,
    /// A folded group that holds the call the CLI offers to run in the background.
    pub offer: bool,
    /// What the call was: a step's icon.
    pub kind: Kind,
    /// A step of an open run, on its timeline: whether it is the first and the last.
    pub step: Option<(bool, bool)>,
    /// The target is a command, a path or a pattern.
    pub mono: bool,
    /// The call runs (or waits to): its line is in the text colour.
    pub running: bool,
    /// The detail is command output or the like: drawn in a box.
    pub boxed: bool,
    /// The height of the row's first line.
    pub head: f32,
    /// An edit's lines added and removed, and its diff when open.
    pub counts: (usize, usize),
    pub diff: Diff,
    /// The buttons under a message (Chat only).
    pub actions: Option<Actions>,
    /// Unix seconds from the message's transcript record (Chat only).
    pub message_time: Option<i64>,
}

impl Row {
    /// Read the clock at paint time. A long command can go minutes without a row rebuild.
    pub(super) fn elapsed(&self) -> std::borrow::Cow<'_, str> {
        if let Some(start) = self.command_start {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
                as i64;
            return mdshared_app::fmt::duration(now.saturating_sub(start).max(0) as u64 / 1000).into();
        }
        self.duration.as_str().into()
    }

    /// What Copy gives for the row's message: all of it, its pastes too.
    pub fn copy_source(&self) -> Option<&str> {
        let summary = self.summary.as_ref().map(|s| s.raw.as_str());
        self.source.as_deref().or(summary).or_else(|| self.body.as_ref().map(Body::copy_text))
    }

    /// A summary whose text is not shown: a match in it opens it (`find`).
    pub(super) fn closed_summary(&self) -> bool {
        self.summary.is_some() && !self.open
    }

    /// The row's text, or what a closed summary shows when it is open.
    fn find_text(&self) -> &str {
        match (&self.body, &self.summary) {
            (Some(body), _) => body.text(),
            (None, Some(summary)) => summary.text(),
            (None, None) => "",
        }
    }

    /// The text Find searches in a message whose long pastes are cards: what it shows, then each
    /// paste's text with a line break before it, as each character's place in that text. Read in
    /// place: a big paste is not copied to be searched.
    pub(super) fn find_chars(&self) -> impl Iterator<Item = (usize, char)> + '_ {
        let shown = self.find_text();
        let cards = self.pastes.iter().scan(shown.len(), |at, card| {
            let start = *at + 1;
            *at = start + card.text.len();
            Some((start, card))
        });
        let cards = cards.flat_map(|(start, card)| {
            std::iter::once((start - 1, '\n')).chain(card.text.char_indices().map(move |(at, c)| (start + at, c)))
        });
        shown.char_indices().chain(cards)
    }

    /// The length in bytes of the text Find searches in the row ([`Row::find_chars`]).
    pub(super) fn find_len(&self) -> usize {
        self.find_text().len() + self.pastes.iter().map(|card| 1 + card.text.len()).sum::<usize>()
    }

    pub fn footer_step(&self) -> f32 {
        // Prompt and answer frames both end at the right edge of the reading column.
        if self.actions.is_some() && self.message_time.is_some() && self.geo.x + self.geo.w < 220.0 {
            ACTION_H
        } else {
            0.0
        }
    }

    pub fn footer_room(&self) -> f32 {
        if self.actions.is_some() || self.message_time.is_some() { ACTIONS_ROOM + self.footer_step() } else { 0.0 }
    }

    /// The end of the whole row, including any footer outside the message body.
    pub fn bottom(&self) -> f32 {
        self.top + self.h + self.footer_room()
    }
}

/// Reuse unchanged shaping across appends and prepended history.
pub(super) struct Body {
    raw: String,
    kind: BodyKind,
    width: f32,
    layout: Layout,
    pub files: Files,
    /// What Copy gives when it is not `raw`: an OpenCode reply without the tags it hides.
    copy: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyKind {
    Plain,
    /// The user's message, in its bubble.
    Prompt,
    Markdown,
    OpenCode(bool),
    Mono,
    Shell,
    /// A diff's lines: mono, in the text colour, wrapped at the column.
    Diff,
    /// What a slash or shell-mode command printed, with its colour codes: drawn as the terminal
    /// draws it ([`Grid`]).
    Grid,
}

enum Layout {
    Plain(Box<TextLayout>),
    Markdown(Box<Preview>),
    Grid(Box<Grid>),
}

impl Body {
    /// The source: Markdown for an answer, the literal text otherwise (with its escape
    /// sequences, for command output: [`text`](Self::text) is what it shows).
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// What Copy gives for the whole message.
    fn copy_text(&self) -> &str {
        self.copy.as_deref().unwrap_or(&self.raw)
    }

    pub fn text(&self) -> &str {
        match &self.layout {
            Layout::Plain(_) => &self.raw,
            Layout::Markdown(t) => t.text(),
            Layout::Grid(g) => g.text(),
        }
    }

    /// The bytes selected from this row, excluding synthetic header space.
    pub fn copy_range(&self, range: std::ops::Range<usize>) -> String {
        match &self.layout {
            Layout::Markdown(t) => t.copy_range(range),
            _ => self.text()[range].to_owned(),
        }
    }

    /// Where each line of a diff's text lies (top, bottom), wrapped continuations included.
    pub fn line_spans(&self) -> Vec<(f32, f32)> {
        match &self.layout {
            Layout::Plain(t) => t.paragraph_spans(&self.raw),
            _ => Vec::new(),
        }
    }

    pub(super) fn preview(&self) -> Option<&Preview> {
        match &self.layout {
            Layout::Markdown(t) => Some(t.as_ref()),
            _ => None,
        }
    }

    /// A message's code blocks, relative to the text's top.
    pub fn code_blocks(&self) -> impl Iterator<Item = crate::view::preview::CodeBlock<'_>> {
        self.preview().into_iter().flat_map(Preview::code_blocks)
    }

    pub fn height(&self) -> f32 {
        match &self.layout {
            Layout::Plain(t) => t.height(),
            Layout::Markdown(t) => t.height(),
            Layout::Grid(g) => g.height(),
        }
    }

    fn used_width(&self) -> f32 {
        match &self.layout {
            Layout::Plain(t) => t.width(),
            // An answer's is the width it was given; a sent message's is narrowed to its lines.
            Layout::Markdown(t) => t.width(),
            Layout::Grid(g) => g.width(),
        }
    }

    pub fn point(&self, x: f32, y: f32) -> (usize, Option<&str>) {
        match &self.layout {
            Layout::Plain(t) => (t.at(x, y), t.link(x, y)),
            Layout::Markdown(t) => t.point(x, y),
            Layout::Grid(g) => (g.at(x, y), None),
        }
    }

    /// The colour of the box behind command output drawn as the terminal draws it: the
    /// terminal's background. `None` for any other body.
    pub fn grid_background(&self, look: &Look, pal: &Palette) -> Option<mdshared_ui::gfx::Rgb> {
        matches!(self.layout, Layout::Grid(_)).then(|| look.scheme(pal).background)
    }

    /// The rectangles `range` of [`text`](Self::text) covers, from the text's top left corner.
    pub fn text_rects(&self, range: std::ops::Range<usize>) -> Vec<Rect> {
        match &self.layout {
            Layout::Plain(t) => t.rects(range),
            Layout::Markdown(t) => t.text_rects(range),
            Layout::Grid(g) => g.rects(range),
        }
    }

    pub fn draw(
        &self,
        p: &mut Painter,
        area: Rect,
        clip: Rect,
        selection: Option<std::ops::Range<usize>>,
        pal: &Palette,
        look: &mut Look,
    ) {
        match &self.layout {
            Layout::Plain(t) => t.draw(p, area.x, area.y, selection, pal),
            Layout::Markdown(t) => t.draw(p, area, clip, selection, pal),
            Layout::Grid(g) => g.draw(p, (area.x, area.y), clip, selection, pal, look),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Tone {
    Normal,
    Accent,
    Muted,
    Warning,
}

pub(super) struct Rows<'a> {
    pub previous: BTreeMap<Id, Body>,
    /// The summaries of the layout before, so that find reads each once.
    pub summaries: BTreeMap<Id, std::rc::Rc<Summary>>,
    pub list: Vec<Row>,
    pub end: f32,
    pub width: f32,
    pub scale: f32,
    pub pal: &'a Palette,
    pub chat: bool,
    /// The running shell call the CLI offers to move to the background.
    pub offer: Option<ItemId>,
    /// The pending call a card asks about: it has not started, it waits for the answer.
    pub awaiting: Option<ItemId>,
    /// Which messages carry buttons (Chat only).
    pub actions: MessageActions,
    /// The cells command output is drawn in ([`Grid`]).
    pub cells: Metrics,
    /// Where the "Unread since" line goes (`unread`), and where it went.
    pub unread: super::unread::Marker,
}

/// Only the latest answer keeps its buttons visible without hovering.
fn newest_answer(items: &BTreeMap<ItemId, Item>) -> Option<ItemId> {
    items
        .iter()
        .rev()
        .find_map(|(&id, item)| matches!(item.kind, ItemKind::Assistant { thought: false, .. }).then_some(id))
}

impl Rows<'_> {
    fn shape(&mut self, id: &Id, raw: &str, width: f32, kind: BodyKind, files: Option<&Files>) -> Body {
        if let Some(body) = self.previous.remove(id)
            && body.kind == kind
            // Command output is laid out by whole cells: a width with as many keeps it.
            && (body.width == width || kind == BodyKind::Grid && same_cols(&body, self.cells, width))
            && body.raw == raw
            && files.map_or(body.files.is_empty(), |f| *f == body.files)
        {
            return body;
        }
        let size = match kind {
            BodyKind::Prompt if self.chat => 15.0,
            _ if self.chat => 16.0,
            _ => 14.0,
        };
        let empty = Files::new();
        // Tool details (diffs, command output) are read on demand: muted, like their row.
        let quiet = Palette { text: self.pal.muted, ..*self.pal };
        if kind == BodyKind::Grid {
            let layout = Layout::Grid(Box::new(Grid::new(raw, self.cells, width)));
            return Body { raw: raw.to_owned(), kind, width, layout, files: Files::new(), copy: None };
        }
        // A message the user sent with Markdown in it, rendered as answers are;
        // `raw` stays what was sent, for Copy, Branch and every comparison.
        if kind == BodyKind::Prompt
            && self.chat
            && let Some(sent) = Preview::sent(
                raw,
                self.pal,
                crate::view::look::bubble(self.pal),
                self.scale,
                width,
                size,
                Some(files.unwrap_or(&empty)),
            )
        {
            let layout = Layout::Markdown(Box::new(sent));
            return Body {
                raw: raw.to_owned(),
                kind,
                width,
                layout,
                files: files.cloned().unwrap_or_default(),
                copy: None,
            };
        }
        let layout = if matches!(kind, BodyKind::Markdown | BodyKind::OpenCode(_)) {
            // In the conversation a fenced block has a header: the language and Copy.
            Layout::Markdown(Box::new(Preview::with_code_headers(
                raw,
                self.pal,
                self.scale,
                width,
                size,
                Some(files.unwrap_or(&empty)),
                match (kind, id) {
                    (BodyKind::OpenCode(_), Id::Message(item) | Id::Tool(item)) => {
                        self.actions.tag_slots.get(item).map(|s| &**s)
                    }
                    _ => None,
                },
            )))
        } else {
            let mono = matches!(kind, BodyKind::Mono | BodyKind::Shell | BodyKind::Diff);
            if kind == BodyKind::Diff {
                // Wrapped at the column (a long word or URL breaks anywhere), and spaced as rows.
                let layout = TextLayout::spaced(raw, self.pal, self.scale, width, 12.0, DIFF_SPACING);
                let files = files.cloned().unwrap_or_default();
                return Body {
                    raw: raw.to_owned(),
                    kind,
                    width,
                    layout: Layout::Plain(Box::new(layout)),
                    files,
                    copy: None,
                };
            }
            Layout::Plain(Box::new(TextLayout::new(
                raw,
                if mono { &quiet } else { self.pal },
                self.scale,
                width,
                if mono { 12.0 } else { size },
                // A command's text and result link what resolved for its row (its folders) and
                // web addresses, as other rows do.
                Some(files.unwrap_or(&empty)),
                mono,
            )))
        };
        // An OpenCode reply copies as shown: without the tags its drawing hides.
        let copy = match (&layout, kind) {
            (Layout::Markdown(p), BodyKind::OpenCode(_)) => p.copy_all(),
            _ => None,
        };
        Body { raw: raw.to_owned(), kind, width, layout, files: files.cloned().unwrap_or_default(), copy }
    }

    fn row(&self, id: Id, style: Style) -> Row {
        Row {
            id,
            style,
            geo: Geometry::new(style, self.width, Geometry::prompt_max(self.width)),
            top: self.end,
            h: 0.0,
            title: String::new(),
            target_file: None,
            stamp: String::new(),
            body: None,
            pastes: Vec::new(),
            source: None,
            summary: None,
            pictures: Vec::new(),
            files: Vec::new(),
            outputs: Vec::new(),
            background: false,
            target: String::new(),
            duration: String::new(),
            command_start: None,
            open: false,
            agent: None,
            tone: Tone::Normal,
            offer: false,
            kind: Kind::Other,
            step: None,
            mono: false,
            running: false,
            boxed: false,
            head: 0.0,
            counts: (0, 0),
            diff: Diff::default(),
            actions: None,
            message_time: None,
        }
    }

    fn put(&mut self, mut row: Row) {
        // Tool lines sit close together; an answer before them and whatever follows them get a
        // little air.
        let tool = |style| matches!(style, Style::Tool | Style::Group | Style::Edit);
        match (self.list.last().map(|last| last.style), tool(row.style)) {
            (Some(Style::Answer), true) => self.end += UNDER_ANSWER,
            (Some(last), false) if tool(last) => self.end += AFTER_TOOLS,
            _ => {}
        }
        if let Some(id) = self.unread.here(&row) {
            self.unread.at = Some((id, self.end));
            self.end += super::unread::UNREAD_H;
        }
        row.top = self.end;
        let pictures = row.pictures.len();
        if row.style == Style::Prompt {
            let room = Geometry::prompt_max(self.width) - 2.0 * BUBBLE_PAD;
            let cards = if row.pastes.is_empty() { 0.0 } else { PASTE_W.min(room) };
            let used = row.body.as_ref().map_or(0.0, Body::used_width).max(thumbs_width(room, pictures)).max(cards);
            row.geo = Geometry::new(row.style, self.width, (used + 2.0 * BUBBLE_PAD + 1.0).max(40.0));
            // The text starts under the cards: selection, find and painting all go from `ty`.
            row.geo.ty += pastes_height(row.pastes.len(), row.body.is_some() || pictures > 0);
        }
        let content = row.body.as_ref().map_or(0.0, Body::height) + thumbs_height(row.geo.tw, pictures);
        let (h, gap) = match row.style {
            Style::Prompt => (row.geo.ty + content + BUBBLE_TOP, 18.0),
            Style::Answer => (content.max(19.0), 7.0),
            Style::Tool | Style::Edit if row.open && (row.body.is_some() || pictures > 0 || row.agent.is_some()) => {
                let pad = if row.boxed || row.style == Style::Edit { BOX_PAD.1 } else { 2.0 };
                let more = if row.diff.more > 0 { 20.0 } else { 0.0 };
                let chip = if row.agent.is_some() { CHIP_H } else { 0.0 };
                (row.geo.ty + content + pad + more + chip + 4.0, if row.step.is_some() { 0.0 } else { 4.0 })
            }
            // Steps of a run follow each other on its timeline without a gap.
            Style::Tool if row.step.is_some() => (row.head, 0.0),
            Style::Tool | Style::Group | Style::Edit => (row.head, 4.0),
            Style::Files => (chips_height(&row) + thumbs_height(row.geo.w, pictures) + 3.0, 12.0),
            Style::Card => (HEAD + content + 12.0, 7.0),
        };
        row.h = h;
        let gap = if row.footer_room() > 0.0 { f32::min(gap, 10.0) } else { gap };
        self.end = row.bottom() + gap;
        self.list.push(row);
    }

    fn card(&mut self, id: Id, title: &str, stamp: &str, text: &str, tone: Tone, files: Option<&Files>) -> Row {
        let mut row = self.row(id, Style::Card);
        row.title = title.into();
        row.stamp = stamp.into();
        row.tone = tone;
        row.body = (!text.is_empty()).then(|| self.shape(&row.id, text, row.geo.tw, BodyKind::Plain, files));
        row
    }

    pub fn empty(&mut self, title: &str, hint: &str) {
        let row = self.card(Id::Empty, title, "", hint, Tone::Muted, None);
        self.put(row);
    }

    pub fn conversation(
        &mut self,
        m: &Model,
        expanded: &BTreeSet<ItemId>,
        tool_expanded: &BTreeSet<ItemId>,
        hidden: Option<[ItemId; 2]>,
    ) {
        let hidden = hidden.filter(|_| self.chat && m.agent.is_none());
        let mut writes = TurnFiles::default();
        let backgrounds = m.shells.iter().map(|shell| shell.tool).collect::<BTreeSet<_>>();
        let mut cards = output_cards(&m.items, &m.outputs);
        for group in &m.groups {
            let ids = match group {
                Group::One(id) => std::slice::from_ref(id),
                Group::Tools(ids) => ids.as_slice(),
            };
            for &id in ids {
                let Some(item) = m.items.get(&id) else { continue };
                if matches!(item.kind, ItemKind::Prompt { synthetic: false, queued: false, .. }) {
                    self.put_files(&mut writes);
                }
                writes.observe(id, item, m.files.get(&id));
            }
            let line = Line { step: None, open: false, background: false };
            match group {
                Group::One(id) => {
                    if let Some(item) = m.items.get(id) {
                        let hide_prompt = hidden.is_some_and(|pair| pair[0] == *id)
                            && matches!(&item.kind, ItemKind::Prompt { text, pictures, .. } if text == "/rename" && pictures.is_empty());
                        if !hide_prompt {
                            let line = Line { open: tool_expanded.contains(id), ..line };
                            self.item(*id, item, line, m.files.get(id));
                        }
                    }
                }
                Group::Tools(ids) => {
                    for part in parts(m, ids) {
                        if matches!(part, Part::Solo([id]) if hidden.is_some_and(|pair| pair[1] == *id)) {
                            continue;
                        }
                        let (run, alone) = match part {
                            Part::Solo(one) => (one, true),
                            Part::Run(run) => (run, run.len() == 1),
                        };
                        let shown = alone || self.run(m, run, expanded);
                        self.unread.in_run = !alone;
                        let last = run.len() - 1;
                        for (n, &id) in run.iter().enumerate().filter(|_| shown) {
                            let Some(item) = m.items.get(&id) else { continue };
                            let line = Line {
                                step: (!alone).then_some((n == 0, n == last)),
                                open: tool_expanded.contains(&id),
                                background: backgrounds.contains(&id),
                            };
                            if let ItemKind::Tool { subagent: Some(child), .. } = &item.kind
                                && let Some(child) = m
                                    .native_children
                                    .as_ref()
                                    .and_then(|children| children.iter().find(|c| c.id == *child))
                            {
                                self.native_agent(id, child);
                            } else {
                                self.item(id, item, line, m.files.get(&id));
                            }
                        }
                        self.unread.in_run = false;
                    }
                }
            }
            if let Some(first) = ids.first() {
                let outputs = ids.iter().filter_map(|id| cards.remove(id)).flatten().collect::<Vec<_>>();
                if !outputs.is_empty() {
                    let mut row = self.row(Id::Outputs(*first), Style::Files);
                    // A picture shows as itself, captioned; everything else as a labelled chip.
                    for output in outputs {
                        match output.to {
                            Destination::Picture(id, index) => {
                                row.pictures.push(Thumb { id, index, caption: output.title });
                            }
                            _ => row.outputs.push(output),
                        }
                    }
                    self.put(row);
                }
            }
        }
        self.put_files(&mut writes);
    }

    /// A Task with a child opens that child directly. A failed launch without
    /// one keeps the ordinary tool row and its expandable explanation.
    fn native_agent(&mut self, id: ItemId, child: &crate::opencode_chat::panels::Child) {
        use crate::opencode_chat::panels::ChildState;
        let mut row = self.row(Id::Tool(id), Style::Tool);
        row.head = tool_h(self.chat);
        row.kind = Kind::Agent;
        row.agent = Some(child.id.clone());
        row.running = child.state.active();
        row.title = match child.state {
            ChildState::Running => "Running",
            ChildState::Finished => "Finished",
            ChildState::Waiting => "Waiting",
            ChildState::Failed => "Failed",
            ChildState::Stopped => "Stopped",
            ChildState::Unknown => "Status unavailable",
        }
        .into();
        row.target = one_line(&child.header().0, 320);
        row.tone = if child.state == ChildState::Failed { Tone::Warning } else { Tone::Normal };
        self.put(row);
    }

    /// The line of a run of calls: what they did, in words; what is running, while one is; how
    /// many failed or were refused. Returns whether the run is open.
    fn run(&mut self, m: &Model, run: &[ItemId], expanded: &BTreeSet<ItemId>) -> bool {
        let first = run[0];
        let mut row = self.row(Id::Group(first), Style::Group);
        row.head = tool_h(self.chat);
        row.open = expanded.contains(&first);
        let (mut failed, mut denied, mut stopped) = (0, 0, 0);
        let mut kinds = Vec::new();
        let mut active = None;
        for id in run {
            match m.items.get(id).map(|item| &item.kind) {
                Some(ItemKind::Tool { name, state, denial, .. }) => {
                    // A denied call did not fail: it never ran.
                    if let Some(d) = denial {
                        if d.kind == claude_switch_core::transcript::DenialKind::Stopped {
                            stopped += 1;
                        } else {
                            denied += 1;
                        }
                    }
                    failed += usize::from(*state == ToolState::Failed && denial.is_none());
                    kinds.push(words(name).kind);
                    if *state == ToolState::Running && active.is_none() {
                        active = Some(*id);
                    }
                }
                Some(ItemKind::Notice { .. }) => kinds.push(Kind::Thought),
                _ => {}
            }
        }
        row.title = summary(&kinds);
        if let Some(id) = active
            && let Some(ItemKind::Tool { name, summary, file_path, .. }) = m.items.get(&id).map(|item| &item.kind)
        {
            let target = one_line(file_path.as_deref().unwrap_or(summary), 320);
            let (title, target) = self.active_words(id, name, &target);
            row.title = title;
            row.target = target;
            row.running = true;
            if !row.open && self.awaiting != Some(id) && matches!(name.as_str(), "Bash" | "PowerShell" | "REPL") {
                row.command_start = m.items[&id].timestamp.as_deref().and_then(timestamp_ms);
            }
        }
        row.stamp = group_status(denied, failed, stopped);
        row.tone = if failed + denied > 0 { Tone::Warning } else { Tone::Muted };
        // Folded, the run's line stands for the call the CLI offers to run in the background.
        row.offer = !row.open && self.offer.is_some_and(|offer| run.contains(&offer));
        let open = row.open;
        self.put(row);
        open
    }

    /// A running call's words: "Running cargo bench", or "Waiting to run cargo bench" while a
    /// card asks about it.
    fn active_words(&self, id: ItemId, name: &str, target: &str) -> (String, String) {
        let words = words(name);
        let target = if words.bare || target == name { String::new() } else { target.to_owned() };
        if self.awaiting == Some(id) && !words.bare {
            (format!("Waiting to {}", words.base), target)
        } else {
            (words.doing, target)
        }
    }

    fn put_files(&mut self, turn: &mut TurnFiles) {
        if let Some((id, files)) = turn.take() {
            let mut row = self.row(Id::Files(id), Style::Files);
            row.files = files;
            self.put(row);
        }
    }

    /// Where an opened row's detail goes: under its first line, past the timeline when it is a
    /// step, inside a box when it is output.
    fn place_detail(&self, row: &mut Row) {
        let indent = if row.step.is_some() { STEP_INDENT.min(self.width * 0.1) } else { 0.0 };
        let (px, py) = if row.boxed { BOX_PAD } else { (0.0, 2.0) };
        row.geo.tx = row.geo.x + indent + px;
        row.geo.tw = (row.geo.w - indent - 2.0 * px).max(1.0);
        row.geo.ty = row.head + 2.0 + py;
    }

    fn reply(&mut self, row: &mut Row, id: ItemId, raw: &str, files: Option<&Files>) {
        let kind = match &self.actions.opencode {
            Some(streaming) => BodyKind::OpenCode(streaming.contains(&id)),
            None => BodyKind::Markdown,
        };
        row.body = Some(self.shape(&row.id, raw, row.geo.tw, kind, files));
    }

    fn item(&mut self, id: ItemId, item: &Item, line: Line, files: Option<&Files>) {
        let open = line.open;
        let mut row = match &item.kind {
            ItemKind::Prompt { text, pictures, synthetic, pastes, .. } => {
                let mut row = self.row(Id::Message(id), Style::Prompt);
                let rewind = self.actions.rewind
                    && if self.actions.native_actions {
                        self.actions.branch.contains(&id)
                    } else {
                        crate::view::chat::question::rewind::listed(text)
                    };
                let branch = self.actions.branch.contains(&id);
                row.actions = (self.actions.on && !synthetic).then_some(Actions { rewind, newest: false, branch });
                // Each long paste Switch recorded is a card above what was typed (owner,
                // 2026-12-13), wherever it stands; a message with no record shows as text.
                let pastes = if self.actions.inline_pastes {
                    if crate::opencode_chat::types::PromptText::valid_pastes(text, pastes) {
                        pastes.clone()
                    } else {
                        Vec::new()
                    }
                } else {
                    self.actions.recorded(&id, text)
                };
                let cards = !pastes.is_empty();
                let typed = if cards { typed_text(text, &pastes) } else { text.clone() };
                if cards {
                    row.pastes = pastes.iter().filter_map(|r| text.get(r.clone())).map(PasteCard::new).collect();
                    row.source = Some(text.clone());
                }
                row.body =
                    (!typed.is_empty()).then(|| self.shape(&row.id, &typed, row.geo.tw, BodyKind::Prompt, files));
                let count = pictures.len();
                row.pictures.extend(thumbs(id, count, move |i| {
                    if count > 1 { format!("Pasted picture {}", i + 1) } else { "Pasted picture".into() }
                }));
                row
            }
            ItemKind::Assistant { markdown, thought } => {
                let mut row = self.row(Id::Message(id), Style::Answer);
                let (newest, branch) = (self.actions.newest == Some(id), self.actions.branch.contains(&id));
                // Every answer has Copy, not only the last of a turn: one that goes on into tool calls is read
                // and copied as well (owner, 2026-12-04: a bulleted answer had no Copy).
                row.actions = (self.actions.on && !thought).then_some(Actions { rewind: false, newest, branch });
                self.reply(&mut row, id, markdown, files);
                row
            }
            // A written summary can be pages long: folded until it is asked for.
            ItemKind::Notice { kind: kind @ NoticeKind::Compaction, text }
                if text != claude_switch_core::compact::THIN_SUMMARY && !text.trim().is_empty() =>
            {
                let mut row = self.notice(id, *kind, text, line, files);
                row.stamp = item.timestamp.as_deref().and_then(crate::local_clock::time_of_day).unwrap_or_default();
                row
            }
            ItemKind::Notice { kind: kind @ (NoticeKind::Compaction | NoticeKind::ApiError), text } => {
                let (title, tone) = if *kind == NoticeKind::Compaction {
                    let title = if text == claude_switch_core::compact::THIN_SUMMARY {
                        "Context compacted · Thin summary"
                    } else {
                        "Context compacted"
                    };
                    (title, Tone::Muted)
                } else {
                    ("API error", Tone::Warning)
                };
                let stamp = item.timestamp.as_deref().and_then(crate::local_clock::time_of_day).unwrap_or_default();
                self.card(Id::Message(id), title, &stamp, text, tone, files)
            }
            ItemKind::Notice { kind, text } => self.notice(id, *kind, text, line, files),
            ItemKind::Tool { card: Some(card @ ToolCard::Edit { path, added, removed, .. }), state, .. }
                if solo(item) =>
            {
                let mut row = self.row(Id::Tool(id), Style::Edit);
                row.head = EDIT_H;
                row.kind = Kind::Edit;
                row.target = one_line(path, 320);
                row.target_file = files.and_then(|files| files.get(path)).cloned();
                row.counts = (*added, *removed);
                row.running = *state == ToolState::Running;
                if row.running {
                    row.stamp = if self.awaiting == Some(id) { "waiting" } else { "running" }.into();
                }
                row.open = open;
                if open {
                    let (diff, texts) = diff_of(card);
                    // An empty line keeps its row.
                    let text = texts.iter().map(|t| if t.is_empty() { " " } else { t }).collect::<Vec<_>>().join("\n");
                    row.diff = diff;
                    // Without line numbers the gutter holds only the sign.
                    let numbered = row.diff.lines.iter().any(|line| line.number.is_some());
                    row.geo.tx = row.geo.x + if numbered { DIFF_TEXT } else { 30.0 };
                    row.geo.tw = (row.geo.w - (row.geo.tx - row.geo.x) - 8.0).max(1.0);
                    row.geo.ty = EDIT_H + 5.0;
                    row.body = (!text.is_empty()).then(|| self.shape(&row.id, &text, row.geo.tw, BodyKind::Diff, None));
                }
                row
            }
            ItemKind::Tool {
                name, summary, file_path, state, pictures, subagent, card, duration_ms, denial, ..
            } => {
                let mut row = self.row(Id::Tool(id), Style::Tool);
                row.head = tool_h(self.chat);
                row.step = line.step;
                let words = words(name);
                row.kind = words.kind;
                row.mono = words.mono;
                let target = file_path.as_deref().unwrap_or(summary);
                row.target = one_line(target, 320);
                if matches!(name.as_str(), "Read" | "Write" | "Edit") && file_path.is_some() {
                    row.target_file = files.and_then(|files| files.get(target)).cloned();
                }
                // A command's one-line reply ("Set model to …", "Settings dialog dismissed") reads on
                // its row like a note; longer output is a mono card under it.
                let reply = match card {
                    Some(ToolCard::Output { text, .. }) if target.is_empty() && one_liner(text) => Some(text),
                    _ => None,
                };
                if let Some(text) = reply {
                    row.target = one_line(text, 320);
                    row.mono = false;
                }
                if words.bare || row.target == *name {
                    row.target.clear();
                }
                row.title = words.done;
                let exit;
                let (label, tone) = match (state, denial) {
                    // Who refused it, instead of "failed": the call never ran.
                    (_, Some(denial)) => (crate::view::chat::question::denials::label(denial.kind), Tone::Warning),
                    (ToolState::Running, _) => ("", Tone::Normal),
                    (ToolState::Ok, _) => ("", Tone::Muted),
                    (ToolState::Exit(code), _) => {
                        exit = format!("Exit code {code}");
                        (exit.as_str(), Tone::Muted)
                    }
                    (ToolState::Failed, _) => ("failed", Tone::Warning),
                };
                row.stamp = label.trim_start_matches(['✗', ' ']).into();
                row.tone = tone;
                row.running = *state == ToolState::Running;
                if row.running {
                    let (title, target) = self.active_words(id, name, &row.target);
                    row.title = title;
                    row.target = target;
                }
                row.duration = duration_ms.map(duration).unwrap_or_default();
                if row.running && matches!(card, Some(ToolCard::Shell { .. })) && self.awaiting != Some(id) {
                    row.command_start = item.timestamp.as_deref().and_then(timestamp_ms);
                }
                // A plan is read before it is approved: always open. Command output starts open and a
                // click folds it; everything else starts folded.
                row.open = match card {
                    Some(ToolCard::Plan(_)) => true,
                    Some(ToolCard::Output { text, .. }) if reply.is_none() && !text.trim().is_empty() => !open,
                    _ => open,
                };
                row.background = line.background;
                if row.open {
                    // The row itself shows a one-line command: its box holds what it printed.
                    let shown = row.target == one_line(target, 320) && !target.contains('\n');
                    let (mut detail, kind) = tool_detail(card.as_ref(), target, shown);
                    if let Some(denial) = denial {
                        // Why it did not run, under what was asked for.
                        let why = crate::view::chat::question::denials::why(denial);
                        detail = format!("{}\n\n{why}", detail.trim_end()).trim_start().to_owned();
                    }
                    row.boxed = matches!(kind, BodyKind::Mono | BodyKind::Shell | BodyKind::Grid);
                    self.place_detail(&mut row);
                    row.body = (!detail.is_empty()).then(|| self.shape(&row.id, &detail, row.geo.tw, kind, files));
                    row.agent.clone_from(subagent);
                    let count = pictures.len();
                    let title = one_line(name, 160);
                    row.pictures.extend(thumbs(id, count, move |i| {
                        if count > 1 { format!("{title} · picture {}", i + 1) } else { format!("{title} · picture") }
                    }));
                }
                row
            }
        };
        if self.chat && matches!(row.style, Style::Prompt | Style::Answer) {
            row.message_time = item.timestamp.as_deref().and_then(timestamp_ms).map(|ms| ms.div_euclid(1000));
        }
        self.put(row);
    }

    /// A small notice: one line like a tool row (its kind and the text's first line) that
    /// expands to the whole text. A thought in a run is one of its steps.
    fn notice(&mut self, id: ItemId, kind: NoticeKind, text: &str, line: Line, files: Option<&Files>) -> Row {
        let (title, tone, body) = notice_look(kind);
        let mut row = self.row(Id::Tool(id), Style::Tool);
        row.head = tool_h(self.chat);
        row.step = line.step;
        row.kind = if kind == NoticeKind::Thought { Kind::Thought } else { Kind::Other };
        row.title = title.into();
        if kind != NoticeKind::Thought {
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            let first = if kind == NoticeKind::Compaction {
                let kept = self.summaries.remove(&row.id).filter(|s| s.raw == text);
                let new = || std::rc::Rc::new(Summary { raw: text.to_owned(), text: Default::default() });
                row.summary = Some(kept.unwrap_or_else(new));
                lines.map(|l| l.trim_start_matches(['>', ' '])).find(|l| !l.is_empty() && !same_in_every_summary(l))
            } else {
                lines.next()
            };
            row.target = one_line(first.unwrap_or(""), 320);
        }
        row.tone = tone;
        row.open = line.open;
        if line.open {
            self.place_detail(&mut row);
            if matches!(kind, NoticeKind::Thought | NoticeKind::Compaction) {
                self.reply(&mut row, id, text, files);
            } else {
                row.body = Some(self.shape(&row.id, text, row.geo.tw, body, files));
            }
        }
        row
    }

    pub fn tasks(&mut self, model: &Model) {
        for (i, task) in model.tasks.iter().enumerate() {
            let state = model.task_state(task);
            let tone = match state {
                TaskState::Pending | TaskState::Inactive => Tone::Muted,
                TaskState::Running => Tone::Accent,
                TaskState::Completed => Tone::Normal,
            };
            let (mark, label) = state.label();
            let row = self.card(Id::Task(i), &format!("{mark}  {label}"), "", &task.content, tone, None);
            self.put(row);
        }
        if model.tasks.is_empty() {
            self.empty("No tasks yet", "The session’s current plan will appear here.");
        }
    }
}

fn output_cards(
    items: &BTreeMap<ItemId, Item>,
    outputs: &BTreeMap<ItemId, Vec<Output>>,
) -> BTreeMap<ItemId, Vec<Output>> {
    let mut next_answer = None;
    let mut current_turn = None;
    let mut layer = Vec::new();
    let mut preferred = BTreeSet::new();
    // Tool-only results sit under the next answer in the same turn, or their tool group
    // if the turn has not produced another answer. Prefer the assistant's link label.
    for (&id, item) in items.iter().rev() {
        if matches!(item.kind, ItemKind::Prompt { synthetic: false, queued: false, .. }) {
            next_answer = None;
            current_turn = Some(id);
        }
        let answer = matches!(item.kind, ItemKind::Assistant { .. });
        if answer {
            next_answer = Some(id);
        }
        for output in outputs.get(&id).into_iter().flatten().rev().filter(|o| !o.has_markdown_chip) {
            let key = (current_turn, output.key());
            if answer {
                preferred.insert(key.clone());
            }
            layer.push((next_answer.unwrap_or(id), answer, key, output));
        }
    }
    let mut by_row = BTreeMap::<ItemId, Vec<Output>>::new();
    let mut seen = BTreeSet::new();
    for (id, answer, key, output) in layer.into_iter().rev() {
        if (answer || !preferred.contains(&key)) && seen.insert(key) {
            by_row.entry(id).or_default().push(output.clone());
        }
    }
    by_row
}

fn notice_look(kind: NoticeKind) -> (&'static str, Tone, BodyKind) {
    match kind {
        NoticeKind::Thought => ("Thought", Tone::Muted, BodyKind::Markdown),
        NoticeKind::HookError => ("Hook error", Tone::Warning, BodyKind::Plain),
        NoticeKind::HookMessage => ("Hook", Tone::Muted, BodyKind::Plain),
        NoticeKind::PromptBlocked => ("Prompt blocked by a hook", Tone::Warning, BodyKind::Plain),
        NoticeKind::StopHook => ("Stop hook feedback", Tone::Accent, BodyKind::Plain),
        NoticeKind::HookStopped => ("Stopped by a Stop hook", Tone::Warning, BodyKind::Plain),
        NoticeKind::Memory => ("Memory", Tone::Muted, BodyKind::Plain),
        NoticeKind::Recap => ("Recap", Tone::Muted, BodyKind::Markdown),
        NoticeKind::Info => ("Notice", Tone::Warning, BodyKind::Plain),
        NoticeKind::Interrupted => ("Interrupted", Tone::Muted, BodyKind::Plain),
        NoticeKind::PeerMessage => ("Message from", Tone::Muted, BodyKind::Plain),
        NoticeKind::MonitorEvent => ("Monitor event", Tone::Muted, BodyKind::Plain),
        NoticeKind::TaskNotification => ("Task notification", Tone::Muted, BodyKind::Plain),
        NoticeKind::Compaction => ("Context compacted", Tone::Muted, BodyKind::Plain),
        NoticeKind::ApiError => ("API error", Tone::Warning, BodyKind::Plain),
    }
}

/// The line says nothing of what a summary is about: a heading, the sentence Claude Code starts
/// its summaries with, its "Summary:", or a numbered title ("1. Primary Request and Intent:").
fn same_in_every_summary(line: &str) -> bool {
    let words = line.trim_matches(['*', ' ']);
    let title = words.trim_start_matches(|c: char| c.is_ascii_digit());
    line.starts_with('#')
        || words.starts_with("This session is being continued from a previous conversation")
        || words == "Summary:"
        || title.len() < words.len() && title.starts_with('.') && title.trim_end_matches('*').ends_with(':')
}

/// How a tool row is placed: a line of its own or a step of an open run, opened or not.
#[derive(Clone, Copy)]
struct Line {
    step: Option<(bool, bool)>,
    open: bool,
    background: bool,
}

fn group_status(denied: usize, failed: usize, stopped: usize) -> String {
    let parts = [(denied, "denied"), (failed, "failed"), (stopped, "stopped")];
    let parts: Vec<String> = parts.iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
    parts.join(" · ")
}

fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{}.{:01}s", ms / 1000, ms / 100 % 10)
    } else {
        mdshared_app::fmt::duration(ms / 1000)
    }
}

/// Short enough to read whole on a tool row.
fn one_liner(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty() && !text.contains('\n') && text.chars().count() <= 140
}

fn one_line(s: &str, cap: usize) -> String {
    let mut chars = s.chars();
    let mut out: String =
        chars.by_ref().take(cap).map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c }).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Command output laid out at `width` would take the columns it takes in `body`.
fn same_cols(body: &Body, cells: Metrics, width: f32) -> bool {
    matches!(&body.layout, Layout::Grid(g) if g.cols() == Grid::cols_for(cells, width))
}

/// An opened call's detail. `shown` says the row already shows the whole command.
fn tool_detail(card: Option<&ToolCard>, summary: &str, shown: bool) -> (String, BodyKind) {
    match card {
        Some(ToolCard::Edit { path, added, removed, lines, .. }) => (
            format!(
                "{path}\n+{added} −{removed}\n{}",
                lines.iter().take(20).map(String::as_str).collect::<Vec<_>>().join("\n")
            ),
            BodyKind::Mono,
        ),
        Some(ToolCard::Shell { command, result }) => {
            let result = if result.is_empty() { "No text result.".into() } else { result.join("\n") };
            (if shown { result } else { format!("{command}\n\n{result}") }, BodyKind::Shell)
        }
        Some(ToolCard::Plan(plan)) => (plan.clone(), BodyKind::Markdown),
        // Drawn from what the CLI recorded, colour codes and all; plain when it had none.
        Some(ToolCard::Output { text, ansi }) => (ansi.as_ref().unwrap_or(text).clone(), BodyKind::Grid),
        Some(ToolCard::Questions(_) | ToolCard::Rollup { .. }) | None => (summary.into(), BodyKind::Mono),
    }
}

#[derive(Default)]
struct TurnFiles {
    first: Option<ItemId>,
    files: Vec<NamedFile>,
    seen: BTreeSet<String>,
}

impl TurnFiles {
    fn observe(&mut self, id: ItemId, item: &Item, files: Option<&Files>) {
        if let ItemKind::Tool { name, state: ToolState::Ok, file_path: Some(path), .. } = &item.kind
            && matches!(name.as_str(), "Edit" | "Write")
            && let Some(file) = files.and_then(|files| files.get(path)).filter(|f| f.markdown())
            && self.seen.insert(file.path().to_string_lossy().to_ascii_lowercase())
        {
            self.first.get_or_insert(id);
            self.files.push(file.clone());
        }
    }

    fn take(&mut self) -> Option<(ItemId, Vec<NamedFile>)> {
        self.seen.clear();
        Some((self.first.take()?, std::mem::take(&mut self.files)))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn error_card_time_is_formatted_in_local_time_not_utc() {
    // 2026-06-15T10:15:30.000Z in UTC+3 (180 min) is 13:15:30 local, NOT the raw UTC slice 10:15:30.
    let clock = |stamp, offset| {
        crate::local_clock::time_of_day_by(stamp, |secs| mdshared_app::fmt::Civil::from_unix(secs, offset)).unwrap()
    };
    assert_eq!(clock("2026-06-15T10:15:30.000Z", 180), "13:15:30");
    // In UTC-5 (-300 min), 2026-06-15T02:05:09.000Z wraps to 21:05:09 the previous local day.
    assert_eq!(clock("2026-06-15T02:05:09.000Z", -300), "21:05:09");
    // Real card builder uses local_clock::at rather than the raw UTC slice.
    let item = Item {
        kind: ItemKind::Notice { kind: NoticeKind::ApiError, text: "503".into() },
        timestamp: Some("2026-06-15T10:15:30.000Z".into()),
    };
    let expected = {
        let secs = timestamp_ms("2026-06-15T10:15:30.000Z").unwrap().div_euclid(1000);
        let c = crate::local_clock::at(secs);
        format!("{:02}:{:02}:{:02}", c.hour, c.minute, c.second)
    };
    let pal = &mdshared_ui::theme::DARK;
    let mut rows = Rows {
        previous: BTreeMap::new(),
        summaries: Default::default(),
        list: Vec::new(),
        end: 0.0,
        width: 600.0,
        scale: 1.0,
        pal,
        chat: true,
        offer: None,
        awaiting: None,
        actions: MessageActions::default(),
        cells: super::grid::tests::cells(),
        unread: super::unread::Marker::default(),
    };
    rows.item(ItemId { offset: 1, block: 0 }, &item, Line { step: None, open: false, background: false }, None);
    assert_eq!(rows.list[0].stamp, expected);
}
