//! OpenCode chat side panel. Context and MCP sit above
//! the Tasks, Agents, Shells and Files tabs. Details and cards scroll independently
//! around the fixed tabs, sharing a scrollbar only in exceptionally short panels.

mod boxes;
mod diff_view;
mod order;
#[cfg(test)]
mod shots;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, mix};
use mdshared_ui::glyph;
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use crate::opencode_chat::panels::ChildState;
use crate::opencode_chat::panels::{
    ContextUsage, DiffLoadState, FileDiffStatus, FlowAct, FlowRun, FlowRunState, McpLoadState, McpStatus,
    PanelSnapshot, TodoStatus, WorkerRun,
};
use crate::opencode_chat::types::Command;
use crate::view::look;
use crate::view::scroll::{GUTTER, Press, Scrollbar, Visibility};
use crate::view::{
    agent_card::{self, Card},
    agent_status,
    chat::Side,
    chat::side::workflows as runs,
    segment::{Count, Segment, State, wrapped_rects},
};

mod details;
pub(super) use self::boxes::{WorkerText, child_facts};
pub(super) use self::details::launch_call;
use self::diff_view::DiffOverlay;
pub(super) use self::order::Key;
use crate::opencode_chat::panels::{PanelRequest, WorkAction};
use crate::state::Target;
use crate::view::{
    chat::{
        Control,
        side::{Details, Frame, Hit},
    },
    model::Model,
};

const HEADER_H: f32 = 34.0;
const SECTION_H: f32 = 30.0;
const ROW_H: f32 = 24.0;
const ITEM_H: f32 = 28.0;
const CHIP_H: f32 = 24.0;
const CHILD_H: f32 = agent_card::HEAD + agent_card::BOTTOM + 60.;
const DIVIDER_H: f32 = 11.;
/// How far the rows of an open box stand from its frame.
const BOX_INSET: f32 = 6.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Section {
    Context,
    Mcp,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PanelEvent {
    Detail(Hit),
    None,
    Redraw,
    Command(Command),
    /// Show this worker job (by id, in this state folder when known) in Details.
    WorkerJob(String, Option<std::path::PathBuf>),
    /// What a box asks of the window around the chat.
    Work(WorkAction),
    /// Go to the call that started this one.
    ShowCall(Key),
    /// Open this subagent's conversation with the keyboard in its message box.
    MessageChild(String),
    DiffComment(crate::opencode_chat::panels::DiffComment),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PanelHit {
    Detail(Hit),
    RetryMcp(String, u64),
    ToggleChip,
    CloseRail,
    Tab(Side),
    Fold(Section),
    /// An agent in the rows of a workflow: its conversation.
    Child(String),
    /// The head of a box, or a whole closed one: opens and closes it.
    Box(Key),
    /// A button of an open box: whose, which start of it, and what it does.
    Act(Key, i64, boxes::Act),
    /// A button under an open workflow.
    FlowAct(String, FlowAct),
    Todo(usize),
    File(usize),
    DetailsScroll,
    CardsScroll,
}

#[derive(Default)]
struct RailScroll {
    viewport: Rect,
    offset: f32,
    max: f32,
    bar: Option<Scrollbar>,
    grab: Option<f32>,
    visibility: Visibility,
}

impl RailScroll {
    fn layout(&mut self, viewport: Rect, height: f32) {
        self.viewport = viewport;
        self.max = (height - viewport.h).max(0.);
        self.offset = self.offset.clamp(0., self.max);
        let track = Rect::new(viewport.right() + 1., viewport.y, GUTTER - 1., viewport.h);
        self.bar = Scrollbar::new(track, self.max);
        if self.bar.is_none() {
            self.grab = None;
        }
    }

    fn hide(&mut self) {
        self.viewport = Rect::default();
        self.bar = None;
        self.grab = None;
    }

    fn scroll_to(&mut self, offset: f32) -> PanelEvent {
        let next = offset.clamp(0., self.max);
        let changed = (next - self.offset).abs() > 0.1;
        self.offset = next;
        if changed { PanelEvent::Redraw } else { PanelEvent::None }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PanelState {
    choice: Option<bool>,
    side: Option<Side>,
    folded: BTreeSet<Section>,
    expanded_todos: BTreeSet<usize>,
    open: BTreeSet<Key>,
}

#[derive(Default)]
pub(super) struct SidePanel {
    pub(super) native: bool,
    pub(super) shared: Details,
    /// The box that asks whether to stop, and which start or process of it.
    confirm: Option<(Key, i64)>,
    read_at: Option<Instant>,
    read_index: usize,
    has_outputs: bool,
    mask_revision: usize,
    pub(super) compaction: Option<(String, Option<f32>)>,
    /// `None` = auto (open on wide screens when panel has content); `Some(bool)` = user choice.
    choice: Option<bool>,
    side: Option<Side>,
    folded: BTreeSet<Section>,
    expanded_todos: BTreeSet<usize>,
    /// The boxes of the Agents page that are open.
    open: BTreeSet<Key>,
    /// Counts the changes of `open`.
    opened: u64,
    /// The box just opened: its start is scrolled into view.
    reveal: Option<Key>,
    /// The box the last click opened: the list may have scrolled under the pointer since.
    just_opened: Option<Key>,
    /// The boxes whose call is in the loaded conversation.
    loaded: BTreeSet<Key>,
    worker_texts: std::collections::HashMap<String, WorkerText>,
    details: RailScroll,
    cards: RailScroll,
    order: order::Order,
    /// The agent or shell cards as last drawn, to keep the reader's place when one starts above.
    last_cards: Option<Arc<RailRows>>,
    agent_revision: u64,
    shell_revision: u64,
    agent_count: (usize, usize),
    shell_count: (usize, usize),
    agent_timer: bool,
    shell_timer: bool,
    agent_rows: Option<((u64, u32), Arc<RailRows>)>,
    shell_rows: Option<((u64, u32), Arc<RailRows>)>,
    /// Height before the cards when the whole body shares the cards scrollbar.
    shared_prefix: Option<f32>,
    rail_rect: Rect,
    chip_rect: Rect,
    hits: Vec<(Rect, PanelHit)>,
    hover: Option<PanelHit>,
    pressed: Option<PanelHit>,
    diff_overlay: DiffOverlay,
}

fn status(s: ChildState, finished: &'static str, native: bool) -> agent_status::Status {
    use agent_status::State;
    let (state, word) = match s {
        ChildState::Running => (State::Running, "Running"),
        ChildState::Waiting => (State::Waiting, "Waiting"),
        ChildState::Finished => (State::Finished, finished),
        ChildState::Failed => (State::Stopped, "Failed"),
        ChildState::Stopped => (State::Stopped, "Stopped"),
        ChildState::Unknown => (State::Unknown, "Unknown"),
    };
    let why = if native { "Native agent activity" } else { "OpenCode session activity" };
    agent_status::Status { state, word, why }
}
/// A worker job's state, from the bridge's file as last read.
fn worker_status(run: &WorkerRun) -> agent_status::Status {
    use agent_status::State;
    use claude_switch_core::bridge::State as Bridge;
    let why = "The workers bridge's state file";
    let Some(job) = run.state.as_deref() else {
        return agent_status::Status {
            state: State::Unknown,
            word: "Not found",
            why: "None of the bridge's state folders holds this job's file.",
        };
    };
    let (state, word) = match &job.state {
        _ if job.pending() && job.owner_gone => (State::Unknown, "Owner gone"),
        Bridge::Queued => (State::Waiting, "Queued"),
        Bridge::Running => (State::Running, "Running"),
        Bridge::Done => (State::Finished, "Done"),
        Bridge::Failed => (State::Stopped, "Failed"),
        Bridge::Cancelled => (State::Stopped, "Cancelled"),
        Bridge::TimedOut => (State::Stopped, "Timed out"),
        Bridge::Other(_) => (State::Unknown, "Unknown"),
    };
    agent_status::Status { state, word, why }
}

/// A worker job's card: its label, its worker and effort, its id.
fn worker_card(run: &WorkerRun) -> Card {
    let effort = crate::effort_label::worker_job(Some(&run.input), run.state.as_deref());
    let who = crate::effort_label::join([run.worker(), effort.as_deref()]);
    let detail = [first_line(run.name()), who.as_str(), run.job.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Card::from_session("Worker job".into(), detail, worker_status(run), run.started_ms(), run.ended_ms())
}

/// Workflow steps share the list with Task agents, but are controlled by their workflow.
pub(super) fn controllable(c: &crate::opencode_chat::panels::Child) -> bool {
    c.state.active() && !c.workflow_managed
}

/// The Agents tab's running and listed entries: subagents, workflows and worker jobs. A workflow
/// counts once, whatever number of agents it has.
fn agents_count(panels: &PanelSnapshot) -> (usize, usize) {
    let running = order::own_cards(panels).filter(|(_, c)| c.state.active()).count()
        + panels.flows.iter().filter(|f| f.state.active()).count()
        + panels.workers.iter().filter(|w| w.live()).count();
    (running, order::own_cards(panels).count() + panels.flows.len() + panels.workers.len())
}

/// A native workflow's state in the words and marks of a Claude tab's run, and what its card says.
fn flow_status(flow: &FlowRun) -> (runs::RunState, agent_status::Status) {
    use agent_status::State;
    let (run, state, word, why) = match flow.state {
        FlowRunState::Running => {
            (runs::RunState::Running, State::Running, "Running", "The engine of this tab runs it.")
        }
        FlowRunState::Paused => (
            runs::RunState::Running,
            State::Waiting,
            "Paused",
            "No new agent starts until it is resumed; those that run finish.",
        ),
        FlowRunState::Done => (runs::RunState::Completed, State::Finished, "Completed", "Every step of its plan ran."),
        FlowRunState::Failed => {
            (runs::RunState::Failed, State::Stopped, "Failed", "A step failed. It can go on with what it has.")
        }
        FlowRunState::Stopped => {
            (runs::RunState::Stopped, State::Stopped, "Stopped", "It was stopped. It can go on with what it has.")
        }
        FlowRunState::Limit if flow.too_large => (
            runs::RunState::Stopped,
            State::Stopped,
            "Limit reached",
            "A step needs more tokens than its whole limit, so going on would end the same way. Ask in the chat \
             for a plan with a higher limit.",
        ),
        FlowRunState::Limit => (
            runs::RunState::Stopped,
            State::Stopped,
            "Limit reached",
            "It reached its limit of tokens or agents and ended with what it had. Resume gives it as much again.",
        ),
        FlowRunState::Interrupted => (
            runs::RunState::Stopped,
            State::Stopped,
            "Interrupted",
            "The session closed while it ran. It can go on with what it has.",
        ),
    };
    (run, agent_status::Status { state, word, why })
}

/// The agents and tokens a run under way is expected to take, while that says more than what it
/// has used: once it has used as much, the least it takes is no news.
fn flow_expected(flow: &FlowRun) -> Option<(u32, u32, u64)> {
    // A plan without a step that has a model has nothing to expect.
    flow.expected.filter(|e| flow.state.active() && e.1 > 0 && (e.2 == 0 || flow.spent < e.2))
}

/// What a run under way is expected to take, next to its limits: the least it will, since a loop
/// is counted for one round and agents' replies are not there to size what reads them. `short`:
/// in fewer words, for a card too narrow for the sentence.
fn flow_expects(flow: &FlowRun, short: bool) -> Option<String> {
    let (agents, most, tokens) = flow_expected(flow)?;
    let tokens = format_compact_tokens(tokens);
    Some(match (agents, most > agents, short) {
        // Its agents are for what earlier agents reply: none can be counted yet.
        (0, _, _) => format!("expects up to {most} agents"),
        (_, true, false) => format!("expects {agents} to {most} agents, {tokens} tokens or more"),
        (_, true, true) => format!("expects {agents}–{most} agents, {tokens}+ tokens"),
        (1, false, false) => format!("expects 1 agent, {tokens} tokens or more"),
        (_, false, false) => format!("expects {agents} agents, {tokens} tokens or more"),
        (1, false, true) => format!("expects 1 agent, {tokens}+ tokens"),
        (_, false, true) => format!("expects {agents} agents, {tokens}+ tokens"),
    })
}

/// A workflow's card: a Claude tab's, then what it has used of its limits, and under that what
/// the run is expected to take while it runs, else its id.
fn flow_card(flow: &FlowRun) -> Card {
    let (run, status) = flow_status(flow);
    let mut card = Card::native_flow(&flow.run, run, status);
    card.detail.push_str(&format!(
        "\n{} of {} tokens · {} of {} agents\n{}",
        format_compact_tokens(flow.spent),
        format_compact_tokens(flow.limit),
        flow.agents.0,
        flow.agents.1,
        flow_expects(flow, false).unwrap_or_else(|| flow.run.run_id.clone())
    ));
    card
}

/// The buttons under an open workflow: what its state allows.
fn flow_acts(flow: &FlowRun) -> Vec<(&'static str, FlowAct)> {
    match flow.state {
        FlowRunState::Running => vec![("Pause", FlowAct::Pause), ("Stop", FlowAct::Stop)],
        FlowRunState::Paused => vec![("Resume", FlowAct::Resume), ("Stop", FlowAct::Stop)],
        // Not where it would end at once again: a step larger than the whole limit.
        state if state.resumable() && !flow.too_large => vec![("Resume", FlowAct::Resume)],
        _ => Vec::new(),
    }
}

/// The rows under an open workflow's card: what it used, its steps with their agents, why it
/// ended, and its buttons.
fn flow_rows(rows: &mut RailRows, flow: &FlowRun) {
    let (run, _) = flow_status(flow);
    let tone = match flow.spent.saturating_mul(10) / flow.limit.max(1) {
        0..=7 => StatTone::Normal,
        8..=9 => StatTone::Warn,
        _ => StatTone::Danger,
    };
    let of = |used: u64, most: u64| format!("{} of {}", format_compact_tokens(used), format_compact_tokens(most));
    rows.push(ROW_H - 4., RailRow::Stat { label: "Tokens counted".into(), value: of(flow.spent, flow.limit), tone });
    if let Some((agents, most, tokens)) = flow_expected(flow) {
        let agents = if most > agents { format!("{agents} to {most}") } else { agents.to_string() };
        let tokens = format!("{} or more", format_compact_tokens(tokens));
        for (label, value) in [("Agents expected", agents), ("Tokens expected", tokens)] {
            rows.push(ROW_H - 4., RailRow::Stat { label: label.into(), value, tone: StatTone::Muted });
        }
    }
    rows.push(
        ROW_H - 4.,
        RailRow::Stat {
            label: "Read from the cache".into(),
            value: format_compact_tokens(flow.cached),
            tone: StatTone::Muted,
        },
    );
    for phase in &flow.run.phases {
        let current = flow.state.active() && phase.detail.as_deref().is_some_and(|d| d.starts_with("running"));
        // A step without a model has no agents to count: where it stands is its note.
        let note = if phase.agents.is_empty() {
            phase.detail.clone().unwrap_or_default()
        } else {
            runs::phase_note(phase, run)
        };
        rows.push(22., RailRow::FlowPhase { title: phase.title.clone(), note, current });
        for agent in &phase.agents {
            let (mark, word) = runs::agent_mark(agent.state, run);
            rows.push(
                24.,
                RailRow::FlowAgent {
                    child: agent.has_transcript.then(|| agent.id.clone()),
                    mark,
                    label: agent.label.clone(),
                    note: runs::agent_note(agent, word),
                    busy: agent.state == claude_switch_core::transcript::AgentRun::Running,
                },
            );
        }
    }
    if !flow.note.is_empty() {
        rows.push(34., RailRow::MutedNote(flow.note.clone()));
    }
    let acts = flow_acts(flow);
    if !acts.is_empty() {
        rows.push(ITEM_H, RailRow::FlowActs { id: flow.run.run_id.clone(), acts });
    }
}

fn draw_card(p: &mut Painter, pal: &Palette, frame: Rect, card: &Card, hot: bool, lines: usize) {
    card.paint_heading(p, pal, frame, hot, false, false);
    draw_detail(p, pal, frame, card, lines);
}

fn draw_detail(p: &mut Painter, pal: &Palette, frame: Rect, card: &Card, lines: usize) {
    let d = Card::detail_rect(frame);
    for (i, line) in card.detail.lines().take(lines).enumerate() {
        p.text(Face::Ui, agent_card::DETAIL_SIZE, d.x, d.y + 9. + 20. * i as f32, line, pal.text, d.w);
    }
}

/// What a subagent does, for its card.
fn child_label(c: &crate::opencode_chat::panels::Child) -> String {
    if c.title.is_empty() { c.name.clone() } else { format!("{} · {}", c.name, first_line(&c.title)) }
}

/// An open box's head holds the whole of what its closed one starts with; the rest is in its facts.
fn open_head_h(p: &mut Painter, width: f32, label: &str) -> f32 {
    use mdshared_ui::gfx::Wrap;
    let d = Card::detail_rect(Rect::new(0., 0., width, CHILD_H));
    d.y + p.paragraph_height_wrapped(Face::Ui, agent_card::DETAIL_SIZE, d.w, label, Wrap::Words) + agent_card::BOTTOM
}

/// A subagent's or a worker job's head with its lines.
fn draw_box(p: &mut Painter, pal: &Palette, frame: Rect, card: &Card, hot: bool, open: bool) {
    draw_head(p, pal, frame, card, hot, open);
    if open {
        let (d, label) = (Card::detail_rect(frame), card.detail.lines().next().unwrap_or(""));
        let wrap = mdshared_ui::gfx::Wrap::Words;
        p.paragraph_wrapped(Face::Ui, agent_card::DETAIL_SIZE, d.x, d.y, d.w, label, pal.text, wrap);
    } else {
        draw_detail(p, pal, frame, card, 3);
    }
}

/// The head of a box. An open one has its frame around the rows below too (`RailRows::boxes`), so
/// only the head's own ground and the line under it are drawn.
fn draw_head(p: &mut Painter, pal: &Palette, frame: Rect, card: &Card, hot: bool, open: bool) {
    if !open {
        card.paint_heading(p, pal, frame, hot, false, false);
        return;
    }
    if hot {
        p.rbox(Rect::new(frame.x + 1., frame.y + 1., frame.w - 2., frame.h - 2.), 6., pal.hover);
    }
    p.fill(Rect::new(frame.x + 6., frame.bottom() - p.px(), (frame.w - 12.).max(0.), p.px()), pal.line);
    card.paint_title(p, pal, frame, false, true);
}

impl SidePanel {
    pub fn enable_diff_comments(&mut self) {
        self.diff_overlay.comments = true;
    }

    pub(super) fn state(&self) -> PanelState {
        PanelState {
            choice: self.choice,
            side: self.side,
            folded: self.folded.clone(),
            expanded_todos: self.expanded_todos.clone(),
            open: self.open.clone(),
        }
    }

    pub(super) fn restore_state(&mut self, state: PanelState) {
        self.choice = state.choice;
        self.side = state.side;
        self.folded = state.folded;
        self.expanded_todos = state.expanded_todos;
        self.open = state.open;
        self.opened += 1;
        self.agent_rows = None;
    }

    #[cfg(test)]
    pub(super) fn set_state_for_test(&mut self, choice: Option<bool>, side: Option<Side>) {
        self.choice = choice;
        self.side = side;
    }
    /// Computes the right-hand rail width for `area` (0 when hidden or window too narrow).
    /// Matches Claude Chat's `Layout::panel_width` (`(area.w * 0.24).clamp(252.0, 300.0)`).
    pub fn width_for(&self, area: Rect, panels: &PanelSnapshot) -> f32 {
        let open = match self.choice {
            Some(v) => v && area.w >= 600.0,
            None => area.w >= 900.0 && (panels.has_content() || self.has_outputs),
        };
        if !open {
            return 0.0;
        }
        (area.w * 0.24).clamp(252.0, 300.0).min((area.w - 340.0).max(0.0))
    }

    pub fn has_room(area: Rect) -> bool {
        area.w >= 600.0
    }

    pub fn is_open_rail(&self) -> bool {
        self.rail_rect.w > 0.0
    }

    pub fn toggle(&mut self) {
        let open = !self.is_open_rail();
        self.choice = Some(open);
    }

    pub fn open_context(&mut self) {
        self.choice = Some(true);
        self.folded.remove(&Section::Context);
    }

    pub fn open_tab(&mut self, side: Side) {
        self.choice = Some(true);
        self.side = Some(side);
    }

    pub fn overlay_open(&self) -> bool {
        self.diff_overlay.is_open()
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.rail_rect.w > 0.0
    }

    #[cfg(test)]
    pub fn set_open(&mut self, open: bool) {
        self.choice = Some(open);
    }

    #[cfg(test)]
    pub fn open_diff(&mut self, index: usize) {
        self.diff_overlay.open(index);
    }

    #[cfg(test)]
    pub fn toggle_chip_rect(&self) -> Option<Rect> {
        (self.chip_rect.w > 0.0).then_some(self.chip_rect)
    }

    #[cfg(test)]
    pub fn close_rail_rect(&self) -> Option<Rect> {
        self.hits.iter().rev().find_map(|(r, h)| (*h == PanelHit::CloseRail).then_some(*r))
    }

    #[cfg(test)]
    pub fn stop_child_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, h)| matches!(h, PanelHit::Act(Key::Child(_), _, boxes::Act::Stop)).then_some(*r))
    }

    #[cfg(test)]
    pub fn end_child_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, h)| matches!(h, PanelHit::Act(Key::Child(_), _, boxes::Act::End)).then_some(*r))
    }

    #[cfg(test)]
    pub fn child_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, h)| matches!(h, PanelHit::Box(Key::Child(_))).then_some(*r))
    }
    /// The Open button of the first open subagent box.
    #[cfg(test)]
    pub fn open_child_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, h)| matches!(h, PanelHit::Act(Key::Child(_), _, boxes::Act::Open)).then_some(*r))
    }
    #[cfg(test)]
    pub fn tab_rect(&self, side: Side) -> Option<Rect> {
        self.hits.iter().find_map(|(r, h)| (*h == PanelHit::Tab(side)).then_some(*r))
    }
    #[cfg(test)]
    pub fn file_hit_rect(&self, index: usize) -> Option<Rect> {
        self.hits.iter().rev().find_map(|(r, h)| (*h == PanelHit::File(index)).then_some(*r))
    }

    pub fn scroll_tick(&mut self, now: Instant) -> bool {
        let rail = self.details.visibility.expire(now) | self.cards.visibility.expire(now);
        let diff = self.diff_overlay.visibility.expire(now);
        rail || diff
    }

    pub fn deadline(&self) -> Option<Instant> {
        [self.details.visibility.deadline(), self.cards.visibility.deadline(), self.diff_overlay.deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn cancel(&mut self) -> bool {
        let mut changed = self.pressed.take().is_some();
        changed |= self.details.grab.take().is_some();
        changed |= self.cards.grab.take().is_some();
        changed |= self.diff_overlay.cancel();
        changed
    }

    pub fn pointer_left(&mut self) {
        self.hover = None;
    }

    pub fn contains_point(&self, x: f32, y: f32) -> bool {
        self.overlay_open()
            || (self.rail_rect.w > 0.0 && self.rail_rect.contains(x, y))
            || (self.chip_rect.w > 0.0 && self.chip_rect.contains(x, y))
    }

    pub fn cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        if self.diff_overlay.is_open() {
            return Some(self.diff_overlay.cursor(x, y));
        }
        if let Some(h) = self.hit(x, y) {
            return Some(if matches!(h, PanelHit::DetailsScroll | PanelHit::CardsScroll) {
                Cursor::Default
            } else {
                Cursor::Hand
            });
        }
        if self.rail_rect.w > 0.0 && self.rail_rect.contains(x, y) {
            return Some(Cursor::Default);
        }
        None
    }

    fn hit(&self, x: f32, y: f32) -> Option<&PanelHit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h)
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> PanelEvent {
        if self.diff_overlay.is_open() {
            return if self.diff_overlay.pointer_move(x, y) { PanelEvent::Redraw } else { PanelEvent::None };
        }
        for region in [&mut self.details, &mut self.cards] {
            if let (Some(bar), Some(grab)) = (region.bar, region.grab) {
                return region.scroll_to(bar.drag(y, grab));
            }
        }
        let next = self.hit(x, y);
        if next != self.hover.as_ref() {
            self.hover = next.cloned();
            return PanelEvent::Redraw;
        }
        PanelEvent::None
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, button: Button, clicks: u32, mods: Mods) -> Option<PanelEvent> {
        if self.diff_overlay.is_open() {
            let _ = self.diff_overlay.pointer_press(x, y, button, mods);
            return Some(PanelEvent::Redraw);
        }
        if !self.contains_point(x, y) {
            return None;
        }
        if button != Button::Left {
            return Some(PanelEvent::None);
        }
        for region in [&mut self.details, &mut self.cards] {
            if let Some(bar) = region.bar
                && bar.track.contains(x, y)
            {
                match bar.press(y, region.offset) {
                    Press::Thumb(frac) => region.grab = Some(frac),
                    Press::Page(off) => region.offset = off,
                }
                return Some(PanelEvent::Redraw);
            }
        }
        if clicks < 2 {
            self.just_opened = None;
        }
        if let Some(h) = self.hit(x, y) {
            // The second press of the double click that opened a box was meant for its head.
            if self.just_opened.as_ref().is_some_and(|key| *h != PanelHit::Box(key.clone())) {
                return Some(PanelEvent::None);
            }
            self.pressed = Some(h.clone());
            return Some(PanelEvent::Redraw);
        }
        Some(PanelEvent::None)
    }

    pub fn pointer_release(&mut self, x: f32, y: f32, button: Button, panels: &PanelSnapshot) -> Option<PanelEvent> {
        if self.diff_overlay.is_open() {
            let count = match &panels.diff {
                DiffLoadState::Ready(files) => files.len(),
                _ => 0,
            };
            return Some(
                self.diff_overlay
                    .pointer_release(x, y, button, count)
                    .map_or(PanelEvent::Redraw, PanelEvent::DiffComment),
            );
        }
        if button != Button::Left {
            return None;
        }
        if self.details.grab.take().is_some() || self.cards.grab.take().is_some() {
            return Some(PanelEvent::Redraw);
        }
        let pressed = self.pressed.take()?;
        if self.hit(x, y) != Some(&pressed) {
            return Some(PanelEvent::Redraw);
        }
        match pressed {
            PanelHit::Detail(hit) => Some(PanelEvent::Detail(hit)),
            PanelHit::RetryMcp(name, generation) => {
                if self.native
                    && matches!(&panels.mcp, McpLoadState::Ready(list) if list.iter().any(|s|
                    s.name == name && matches!(s.status, McpStatus::Failed(_, g) if g == generation)))
                {
                    Some(PanelEvent::Command(Command::Panel(PanelRequest::RetryMcp { name, generation })))
                } else {
                    Some(PanelEvent::Redraw)
                }
            }
            PanelHit::Box(key) => {
                self.toggle_box(key.clone());
                self.just_opened = self.open.contains(&key).then_some(key);
                Some(PanelEvent::Redraw)
            }
            PanelHit::Act(key, stamp, act) => Some(self.act(key, stamp, act, panels)),
            PanelHit::ToggleChip => {
                self.choice = Some(true);
                Some(PanelEvent::Redraw)
            }
            PanelHit::CloseRail => {
                self.choice = Some(false);
                Some(PanelEvent::Redraw)
            }
            PanelHit::Tab(side) => {
                self.side = Some(side);
                if self.shared_prefix.is_none() {
                    self.cards.offset = 0.;
                }
                Some(PanelEvent::Redraw)
            }
            PanelHit::Fold(sec) => {
                if !self.folded.remove(&sec) {
                    self.folded.insert(sec);
                }
                Some(PanelEvent::Redraw)
            }
            // The snapshot may have changed even before the next draw updates the hits.
            PanelHit::Child(id) if panels.children.iter().any(|c| c.id == id) => {
                Some(PanelEvent::Command(Command::ViewChild(Some(id))))
            }
            PanelHit::Child(_) => Some(PanelEvent::Redraw),

            PanelHit::FlowAct(id, act) if panels.flows.iter().any(|f| f.run.run_id == id) => {
                Some(PanelEvent::Command(Command::Workflow { id, act }))
            }
            PanelHit::FlowAct(..) => Some(PanelEvent::Redraw),
            PanelHit::Todo(idx) => {
                if !self.expanded_todos.remove(&idx) {
                    self.expanded_todos.insert(idx);
                }
                Some(PanelEvent::Redraw)
            }
            PanelHit::File(idx) => {
                self.diff_overlay.open(idx);
                Some(PanelEvent::Redraw)
            }
            PanelHit::DetailsScroll | PanelHit::CardsScroll => Some(PanelEvent::Redraw),
        }
    }

    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> Option<PanelEvent> {
        if self.diff_overlay.is_open() {
            return Some(if self.diff_overlay.wheel(dy) { PanelEvent::Redraw } else { PanelEvent::None });
        }
        if self.rail_rect.w > 0.0 && self.rail_rect.contains(x, y) {
            for region in [&mut self.details, &mut self.cards] {
                if y >= region.viewport.y && y < region.viewport.bottom() {
                    return Some(region.scroll_to(region.offset - dy));
                }
            }
            return Some(PanelEvent::None);
        }
        None
    }

    pub fn key(&mut self, name: Option<&KeyName>, mods: Mods, panels: &PanelSnapshot) -> Option<PanelEvent> {
        if self.diff_overlay.is_open() {
            let count = match &panels.diff {
                DiffLoadState::Ready(files) => files.len(),
                _ => 0,
            };
            return Some(self.diff_overlay.key(name, mods, count).map_or(PanelEvent::Redraw, PanelEvent::DiffComment));
        }
        None
    }

    /// Draws either the right-hand side rail (when `side_area.w > 0`) or the collapsed
    /// context/panel toggle chip in `main_area` without overlapping conversation bubbles or composer.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rail(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        main_area: Rect,
        side_area: Rect,
        composer_frame: Rect,
        corner_busy: bool,
        hide_toggle_chip: bool,
        model: &Model,
        cwd: &Path,
        panels: &PanelSnapshot,
        diff_colours: look::Diff,
        mouse: (f32, f32),
        now: Instant,
        motion: bool,
    ) {
        self.hits.clear();
        self.shared.visible_shells.clear();
        self.rail_rect = side_area;
        self.chip_rect = Rect::default();

        if side_area.w <= 0.0 {
            self.details.hide();
            self.cards.hide();
            // Draw compact Context / Details toggle pill (styled like Claude Chat's context chip)
            // when the composer toolbar does not already show a Details button.
            if !hide_toggle_chip && main_area.w >= 600.0 && main_area.h >= 60.0 {
                let (n, _) = self.agent_count;
                let label = if n > 0 { format!("Agents · {n}") } else { context_chip_label(&panels.context) };
                let w = (p.measure(Face::Semibold, 11.5, &label) + 28.0).ceil().clamp(72.0, 180.0);
                let chip = if composer_frame.w > 0.0 && main_area.right() - composer_frame.right() >= w + 22.0 {
                    // Fits cleanly in the right gutter beside the composer.
                    Rect::new(
                        main_area.right() - w - 14.0,
                        (composer_frame.bottom() - CHIP_H - 10.0).max(main_area.y + 10.0),
                        w,
                        CHIP_H,
                    )
                } else if composer_frame.w > 0.0 {
                    // Keep the chip off rising prompts and queued message controls.
                    if corner_busy {
                        return;
                    }
                    // Narrower window: sit neatly above the composer's right corner.
                    Rect::new(
                        (composer_frame.right() - w).max(main_area.x + 10.0),
                        (composer_frame.y - CHIP_H - 6.0).max(main_area.y + 8.0),
                        w,
                        CHIP_H,
                    )
                } else {
                    Rect::new(main_area.right() - w - 14.0, main_area.bottom() - CHIP_H - 14.0, w, CHIP_H)
                };
                let hot = chip.contains(mouse.0, mouse.1) && !self.overlay_open();
                let fill = if hot { pal.hover } else { pal.field };
                p.frame(chip, 12.0, fill, look::edge(pal));
                p.icon(glyph::BACK, 9.0, chip.x + 11.0, chip.cy(), pal.muted);
                p.text(Face::Semibold, 11.5, chip.x + 20.0, chip.cy(), &label, pal.text, (chip.w - 28.0).max(0.0));
                self.chip_rect = chip;
                self.hits.push((chip, PanelHit::ToggleChip));
            }
            return;
        }

        let clip = p.clip(side_area);
        p.fill(side_area, pal.pane);
        p.fill(Rect::new(side_area.x, side_area.y, p.px(), side_area.h), pal.line);

        // Panel header ("Details" + close button).
        let head = Rect::new(side_area.x + 1.0, side_area.y, (side_area.w - 1.0).max(0.0), HEADER_H);
        let close_r = Rect::new(head.right() - 30.0, head.y + 5.0, 24.0, 24.0);
        let close_hot = self.hover == Some(PanelHit::CloseRail) && !self.overlay_open();
        if close_hot {
            p.rbox(close_r, 5.0, pal.hover);
        }
        p.icon(glyph::CLOSE, 11.0, close_r.cx(), close_r.cy(), if close_hot { pal.text } else { pal.muted });
        self.hits.push((close_r, PanelHit::CloseRail));
        let title_w = (head.w - 48.).max(0.);

        p.text(Face::Semibold, 12.0, head.x + 12.0, head.cy(), "Session details", pal.muted, title_w);
        p.fill(Rect::new(head.x, head.bottom(), head.w, p.px()), pal.line);

        let count = |running, total| Some(Count { running, total });
        let files = match &panels.diff {
            DiffLoadState::Ready(files) => count(0, files.len()),
            DiffLoadState::Idle => count(0, 0),
        };
        if self.native {
            self.shared.refresh_all(model, cwd);
        }
        let changed = self.shared.file_count(model).unwrap_or_default();
        let files = if changed > 0 { count(0, changed) } else { files };
        let tabs = [
            (Side::Tasks, Segment::new(p, "Tasks", count(0, panels.todos.len()))),
            (
                Side::Agents,
                Segment::new(p, "Agents", {
                    let (running, total) = self.agent_count;
                    count(running, total)
                }),
            ),
            (Side::Shells, Segment::new(p, "Shells", count(self.shell_count.0, self.shell_count.1))),
            (Side::Files, Segment::new(p, "Files", files)),
        ];
        let start = head.bottom() + 5.;
        let bottom = side_area.bottom() - 4.;
        let width = (side_area.w - 8. - GUTTER).max(1.);
        if width <= 20. || bottom <= start {
            self.details.hide();
            self.cards.hide();
            p.restore(clip);
            return;
        }
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        let details = self.build_details(p, panels, width);
        let side = self.selected(panels);
        let f = Frame {
            tab: 0,
            area: side_area,
            side,
            sections: false,
            model,
            cwd,
            hover: match self.hover.as_ref() {
                Some(PanelHit::Detail(h)) => Some(Target::Chat(Control::Detail(*h))),
                _ => None,
            },
            now,
            motion,
            diff: diff_colours,
        };
        let shared = (self.native
            && match side {
                Side::Agents => false,
                Side::Tasks => !model.tasks.is_empty(),
                Side::Shells => !model.shells.is_empty(),
                Side::Files => changed > 0,
                Side::Outputs => true,
            })
        .then(|| self.shared.rail_lines(p, &f, width));
        let shared_height = shared.as_ref().map_or(0., |s| s.height.max(28.));
        let ordered = if shared.is_none() { self.ordered_cards(p, panels, cwd, width, now_ms) } else { None };
        let other;
        let cards = if let Some(rows) = &ordered {
            rows.as_ref()
        } else {
            other = if shared.is_some() && side == Side::Shells {
                // History can load in pages. Preserve earlier jobs whose call is
                // not loaded, without disabling the linked rows above them.
                let mut older = RailRows::default();
                for (index, shell) in panels.shells.iter().enumerate() {
                    if !model.shells.iter().any(|s| s.id == shell.id) {
                        older.push(agent_card::HEAD + agent_card::BOTTOM + 21., RailRow::Shell(index));
                    }
                }
                older
            } else if shared.is_some() && side != Side::Files {
                RailRows::default()
            } else {
                self.build_cards(p, panels, width)
            };
            &other
        };
        let body = Rect::new(side_area.x + 8., start, width, bottom - start);
        let strip = Rect::new(body.x, 0., width, body.h);
        let (tabs, rects) = if self.native {
            let [tasks, agents, shells, files] = tabs;
            let tabs = [
                tasks,
                agents,
                shells,
                files,
                (Side::Outputs, Segment::new(p, "Outputs", count(0, model.output_list.len()))),
            ];
            let rects = wrapped_rects(strip, p.px(), &tabs);
            (Vec::from(tabs), rects)
        } else {
            let rects = wrapped_rects(strip, p.px(), &tabs);
            (Vec::from(tabs), rects)
        };
        let strip_h = DIVIDER_H + rects.last().unwrap().bottom() + 6.;
        // Something that started or ended above moves the cards, not the reader.
        if let (Some(old), Some(new)) = (&self.last_cards, &ordered)
            && !Arc::ptr_eq(old, new)
        {
            let local = self.cards.offset - self.shared_prefix.unwrap_or(0.);
            self.cards.offset += old.placed.shift(&new.placed, local, self.cards.viewport.h);
        }
        self.last_cards = ordered.clone();
        self.layout_regions(body, details.height, strip_h, cards.height + shared_height);
        let opened = self.reveal.take().and_then(|key| ordered.as_ref()?.placed.of(&key));
        if let Some((start, end)) = shared.as_ref().and_then(|s| s.reveal).or(opened) {
            let prefix = self.shared_prefix.unwrap_or(0.);
            // Its end, but never at the price of its start.
            self.cards.offset = self
                .cards
                .offset
                .max(end + prefix - self.cards.viewport.h)
                .min(start + prefix)
                .clamp(0., self.cards.max);
        }

        let (details_clip, details_y, divider_y) = if self.shared_prefix.is_some() {
            let y = start - self.cards.offset;
            (body, y, y + details.height)
        } else {
            let viewport = self.details.viewport;
            (viewport, start - self.details.offset, viewport.bottom())
        };
        self.draw_rows(p, pal, panels, diff_colours, &details, details_clip, details_y);
        let tabs_clip = p.clip(body);
        p.fill(Rect::new(body.x + 6., divider_y + DIVIDER_H / 2., width - 12., p.px()), pal.line);
        for ((side, tab), mut r) in tabs.into_iter().zip(rects) {
            r.y += divider_y + DIVIDER_H;
            let hit = PanelHit::Tab(side);
            tab.draw(
                p,
                pal,
                r,
                State {
                    selected: self.selected(panels) == side,
                    hot: self.hover.as_ref() == Some(&hit),
                    pressed: self.pressed.as_ref() == Some(&hit),
                },
            );
            let y = r.y.max(start);
            let h = r.bottom().min(bottom) - y;
            if h > 0. {
                self.hits.push((Rect::new(r.x, y, r.w.min(body.right() - r.x), h), hit));
            }
        }
        p.restore(tabs_clip);
        let cards_y = self.cards.viewport.y + self.shared_prefix.unwrap_or(0.) - self.cards.offset;
        let vp = self.cards.viewport;
        let y = vp.y.max(cards_y);
        let h = vp.bottom().min(cards_y + shared_height) - y;
        if let Some(rows) = shared
            && h > 0.
        {
            self.shared.offset = y - cards_y;
            for (r, t) in self.shared.paint_lines(p, pal, &f, &rows, Rect::new(vp.x, y, vp.w, h)) {
                if let Target::Chat(Control::Detail(hit)) = t {
                    self.hits.push((r, PanelHit::Detail(hit)));
                }
            }
        }
        self.draw_rows(p, pal, panels, diff_colours, cards, vp, cards_y + shared_height);
        let allow_hover = !self.overlay_open();
        for (region, hit) in [(&mut self.details, PanelHit::DetailsScroll), (&mut self.cards, PanelHit::CardsScroll)] {
            if let Some(bar) = region.bar {
                let dragging = region.grab.is_some();
                let hot = dragging || (allow_hover && self.hover.as_ref() == Some(&hit));
                let alpha = region.visibility.observe(region.offset, hot, now, motion);
                // Keep a cue for details that continue below the fold.
                let alpha = if hit == PanelHit::DetailsScroll || self.shared_prefix.is_some() {
                    alpha.max(0.65)
                } else {
                    alpha
                };
                bar.draw(p, pal, region.offset, hot, dragging, alpha);
                self.hits.push((bar.track, hit));
            }
        }
        p.restore(clip);
    }

    fn layout_regions(&mut self, body: Rect, details_h: f32, strip_h: f32, cards_h: f32) {
        let available = body.h - strip_h - CHILD_H;
        let prefix = (available < SECTION_H).then_some(details_h + strip_h);

        // Translate the first visible card between card-local and whole-body
        // coordinates. Keep the independent details position while viewing cards.
        if prefix != self.shared_prefix {
            self.cards.grab = None;
            match (self.shared_prefix, prefix) {
                (None, Some(new)) => {
                    self.cards.offset =
                        if self.cards.offset > 0. { new + self.cards.offset } else { self.details.offset };
                }
                (Some(old), _) if self.cards.offset >= old => {
                    self.cards.offset += prefix.unwrap_or(0.) - old;
                }
                (Some(_), None) => {
                    self.details.offset = self.cards.offset;
                    self.cards.offset = 0.;
                }
                _ => {}
            }
            self.shared_prefix = prefix;
        }

        if let Some(prefix) = prefix {
            self.details.hide();
            self.cards.layout(body, prefix + cards_h);
        } else {
            let height = details_h.min(available);
            self.details.layout(Rect::new(body.x, body.y, body.w, height), details_h);
            let y = body.y + height + strip_h;
            self.cards.layout(Rect::new(body.x, y, body.w, body.bottom() - y), cards_h);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rows(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        panels: &PanelSnapshot,
        diff_colours: look::Diff,
        rows: &RailRows,
        body: Rect,
        origin: f32,
    ) {
        let body_clip = p.clip(body);
        let ink = diff_colours.on(pal.pane);
        let allow_hover = !self.overlay_open();
        let mut add_hit = |r: Rect, hit: PanelHit| -> bool {
            let y = r.y.max(body.y);
            let h = r.bottom().min(body.bottom()) - y;
            let hot = allow_hover && self.hover.as_ref() == Some(&hit);
            if h > 0.0 {
                self.hits.push((Rect::new(r.x, y, r.w, h), hit));
            }
            hot
        };

        for (y, _, h) in &rows.boxes {
            let r = Rect::new(body.x, origin + y, body.w, *h);
            if r.bottom() > body.y && r.y < body.bottom() {
                p.frame(r, 7., pal.pane, pal.line);
            }
        }
        let first = rows.items.partition_point(|(y, h, _)| origin + y + h < body.y);
        for (y, h, row) in &rows.items[first..] {
            let r = Rect::new(body.x, origin + *y, body.w, *h);
            if r.y > body.bottom() {
                break;
            }
            let boxed = rows.boxes.iter().any(|(top, head, all)| *y >= top + head - 0.1 && *y < top + all);
            let r = if boxed { Rect::new(r.x + BOX_INSET, r.y, (r.w - 2. * BOX_INSET).max(0.), r.h) } else { r };
            match row {
                RailRow::Rule => {
                    p.fill(Rect::new(r.x + 6.0, r.cy(), (r.w - 12.0).max(0.0), p.px()), pal.line);
                }
                RailRow::Section { section, title, note, folded } => {
                    let row_r = Rect::new(r.x, r.y + 2.0, r.w, r.h - 4.0);
                    let hot = add_hit(row_r, PanelHit::Fold(*section));
                    if hot {
                        p.rbox(row_r, 5.0, pal.hover);
                    }
                    let chevron = if *folded { glyph::RIGHT } else { glyph::DOWN };
                    p.icon(chevron, 10.0, row_r.right() - 10.0, row_r.cy() + 0.5, pal.faint);
                    let note_w = p.text_right(Face::Ui, 11.5, row_r.right() - 22.0, row_r.cy(), note, pal.muted);
                    let room = (row_r.w - 34.0 - note_w).max(0.0);
                    p.text(Face::Semibold, 12.5, row_r.x + 6.0, row_r.cy(), title, pal.text, room);
                }
                RailRow::ProgressBar { fraction, tone, marker } => {
                    let track = Rect::new(r.x + 6.0, r.y + 3.0, (r.w - 12.0).max(0.0), 4.0);
                    p.rbox(track, 2.0, pal.line);
                    if *fraction > 0.0 {
                        let fw = (track.w * fraction.clamp(0.0, 1.0)).round().max(4.0).min(track.w);
                        p.rbox(Rect::new(track.x, track.y, fw, track.h), 2.0, tone.color(pal));
                    }
                    if let Some(at) = marker {
                        p.fill(Rect::new(track.x + track.w * at - 1., track.y - 2., 2., 8.), pal.text);
                    }
                }
                RailRow::Stat { label, value, tone } => {
                    let vw = p.text_right(Face::Semibold, 11.5, r.right() - 6.0, r.cy(), value, tone.color(pal));
                    p.text(Face::Ui, 11.5, r.x + 6.0, r.cy(), label, pal.muted, (r.w - vw - 18.0).max(0.0));
                }
                RailRow::MutedNote(text) => {
                    p.paragraph(Face::Ui, 11.0, r.x + 6.0, r.y + 2.0, (r.w - 12.0).max(20.0), text, pal.muted);
                }
                RailRow::WarningLine { text, danger } => {
                    let color = if *danger { pal.danger } else { pal.warn };
                    p.icon(glyph::WARN, 11.0, r.x + 12.0, r.y + 9.0, color);
                    p.paragraph(Face::Ui, 11.0, r.x + 22.0, r.y + 2.0, (r.w - 28.0).max(20.0), text, color);
                }
                RailRow::Child(i) => {
                    let c = &panels.children[*i];
                    let key = Key::Child(c.id.clone());
                    let open = self.open.contains(&key);
                    let hot = add_hit(r, PanelHit::Box(key)) || panels.viewing.as_ref() == Some(&c.id);
                    // Model and effort, as a Claude agent card says them. A long model id is cut first,
                    // so the effort always shows.
                    let model = c
                        .model
                        .as_ref()
                        .map(|m| {
                            let effort = format!(" · {}", m.effort());
                            let room = Card::detail_rect(r).w - p.measure(Face::Ui, agent_card::DETAIL_SIZE, &effort);
                            let id = if p.measure(Face::Ui, agent_card::DETAIL_SIZE, &m.id) > room {
                                p.elide(Face::Ui, agent_card::DETAIL_SIZE, &m.id, room.max(0.0))
                            } else {
                                m.id.clone()
                            };
                            id + &effort
                        })
                        .unwrap_or_default();
                    // Give the task the full card width, clear of the running timer.
                    let label = child_label(c);
                    let detail = [first_line(&label), first_line(&model), &c.id]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let card = Card::from_session(
                        "Subagent".into(),
                        detail,
                        status(c.state, "Completed", self.native),
                        (c.started > 0).then_some(c.started),
                        c.ended,
                    )
                    .expandable();
                    draw_box(p, pal, r, &card, hot, open);
                }
                RailRow::Worker(i) => {
                    let run = &panels.workers[*i];
                    let key = Key::Worker(run.job.clone());
                    let open = self.open.contains(&key);
                    let hot = add_hit(r, PanelHit::Box(key));
                    let card = worker_card(run).expandable();
                    draw_box(p, pal, r, &card, hot, open);
                }
                RailRow::Gap => {}
                RailRow::Fact { label, value } => boxes::paint_fact(p, pal, r, label, value),
                RailRow::BoxText { text, muted } => boxes::paint_text(p, pal, r, text, *muted),
                RailRow::Acts { key, stamp, acts } => {
                    for (at, label, act) in acts {
                        let b = Rect::new(r.x + at.x, r.y + at.y, at.w, at.h);
                        let hot = add_hit(b, PanelHit::Act(key.clone(), *stamp, *act));
                        runs::paint_action(p, pal, b, label, hot);
                    }
                }
                RailRow::Flow(i) => {
                    let flow = &panels.flows[*i];
                    let key = Key::Flow(flow.run.run_id.clone());
                    let open = self.open.contains(&key);
                    let hot = add_hit(r, PanelHit::Box(key));
                    let card = flow_card(flow);
                    draw_head(p, pal, r, &card, hot, open);
                    let d = Card::detail_rect(r);
                    for (i, line) in card.detail.lines().take(3).enumerate() {
                        // What it expects in fewer words, where the card is too narrow for the sentence.
                        let short = flow_expects(flow, true)
                            .filter(|_| i == 2 && p.measure(Face::Ui, agent_card::DETAIL_SIZE, line) > d.w);
                        let line = short.as_deref().unwrap_or(line);
                        p.text(Face::Ui, agent_card::DETAIL_SIZE, d.x, d.y + 9. + 20. * i as f32, line, pal.text, d.w);
                    }
                }
                RailRow::FlowPhase { title, note, current } => {
                    runs::paint_phase(p, pal, r, r.x + 10.0, title, note, *current);
                }
                RailRow::FlowAgent { child, mark, label, note, busy } => {
                    let row = Rect::new(r.x + 6.0, r.y + 1.0, (r.w - 6.0).max(0.0), r.h - 2.0);
                    // One whose conversation is there opens it, as its own card does.
                    let opens = child.as_ref().filter(|id| panels.children.iter().any(|c| &c.id == *id));
                    let hot = opens.is_some_and(|id| add_hit(row, PanelHit::Child(id.clone())));
                    runs::paint_agent(p, pal, row, hot, mark, label, note, *busy);
                }
                RailRow::FlowActs { id, acts } => {
                    let mut x = r.x + 10.0;
                    for (label, act) in acts {
                        let w = runs::action_width(p, label);
                        let b = Rect::new(x, r.y + 3.0, w.min((r.right() - x).max(0.0)), r.h - 8.0);
                        if b.w > 5.0 {
                            let hot = add_hit(b, PanelHit::FlowAct(id.clone(), *act));
                            runs::paint_action(p, pal, b, label, hot);
                        }
                        x += w + 4.0;
                    }
                }
                RailRow::Shell(i) => {
                    let shell = &panels.shells[*i];
                    let card = Card::from_session(
                        if shell.is_call {
                            agent_card::MCP_TASK
                        } else if shell.script {
                            "Script"
                        } else {
                            "Shell"
                        }
                        .into(),
                        shell.title.clone(),
                        status(shell.state, "Finished", self.native),
                        shell.started,
                        shell.ended,
                    );
                    draw_card(p, pal, r, &card, false, 1);
                }
                RailRow::Todo { index, label, status, expanded } => {
                    let row_r = Rect::new(r.x, r.y + 1.0, r.w, r.h - 2.0);
                    let hot = add_hit(row_r, PanelHit::Todo(*index));
                    if hot || *expanded {
                        p.rbox(row_r, 5.0, if hot { pal.hover } else { pal.on });
                    }
                    let ground = if hot {
                        pal.hover
                    } else if *expanded {
                        pal.on
                    } else {
                        pal.pane
                    };
                    let dot = Rect::new(row_r.x + 6.0, row_r.cy() - 7.5, 15.0, 15.0);
                    match status {
                        TodoStatus::Completed => {
                            p.rbox(dot, 7.5, mix(ground, pal.accent, 0.28));
                            p.icon(glyph::CHECK, 9.5, dot.cx(), dot.cy(), pal.accent);
                        }
                        TodoStatus::InProgress => {
                            p.rbox(dot, 7.5, pal.accent);
                            p.rbox(dot.inset(1.5), 6.0, ground);
                            p.rbox(dot.inset(4.5), 3.0, pal.accent);
                        }
                        TodoStatus::Pending => {
                            p.rbox(dot, 7.5, pal.faint);
                            p.rbox(dot.inset(1.5), 6.0, ground);
                        }
                        TodoStatus::Cancelled => {
                            p.rbox(dot, 7.5, pal.line);
                            p.text_center(Face::Semibold, 10.0, dot, "−", pal.muted);
                        }
                    }
                    let (face, text_ink) = match status {
                        TodoStatus::Completed | TodoStatus::Cancelled => (Face::Ui, pal.muted),
                        TodoStatus::InProgress => (Face::Semibold, pal.text),
                        TodoStatus::Pending => (Face::Ui, pal.text),
                    };
                    p.text(face, 12.0, row_r.x + 28.0, row_r.cy(), label, text_ink, (row_r.w - 34.0).max(0.0));
                }
                RailRow::File { index, name, status, added, removed } => {
                    let row_r = Rect::new(r.x, r.y + 1.0, r.w, r.h - 2.0);
                    let hot = add_hit(row_r, PanelHit::File(*index));
                    if hot {
                        p.rbox(row_r, 5.0, pal.hover);
                    }
                    match status {
                        FileDiffStatus::Added => {
                            p.text_center(
                                Face::Semibold,
                                12.0,
                                Rect::new(row_r.x + 6.0, row_r.y, 16.0, row_r.h),
                                "+",
                                ink.add,
                            );
                        }
                        FileDiffStatus::Deleted => {
                            p.text_center(
                                Face::Semibold,
                                12.0,
                                Rect::new(row_r.x + 6.0, row_r.y, 16.0, row_r.h),
                                "−",
                                ink.del,
                            );
                        }
                        FileDiffStatus::Modified => {
                            p.icon(glyph::DOC, 13.0, row_r.x + 14.0, row_r.cy(), pal.muted);
                        }
                    }
                    let end = row_r.right() - 6.0;
                    let minus_w = p.text_right(Face::Semibold, 11.0, end, row_r.cy(), &format!("−{removed}"), ink.del);
                    let plus_w = p.text_right(
                        Face::Semibold,
                        11.0,
                        end - minus_w - 5.0,
                        row_r.cy(),
                        &format!("+{added}"),
                        ink.add,
                    );
                    let room = (end - minus_w - plus_w - 14.0 - (row_r.x + 26.0)).max(0.0);
                    p.text(
                        Face::Ui,
                        12.0,
                        row_r.x + 26.0,
                        row_r.cy(),
                        name,
                        if hot { pal.accent } else { pal.text },
                        room,
                    );
                }
                RailRow::Mcp { name, status_label, dot_tone, retry } => {
                    let dot_color = match dot_tone {
                        McpDotTone::Connected => ink.add,
                        McpDotTone::Pending => pal.accent,
                        McpDotTone::Disabled => pal.faint,
                        McpDotTone::NeedsAuth => pal.warn,
                        McpDotTone::Failed => pal.danger,
                    };
                    p.rbox(Rect::new(r.x + 8.0, r.cy() - 4.0, 8.0, 8.0), 4.0, dot_color);
                    let mut right = r.right() - 6.0;
                    if let Some((id, generation)) = retry {
                        let button = Rect::new(right - 46., r.y + 1., 46., r.h - 2.);
                        let hot = add_hit(button, PanelHit::RetryMcp(id.clone(), *generation));
                        runs::paint_action(p, pal, button, "Retry", hot);
                        right = button.x - 5.;
                    }
                    let sw = p.text_right(Face::Ui, 11.0, right, r.cy(), status_label, pal.muted);
                    p.text(Face::Ui, 12.0, r.x + 22.0, r.cy(), name, pal.text, (right - r.x - sw - 24.0).max(0.0));
                }
            }
        }
        p.restore(body_clip);
    }
    /// Draws any open modal overlay (Diff View) over the whole pane.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_overlays(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        area: Rect,
        panels: &PanelSnapshot,
        diff_colours: look::Diff,
        now: Instant,
        motion: bool,
    ) {
        if self.diff_overlay.is_open() {
            let files = match &panels.diff {
                DiffLoadState::Ready(f) => f.as_slice(),
                _ => &[],
            };
            self.diff_overlay.draw(p, pal, area, files, diff_colours, now, motion);
        }
    }

    /// Update the order keys and counts when publishers deliver panel data, outside paint.
    pub fn observe_order(&mut self, panels: &PanelSnapshot) {
        self.agent_revision = order::Order::agents_revision(panels, &self.open);
        self.shell_revision = order::Order::shells_revision(panels);
        self.agent_count = agents_count(panels);
        self.shell_count = (panels.shells.iter().filter(|s| s.state.active()).count(), panels.shells.len());
        self.agent_timer = panels.children.iter().any(|c| c.state.active() && c.started > 0)
            || panels.flows.iter().any(|f| f.state.active())
            || panels.workers.iter().any(WorkerRun::live);
        self.shell_timer = panels.shells.iter().any(|s| s.state.active() && s.started.is_some());
    }

    pub fn timer_visible(&self, panels: &PanelSnapshot) -> bool {
        match self.selected(panels) {
            Side::Agents => self.agent_timer,
            Side::Shells => self.shell_timer,
            _ => false,
        }
    }

    pub(super) fn selected(&self, panels: &PanelSnapshot) -> Side {
        self.side.unwrap_or_else(|| {
            if self.native && !panels.todos.is_empty() {
                Side::Tasks
            } else if !panels.children.is_empty() || !panels.flows.is_empty() || !panels.workers.is_empty() {
                Side::Agents
            } else if self.shell_count.0 > 0 {
                Side::Shells
            } else if !panels.todos.is_empty() {
                Side::Tasks
            } else if !panels.shells.is_empty() {
                Side::Shells
            } else if self.has_outputs && matches!(panels.diff, DiffLoadState::Idle) {
                Side::Outputs
            } else {
                Side::Files
            }
        })
    }
    fn ordered_cards(
        &mut self,
        p: &mut Painter,
        panels: &PanelSnapshot,
        folder: &Path,
        width: f32,
        now_ms: i64,
    ) -> Option<Arc<RailRows>> {
        type BuildOrder = fn(&mut order::Order, &PanelSnapshot, i64) -> Vec<order::Entry>;
        let (cache, revision, height, empty, order): (_, _, _, _, BuildOrder) = match self.selected(panels) {
            Side::Agents => {
                (&mut self.agent_rows, self.agent_revision, CHILD_H, "No agents yet.", order::Order::agents)
            }
            Side::Shells => (
                &mut self.shell_rows,
                self.shell_revision,
                agent_card::HEAD + agent_card::BOTTOM + 21.,
                "No shells or scripts yet.",
                order::Order::shells,
            ),
            _ => return None,
        };
        // Only an open box's text depends on the width.
        let revision = (revision, if self.open.is_empty() { 0 } else { width.to_bits() });
        if let Some((cached, rows)) = cache
            && *cached == revision
        {
            return Some(rows.clone());
        }
        let mut rows = RailRows::default();
        let entries = order(&mut self.order, panels, now_ms);
        let mut placed = Vec::with_capacity(entries.len());
        for entry in entries {
            if !rows.items.is_empty() {
                rows.height += agent_card::GAP;
            }
            let y = rows.height;
            let open = self.open.contains(&entry.key);
            let height = match entry.row() {
                RailRow::Child(i) if open => open_head_h(p, width, &child_label(&panels.children[i])),
                RailRow::Worker(i) if open => {
                    open_head_h(p, width, worker_card(&panels.workers[i]).detail.lines().next().unwrap_or(""))
                }
                _ => height,
            };
            rows.push(height, entry.row());
            // What an open box holds goes with its head, in one frame.
            if open {
                let (key, confirm) = (&entry.key, self.confirm.as_ref());
                let loaded = self.loaded.contains(key);
                match entry.row() {
                    RailRow::Child(i) => {
                        let c = &panels.children[i];
                        let viewing = panels.viewing.as_ref() == Some(&c.id);
                        let body = boxes::child(c, folder, self.native, viewing, loaded, confirm);
                        boxes::push(&mut rows, p, width, key, body);
                    }
                    RailRow::Worker(i) => {
                        let run = &panels.workers[i];
                        let body = boxes::worker(run, self.worker_texts.get(&run.job), loaded, self.native, confirm);
                        boxes::push(&mut rows, p, width, key, body);
                    }
                    RailRow::Flow(i) => {
                        rows.push(4., RailRow::Gap);
                        flow_rows(&mut rows, &panels.flows[i]);
                        rows.push(6., RailRow::Gap);
                    }
                    _ => {}
                }
                let all = rows.height - y;
                rows.boxes.push((y, height, all));
            }
            let all = rows.height - y;
            placed.push((entry, y, all));
        }
        rows.placed = order::Placed::new(placed.into_iter());
        if rows.items.is_empty() {
            rows.push(30., RailRow::MutedNote(empty.into()));
        }
        let rows = Arc::new(rows);
        *cache = Some((revision, rows.clone()));
        Some(rows)
    }

    fn build_cards(&self, p: &mut Painter, panels: &PanelSnapshot, width: f32) -> RailRows {
        let mut out = RailRows::default();
        let text_w = (width - 12.0).max(40.0);
        let side = self.selected(panels);
        if side == Side::Tasks && !panels.todos.is_empty() {
            let done = panels.todos.iter().filter(|t| t.status == TodoStatus::Completed).count();
            let total = panels.todos.len();
            out.push(
                12.0,
                RailRow::ProgressBar { marker: None, fraction: done as f32 / total as f32, tone: BarTone::Accent },
            );
            for (idx, todo) in panels.todos.iter().enumerate() {
                let expanded = self.expanded_todos.contains(&idx);
                let first = first_line(&todo.content).to_owned();
                out.push(ITEM_H, RailRow::Todo { index: idx, label: first, status: todo.status, expanded });
                if expanded {
                    let h = p.paragraph_height(Face::Ui, 11.0, text_w, &todo.content) + 6.0;
                    out.push(h, RailRow::MutedNote(todo.content.clone()));
                }
            }
        }

        if side == Side::Files {
            out.push(18.0, RailRow::MutedNote("Latest turn".to_owned()));
            match &panels.diff {
                DiffLoadState::Idle => {
                    out.push(20.0, RailRow::MutedNote("No changes yet.".to_owned()));
                }
                DiffLoadState::Ready(files) if files.is_empty() => {
                    out.push(20.0, RailRow::MutedNote("No file changes in latest turn.".to_owned()));
                }
                DiffLoadState::Ready(files) => {
                    for (idx, f) in files.iter().enumerate() {
                        let name = Path::new(&f.file).file_name().and_then(|s| s.to_str()).unwrap_or(&f.file);
                        out.push(
                            ITEM_H,
                            RailRow::File {
                                index: idx,
                                name: first_line(name).to_owned(),
                                status: f.status,
                                added: f.additions,
                                removed: f.deletions,
                            },
                        );
                    }
                }
            }
        }

        if out.items.is_empty() {
            out.push(
                30.,
                RailRow::MutedNote(
                    match side {
                        Side::Tasks => "No tasks yet.",
                        Side::Agents => "No agents yet.",
                        _ => "No shells or scripts yet.",
                    }
                    .into(),
                ),
            );
        }
        out
    }
    fn build_details(&self, p: &mut Painter, panels: &PanelSnapshot, width: f32) -> RailRows {
        let mut out = RailRows::default();
        let text_w = (width - 12.0).max(40.0);
        let warn_w = (width - 28.0).max(40.0);
        let mut started = false;
        let mut push_section = |out: &mut RailRows, section: Section, title: &'static str, note: String| -> bool {
            if std::mem::replace(&mut started, true) {
                out.push(DIVIDER_H, RailRow::Rule);
            }
            let folded = self.folded.contains(&section);
            out.push(SECTION_H, RailRow::Section { section, title, note, folded });
            !folded
        };
        // 1. Context section
        let ctx = &panels.context;
        let ctx_note = match ctx.percent {
            Some(pct) => claude_switch_core::rollover::size_label(format!("{pct}%"), ctx.tokens_estimated),
            None if ctx.compacted_waiting => "Compacted".to_owned(),
            None => ctx.tokens.map(|t| token_label(ctx, t)).unwrap_or_else(|| "—".to_owned()),
        };
        if push_section(&mut out, Section::Context, "Context", ctx_note) {
            if let Some(pct) = ctx.percent {
                let tone = if pct >= 80 {
                    BarTone::Danger
                } else if pct >= 65 {
                    BarTone::Warn
                } else {
                    BarTone::Accent
                };
                out.push(
                    12.0,
                    RailRow::ProgressBar {
                        marker: self.compaction.as_ref().and_then(|(_, m)| *m),
                        fraction: pct as f32 / 100.0,
                        tone,
                    },
                );
            }
            let tok_val = match (ctx.tokens, ctx.limit) {
                (Some(t), Some(l)) => format!("{} / {}", token_label(ctx, t), format_compact_tokens(l)),
                (Some(t), None) => format!("{} (limit ?)", token_label(ctx, t)),
                (None, Some(l)) if ctx.compacted_waiting => format!("— / {} (compacted)", format_compact_tokens(l)),
                (None, _) if ctx.compacted_waiting => "Awaiting next step".to_owned(),
                (None, Some(l)) => format!("— / {}", format_compact_tokens(l)),
                (None, None) => "—".to_owned(),
            };
            out.push(ROW_H, RailRow::Stat { label: Cow::Borrowed("Tokens"), value: tok_val, tone: StatTone::Normal });

            if let Some((note, _)) = &self.compaction {
                let h = p.paragraph_height(Face::Ui, 11., text_w, note) + 6.;
                out.push(h, RailRow::MutedNote(note.clone()));
            }
            let usd = ctx.total_cost_usd();
            let cost_val = match ctx.estimated.or(ctx.side_cost_nanos.map(|_| true)) {
                Some(false) if usd > 0. => format!("~{} (incomplete)", format_usd(usd)),
                Some(false) => "unknown (incomplete)".to_owned(),
                Some(true) => format!("~{} (estimate)", format_usd(usd)),
                None => format_usd(usd),
            };
            out.push(ROW_H, RailRow::Stat { label: Cow::Borrowed("Cost"), value: cost_val, tone: StatTone::Normal });
            if ctx.descendant_count > 0 {
                out.push(
                    ROW_H,
                    RailRow::Stat {
                        label: Cow::Borrowed("Subagents"),
                        value: format!("~{} (known)", format_usd(ctx.descendant_cost_nanos as f64 / 1e9)),
                        tone: StatTone::Muted,
                    },
                );
            }
            if ctx.side_tokens > 0 {
                out.push(
                    ROW_H,
                    RailRow::Stat {
                        label: Cow::Borrowed("Side question tokens"),
                        value: format_compact_tokens(ctx.side_tokens),
                        tone: StatTone::Muted,
                    },
                );
            }

            if ctx.writer != Default::default() {
                out.push(
                    ROW_H,
                    RailRow::Stat {
                        label: Cow::Borrowed("Summary writer"),
                        value: ctx.writer.label(),
                        tone: StatTone::Normal,
                    },
                );
                if ctx.writer.cost_nanos > 0 && ctx.estimated == Some(false) {
                    out.push(
                        ROW_H,
                        RailRow::Stat {
                            label: Cow::Borrowed("Writer cost"),
                            value: format_usd(ctx.writer.cost_nanos as f64 / 1e9),
                            tone: StatTone::Normal,
                        },
                    );
                }
            }

            if let Some(b) = ctx.step_breakdown {
                let cache = b.cache_read.saturating_add(b.cache_write);
                let mut parts = vec![
                    format!("In {}", format_compact_tokens(b.input)),
                    format!("Out {}", format_compact_tokens(b.output)),
                ];
                if let Some(thinking) = b.reasoning {
                    parts.push(format!("Thinking {}", format_compact_tokens(thinking)));
                }
                if cache > 0 {
                    parts.push(format!("Cache {}", format_compact_tokens(cache)));
                }
                let line = parts.join(" · ");
                let h = p.paragraph_height(Face::Ui, 11.0, text_w, &line) + 6.0;
                out.push(h, RailRow::MutedNote(line));
            }
        }

        // 2. MCP server statuses and retry for failed native servers
        let mcp_note = match &panels.mcp {
            McpLoadState::Loading => "…".to_owned(),
            McpLoadState::Ready(list) => {
                if list.is_empty() {
                    "0".to_owned()
                } else {
                    let ok = list.iter().filter(|s| matches!(s.status, McpStatus::Connected)).count();
                    format!("{ok}/{}", list.len())
                }
            }
        };
        if push_section(&mut out, Section::Mcp, "MCP", mcp_note) {
            match &panels.mcp {
                McpLoadState::Loading => {
                    out.push(20.0, RailRow::MutedNote("Loading MCP servers…".to_owned()));
                }
                McpLoadState::Ready(list) if list.is_empty() => {
                    out.push(20.0, RailRow::MutedNote("No MCP servers configured.".to_owned()));
                }
                McpLoadState::Ready(list) => {
                    for srv in list {
                        let dot_tone = match &srv.status {
                            McpStatus::Connected => McpDotTone::Connected,
                            McpStatus::Pending => McpDotTone::Pending,
                            McpStatus::Disabled => McpDotTone::Disabled,
                            McpStatus::NeedsAuth(_) => McpDotTone::NeedsAuth,
                            McpStatus::Failed(..) => McpDotTone::Failed,
                            McpStatus::Other(_) => McpDotTone::Disabled,
                        };
                        out.push(
                            ROW_H,
                            RailRow::Mcp {
                                name: srv.display_name().to_owned(),
                                status_label: srv.status.label().to_owned(),
                                dot_tone,
                                retry: match srv.status {
                                    McpStatus::Failed(_, generation) if self.native => {
                                        Some((srv.name.clone(), generation))
                                    }
                                    _ => None,
                                },
                            },
                        );
                        if let Some(err) = srv.status.error() {
                            let h = p.paragraph_height(Face::Ui, 11.0, warn_w, err) + 6.0;
                            out.push(
                                h,
                                RailRow::WarningLine {
                                    text: err.to_owned(),
                                    danger: matches!(srv.status, McpStatus::Failed(..)),
                                },
                            );
                        }
                    }
                }
            }
        }

        out
    }
}

#[derive(Default)]
struct RailRows {
    items: Vec<(f32, f32, RailRow)>,
    height: f32,
    /// The open boxes: the top, the head's height and the whole one's.
    boxes: Vec<(f32, f32, f32)>,
    placed: order::Placed,
}

impl RailRows {
    fn push(&mut self, h: f32, row: RailRow) {
        self.items.push((self.height, h, row));
        self.height += h;
    }
}

#[derive(Clone, Copy)]
enum BarTone {
    Accent,
    Warn,
    Danger,
}

impl BarTone {
    fn color(self, pal: &Palette) -> Rgb {
        match self {
            BarTone::Accent => pal.accent,
            BarTone::Warn => pal.warn,
            BarTone::Danger => pal.danger,
        }
    }
}

#[derive(Clone, Copy)]
enum StatTone {
    Normal,
    Muted,
    Warn,
    Danger,
}

impl StatTone {
    fn color(self, pal: &Palette) -> Rgb {
        match self {
            StatTone::Normal => pal.text,
            StatTone::Muted => pal.muted,
            StatTone::Warn => pal.warn,
            StatTone::Danger => pal.danger,
        }
    }
}

#[derive(Clone, Copy)]
enum McpDotTone {
    Connected,
    Pending,
    Disabled,
    NeedsAuth,
    Failed,
}

enum RailRow {
    Rule,
    Section {
        section: Section,
        title: &'static str,
        note: String,
        folded: bool,
    },
    ProgressBar {
        fraction: f32,
        marker: Option<f32>,
        tone: BarTone,
    },
    Stat {
        label: Cow<'static, str>,
        value: String,
        tone: StatTone,
    },
    MutedNote(String),
    WarningLine {
        text: String,
        danger: bool,
    },
    Child(usize),
    /// A worker job's card, by its place in `PanelSnapshot::workers`.
    Worker(usize),
    /// A workflow's card, by its place in `PanelSnapshot::flows`.
    Flow(usize),
    /// A step of an open workflow: its id and kind, and where it stands.
    FlowPhase {
        title: String,
        note: String,
        current: bool,
    },
    /// An agent of a step. `child`: its conversation, when it started one.
    FlowAgent {
        child: Option<String>,
        mark: &'static str,
        label: String,
        note: String,
        busy: bool,
    },
    /// The buttons under an open workflow.
    FlowActs {
        id: String,
        acts: Vec<(&'static str, FlowAct)>,
    },
    /// Room between a box's frame and its rows.
    Gap,
    Fact {
        label: &'static str,
        value: String,
    },
    BoxText {
        text: String,
        muted: bool,
    },
    /// An open box's buttons, each placed in the row.
    Acts {
        key: Key,
        stamp: i64,
        acts: Vec<(Rect, &'static str, boxes::Act)>,
    },
    Shell(usize),
    Todo {
        index: usize,
        label: String,
        status: TodoStatus,
        expanded: bool,
    },
    File {
        index: usize,
        name: String,
        status: FileDiffStatus,
        added: usize,
        removed: usize,
    },
    Mcp {
        name: String,
        status_label: String,
        dot_tone: McpDotTone,
        retry: Option<(String, u64)>,
    },
}

// ---- shared formatting & bar painting helpers -----------------------------------------------

pub(super) fn compaction_note(
    mode: claude_switch_core::compact::AutoHandover,
    point: claude_switch_core::compact::HardPoint,
    window: Option<u64>,
    writer: claude_switch_core::helpers::Writer,
) -> (String, Option<f32>) {
    use claude_switch_core::{compact::AutoHandover, helpers::Writer};
    if mode == AutoHandover::Off {
        return ("Automatic compaction off".into(), None);
    }
    let limit = claude_switch_agent::config::effective_window(window);
    let tokens = if mode == AutoHandover::Ask {
        claude_switch_agent::compaction::threshold(point, window)
    } else {
        claude_switch_agent::compaction::running_point(point, window)
    };
    let writer = match writer {
        Writer::OpenCode(model) => model,
        Writer::Claude => "Claude Code".to_owned(),
    };
    let action = if mode == AutoHandover::Ask { "Asks to compact" } else { "Compacts" };
    let Some(tokens) = tokens else { return (format!("{action} when full\nSummary by {writer}"), None) };
    let fraction = tokens as f32 / limit.max(1) as f32;
    let amount = format_compact_tokens(tokens);
    (format!("{action} at {amount} ({:.0}%)\nSummary by {writer}", fraction * 100.), Some(fraction))
}

#[test]
fn native_compaction_text_tracks_the_running_point_and_writer() {
    use claude_switch_core::{
        compact::{AutoHandover, HardPoint},
        helpers::Writer,
    };
    let note =
        |mode, point| compaction_note(mode, point, Some(1_000_000), Writer::OpenCode("deepseek/deepseek-flash".into()));
    assert_eq!(
        note(AutoHandover::Automatic, HardPoint::Tokens(400_000)),
        ("Compacts at 400k (40%)\nSummary by deepseek/deepseek-flash".into(), Some(0.4))
    );
    assert!(note(AutoHandover::Automatic, HardPoint::Percent(60)).0.starts_with("Compacts at 600k (60%)"));
    assert!(note(AutoHandover::Automatic, HardPoint::Percent(95)).0.starts_with("Compacts at 800k (80%)"));
    assert_eq!(note(AutoHandover::Off, HardPoint::Percent(60)), ("Automatic compaction off".into(), None));
}

/// Compact token formatting matching Claude Chat’s context chip.
pub(super) fn format_compact_tokens(n: u64) -> String {
    for (unit, suffix) in [(1_000_000_000, "B"), (1_000_000, "M"), (1_000, "k")] {
        if n >= unit {
            let value = n / unit;
            return if value < 100 {
                format!("{value}.{}{suffix}", (n % unit) / (unit / 10))
            } else {
                format!("{value}{suffix}")
            };
        }
    }
    n.to_string()
}

pub(super) fn format_usd(cost: f64) -> String {
    if !cost.is_finite() || cost <= 0.0 {
        "$0.00".to_owned()
    } else if cost < 0.01 {
        format!("${cost:.4}")
    } else {
        format!("${cost:.2}")
    }
}

fn token_label(ctx: &ContextUsage, tokens: u64) -> String {
    claude_switch_core::rollover::size_label(format_compact_tokens(tokens), ctx.tokens_estimated)
}

fn context_chip_label(ctx: &ContextUsage) -> String {
    match (ctx.tokens, ctx.percent) {
        (Some(t), Some(pct)) => format!("{} · {pct}%", token_label(ctx, t)),
        (Some(t), None) => token_label(ctx, t),
        (None, _) if ctx.compacted_waiting => "Compacted".to_owned(),
        (None, _) => "Details".to_owned(),
    }
}

fn first_line(text: &str) -> &str {
    text.trim().split(['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}']).next().unwrap_or("")
}
