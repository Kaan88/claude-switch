//! OpenCode chat side panel. Context, optional Magic Context and MCP sit above
//! the Tasks, Agents, Shells and Files tabs. Details and cards scroll independently
//! around the fixed tabs, sharing a scrollbar only in exceptionally short panels.

mod diff_view;
mod magic_popup;
mod order;
#[cfg(test)]
mod shots;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, mix, rgb};
use mdshared_ui::glyph;
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use crate::opencode_chat::magic_context::SidebarSnapshot;
use crate::opencode_chat::panels::ChildState;
use crate::opencode_chat::panels::{
    ContextUsage, DiffLoadState, FileDiffStatus, FlowAct, FlowRun, FlowRunState, MagicContextSidebarState,
    McpLoadState, McpStatus, PanelSnapshot, TodoStatus, WorkerRun,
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

use self::diff_view::DiffOverlay;
use self::magic_popup::{MagicContextPopup, PopupAction};

const HEADER_H: f32 = 34.0;
const SECTION_H: f32 = 30.0;
const ROW_H: f32 = 24.0;
const ITEM_H: f32 = 28.0;
const CHIP_H: f32 = 24.0;
const CHILD_H: f32 = agent_card::HEAD + agent_card::BOTTOM + 60.;
const DIVIDER_H: f32 = 11.;

/// Exact category palette shared with Magic Context's TUI sidebar and status dialog
/// (`src/tui/slots/sidebar-content.tsx` & `src/shared/status-view.ts`).
pub(super) const MC_COLOR_SYSTEM: Rgb = rgb(0xc084fc);
pub(super) const MC_COLOR_DOCS: Rgb = rgb(0x22d3ee);
pub(super) const MC_COLOR_COMPARTMENTS: Rgb = rgb(0x60a5fa);
pub(super) const MC_COLOR_FACTS: Rgb = rgb(0xfbbf24);
pub(super) const MC_COLOR_MEMORIES: Rgb = rgb(0x34d399);
pub(super) const MC_COLOR_PROFILE: Rgb = rgb(0xa3e635);
pub(super) const MC_COLOR_CONVERSATION: Rgb = rgb(0xf87171);
pub(super) const MC_COLOR_TOOL_CALLS: Rgb = rgb(0xfb923c);
pub(super) const MC_COLOR_TOOL_DEFS: Rgb = rgb(0xf472b6);

#[derive(Clone, Copy)]
pub(super) struct CategorySegment {
    pub label: &'static str,
    pub tokens: u64,
    pub color: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Section {
    Context,
    MagicContext,

    Mcp,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PanelEvent {
    None,
    Redraw,
    Command(Command),
    /// Show this worker job (by id, in this state folder when known) in the Workers tab.
    WorkerJob(String, Option<std::path::PathBuf>),
    DiffComment(crate::opencode_chat::panels::DiffComment),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PanelHit {
    ToggleChip,
    CloseRail,
    Tab(Side),
    Fold(Section),
    Child(String),
    StopChild(String, i64),
    /// A worker job's card, by its job id.
    Worker(String),
    /// A workflow's card, by its id: opens and closes its steps.
    Flow(String),
    /// A button under an open workflow.
    FlowAct(String, FlowAct),
    Todo(usize),
    File(usize),
    RefreshDiff,
    RefreshMcp,
    MagicDetails,
    MagicRefresh,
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
}

#[derive(Default)]
pub(super) struct SidePanel {
    pub(super) native: bool,
    pub(super) compaction: Option<(String, Option<f32>)>,
    /// `None` = auto (open on wide screens when panel has content); `Some(bool)` = user choice.
    choice: Option<bool>,
    side: Option<Side>,
    folded: BTreeSet<Section>,
    expanded_todos: BTreeSet<usize>,
    /// The workflows whose steps are shown, by id.
    open_flows: BTreeSet<String>,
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
    agent_rows: Option<(u64, Arc<RailRows>)>,
    shell_rows: Option<(u64, Arc<RailRows>)>,
    /// Height before the cards when the whole body shares the cards scrollbar.
    shared_prefix: Option<f32>,
    rail_rect: Rect,
    chip_rect: Rect,
    hits: Vec<(Rect, PanelHit)>,
    hover: Option<PanelHit>,
    pressed: Option<PanelHit>,
    diff_overlay: DiffOverlay,
    magic_popup: MagicContextPopup,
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
    c.state.active() && c.name != "workflow"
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

fn draw_card(p: &mut Painter, pal: &Palette, frame: Rect, card: Card, hot: bool, opens: bool) {
    card.paint_heading(p, pal, frame, hot, opens, false);
    let d = Card::detail_rect(frame);
    for (i, line) in card.detail.lines().take(if opens { 3 } else { 1 }).enumerate() {
        p.text(Face::Ui, agent_card::DETAIL_SIZE, d.x, d.y + 9. + 20. * i as f32, line, pal.text, d.w);
    }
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
        }
    }

    pub(super) fn restore_state(&mut self, state: PanelState) {
        self.choice = state.choice;
        self.side = state.side;
        self.folded = state.folded;
        self.expanded_todos = state.expanded_todos;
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
            None => area.w >= 900.0 && panels.has_content(),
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
        self.diff_overlay.is_open() || self.magic_popup.open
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
    pub fn open_magic_popup(&mut self) {
        self.magic_popup.open();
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
        self.hits.iter().find_map(|(r, h)| matches!(h, PanelHit::StopChild(..)).then_some(*r))
    }

    #[cfg(test)]
    pub fn child_rect(&self) -> Option<Rect> {
        self.hits.iter().find_map(|(r, h)| matches!(h, PanelHit::Child(_)).then_some(*r))
    }
    #[cfg(test)]
    pub fn tab_rect(&self, side: Side) -> Option<Rect> {
        self.hits.iter().find_map(|(r, h)| (*h == PanelHit::Tab(side)).then_some(*r))
    }
    #[cfg(test)]
    pub fn file_hit_rect(&self, index: usize) -> Option<Rect> {
        self.hits.iter().rev().find_map(|(r, h)| (*h == PanelHit::File(index)).then_some(*r))
    }

    #[cfg(test)]
    pub fn magic_details_rect(&self) -> Option<Rect> {
        self.hits.iter().rev().find_map(|(r, h)| (*h == PanelHit::MagicDetails).then_some(*r))
    }

    pub fn scroll_tick(&mut self, now: Instant) -> bool {
        let rail = self.details.visibility.expire(now) | self.cards.visibility.expire(now);
        let diff = self.diff_overlay.visibility.expire(now);
        let popup = self.magic_popup.visibility.expire(now);
        rail || diff || popup
    }

    pub fn deadline(&self) -> Option<Instant> {
        [
            self.details.visibility.deadline(),
            self.cards.visibility.deadline(),
            self.diff_overlay.deadline(),
            self.magic_popup.deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn cancel(&mut self) -> bool {
        let mut changed = self.pressed.take().is_some();
        changed |= self.details.grab.take().is_some();
        changed |= self.cards.grab.take().is_some();
        changed |= self.diff_overlay.cancel();
        changed |= self.magic_popup.cancel();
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
        if self.magic_popup.open {
            return Some(self.magic_popup.cursor(x, y));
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
        if self.magic_popup.open {
            return if self.magic_popup.pointer_move(x, y) { PanelEvent::Redraw } else { PanelEvent::None };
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

    pub fn pointer_press(&mut self, x: f32, y: f32, button: Button, mods: Mods) -> Option<PanelEvent> {
        if self.diff_overlay.is_open() {
            let _ = self.diff_overlay.pointer_press(x, y, button, mods);
            return Some(PanelEvent::Redraw);
        }
        if self.magic_popup.open {
            return Some(match self.magic_popup.pointer_press(x, y, button) {
                PopupAction::Refresh => PanelEvent::Command(Command::OpenMagicContextDetail),
                PopupAction::Redraw => PanelEvent::Redraw,
                PopupAction::None => PanelEvent::None,
            });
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
        if let Some(h) = self.hit(x, y) {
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
        if self.magic_popup.open {
            return Some(match self.magic_popup.pointer_release(x, y, button) {
                PopupAction::Refresh => PanelEvent::Command(Command::OpenMagicContextDetail),
                PopupAction::Redraw => PanelEvent::Redraw,
                PopupAction::None => PanelEvent::None,
            });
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
            PanelHit::StopChild(id, started)
                if self.native
                    && panels.children.iter().any(|c| c.id == id && c.started == started && controllable(c)) =>
            {
                Some(PanelEvent::Command(Command::StopChild(id)))
            }
            PanelHit::Child(_) | PanelHit::StopChild(..) => Some(PanelEvent::Redraw),
            PanelHit::Worker(job) => match panels.workers.iter().find(|w| w.job == job) {
                Some(run) => Some(PanelEvent::WorkerJob(job, run.state.as_ref().map(|s| s.dir.clone()))),
                None => Some(PanelEvent::Redraw),
            },
            PanelHit::Flow(id) => {
                if !self.open_flows.remove(&id) {
                    self.open_flows.insert(id);
                }
                // Its rows come and go with it.
                self.agent_rows = None;
                Some(PanelEvent::Redraw)
            }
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
            PanelHit::RefreshDiff => Some(PanelEvent::Command(Command::RefreshDiff)),
            PanelHit::RefreshMcp => Some(PanelEvent::Command(Command::RefreshMcp)),
            PanelHit::MagicDetails => {
                self.magic_popup.open();
                Some(PanelEvent::Command(Command::OpenMagicContextDetail))
            }
            PanelHit::MagicRefresh => Some(PanelEvent::Command(Command::RefreshMagicContext)),
            PanelHit::DetailsScroll | PanelHit::CardsScroll => Some(PanelEvent::Redraw),
        }
    }

    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> Option<PanelEvent> {
        if self.diff_overlay.is_open() {
            return Some(if self.diff_overlay.wheel(dy) { PanelEvent::Redraw } else { PanelEvent::None });
        }
        if self.magic_popup.open {
            return Some(if self.magic_popup.wheel(dy) { PanelEvent::Redraw } else { PanelEvent::None });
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
        if self.magic_popup.open {
            return Some(match self.magic_popup.key(name, mods) {
                PopupAction::Refresh => PanelEvent::Command(Command::OpenMagicContextDetail),
                PopupAction::Redraw => PanelEvent::Redraw,
                PopupAction::None => PanelEvent::None,
            });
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
        panels: &PanelSnapshot,
        diff_colours: look::Diff,
        mouse: (f32, f32),
        now: Instant,
        motion: bool,
    ) {
        self.hits.clear();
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
        p.text(Face::Semibold, 12.0, head.x + 12.0, head.cy(), "Session details", pal.muted, (head.w - 48.0).max(0.0));
        p.fill(Rect::new(head.x, head.bottom(), head.w, p.px()), pal.line);

        let count = |running, total| Some(Count { running, total });
        let files = match &panels.diff {
            DiffLoadState::Ready(files) => count(0, files.len()),
            DiffLoadState::Idle => count(0, 0),
            _ => None,
        };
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
        let details = self.build_details(p, panels, width, now_ms);
        let ordered = self.ordered_cards(panels, now_ms);
        let other;
        let cards = if let Some(rows) = &ordered {
            rows.as_ref()
        } else {
            other = self.build_cards(p, panels, width);
            &other
        };
        let body = Rect::new(side_area.x + 8., start, width, bottom - start);
        let rects = wrapped_rects(Rect::new(body.x, 0., width, body.h), p.px(), &tabs);
        let strip_h = DIVIDER_H + rects.last().unwrap().bottom() + 6.;
        // Something that started or ended above moves the cards, not the reader.
        if let (Some(old), Some(new)) = (&self.last_cards, &ordered)
            && !Arc::ptr_eq(old, new)
        {
            let local = self.cards.offset - self.shared_prefix.unwrap_or(0.);
            self.cards.offset += old.placed.shift(&new.placed, local, self.cards.viewport.h);
        }
        self.last_cards = ordered.clone();
        self.layout_regions(body, details.height, strip_h, cards.height);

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
        self.draw_rows(p, pal, panels, diff_colours, cards, self.cards.viewport, cards_y);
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

        let first = rows.items.partition_point(|(y, h, _)| origin + y + h < body.y);
        for (y, h, row) in &rows.items[first..] {
            let r = Rect::new(body.x, origin + *y, body.w, *h);
            if r.y > body.bottom() {
                break;
            }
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
                RailRow::MagicBar(segments) => {
                    draw_stacked_bar(p, pal, Rect::new(r.x + 6.0, r.y + 2.0, (r.w - 12.0).max(0.0), 8.0), segments);
                }
                RailRow::MagicCategory { color, label, value } => {
                    p.rbox(Rect::new(r.x + 6.0, r.cy() - 4.0, 8.0, 8.0), 4.0, *color);
                    let vw = p.text_right(Face::Ui, 11.0, r.right() - 6.0, r.cy(), value, pal.muted);
                    p.text(Face::Ui, 11.5, r.x + 20.0, r.cy(), label, pal.text, (r.w - vw - 28.0).max(0.0));
                }
                RailRow::MagicActions => {
                    let det_label = "Status details";
                    let det_w = (p.measure(Face::Semibold, 11.0, det_label) + 16.0).ceil();
                    let ref_label = "Refresh";
                    let ref_w = (p.measure(Face::Semibold, 11.0, ref_label) + 14.0).ceil();
                    let det_r = Rect::new(r.x + 6.0, r.y + 2.0, det_w.min((r.w - 12.0).max(0.0)), 22.0);
                    let det_hot = add_hit(det_r, PanelHit::MagicDetails);
                    p.frame(det_r, 5.0, if det_hot { pal.hover } else { pal.bar }, look::edge(pal));
                    p.text_center(Face::Semibold, 11.0, det_r, det_label, pal.text);

                    let rx = det_r.right() + 6.0;
                    if rx + ref_w <= r.right() - 4.0 {
                        let ref_r = Rect::new(rx, r.y + 2.0, ref_w, 22.0);
                        let ref_hot = add_hit(ref_r, PanelHit::MagicRefresh);
                        p.frame(ref_r, 5.0, if ref_hot { pal.hover } else { pal.bar }, look::edge(pal));
                        p.text_center(Face::Semibold, 11.0, ref_r, ref_label, pal.muted);
                    }
                }
                RailRow::Child(i) => {
                    let c = &panels.children[*i];
                    let hot = add_hit(r, PanelHit::Child(c.id.clone())) || panels.viewing.as_ref() == Some(&c.id);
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
                    let label = if c.title.is_empty() {
                        c.name.clone()
                    } else {
                        format!("{} · {}", c.name, first_line(&c.title))
                    };
                    let can_stop = self.native && controllable(c);
                    let d = Card::detail_rect(r);
                    let id = if can_stop {
                        p.elide(Face::Ui, agent_card::DETAIL_SIZE, &c.id, (d.w - 56.).max(0.))
                    } else {
                        c.id.clone()
                    };
                    let detail = [first_line(&label), first_line(&model), &id]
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
                    );
                    draw_card(p, pal, r, card, hot, true);
                    if can_stop {
                        let stop = Rect::new(d.right() - 48., d.y + 38., 48., 22.);
                        let hot = add_hit(stop, PanelHit::StopChild(c.id.clone(), c.started));
                        p.frame(stop, 5., if hot { pal.hover } else { pal.bar }, look::edge(pal));
                        p.text_center(Face::Semibold, 12., stop, "Stop", pal.danger);
                    }
                }
                RailRow::Worker(i) => {
                    let run = &panels.workers[*i];
                    let hot = add_hit(r, PanelHit::Worker(run.job.clone()));
                    draw_card(p, pal, r, worker_card(run), hot, true);
                }
                RailRow::Flow(i) => {
                    let flow = &panels.flows[*i];
                    let id = &flow.run.run_id;
                    let hot = add_hit(r, PanelHit::Flow(id.clone()));
                    let card = flow_card(flow);
                    card.paint_heading(p, pal, r, hot, false, self.open_flows.contains(id));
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
                        if shell.script { "Script" } else { "Shell" }.into(),
                        shell.title.clone(),
                        status(shell.state, "Finished", self.native),
                        shell.started,
                        shell.ended,
                    );
                    draw_card(p, pal, r, card, false, false);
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
                RailRow::Mcp { name, status_label, dot_tone } => {
                    let dot_color = match dot_tone {
                        McpDotTone::Connected => ink.add,
                        McpDotTone::Pending => pal.accent,
                        McpDotTone::Disabled => pal.faint,
                        McpDotTone::NeedsAuth => pal.warn,
                        McpDotTone::Failed => pal.danger,
                    };
                    p.rbox(Rect::new(r.x + 8.0, r.cy() - 4.0, 8.0, 8.0), 4.0, dot_color);
                    let sw = p.text_right(Face::Ui, 11.0, r.right() - 6.0, r.cy(), status_label, pal.muted);
                    p.text(Face::Ui, 12.0, r.x + 22.0, r.cy(), name, pal.text, (r.w - sw - 30.0).max(0.0));
                }
                RailRow::RetryButton { label, hit } => {
                    let bw = (p.measure(Face::Semibold, 11.0, label) + 16.0).ceil();
                    let br = Rect::new(r.x + 6.0, r.y + 2.0, bw.min((r.w - 12.0).max(0.0)), 22.0);
                    let hot = add_hit(br, hit.clone());
                    p.frame(br, 5.0, if hot { pal.hover } else { pal.bar }, look::edge(pal));
                    p.text_center(Face::Semibold, 11.0, br, label, pal.text);
                }
            }
        }
        p.restore(body_clip);
    }
    /// Draws any open modal overlay (Diff View or Magic Context Status Popup) over the whole pane.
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
        if self.magic_popup.open {
            self.magic_popup.draw(p, pal, area, &panels.magic_detail, now, motion);
        }
    }

    /// Update the order keys and counts when publishers deliver panel data, outside paint.
    pub fn observe_order(&mut self, panels: &PanelSnapshot) {
        self.agent_revision = order::Order::agents_revision(panels);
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

    fn selected(&self, panels: &PanelSnapshot) -> Side {
        self.side.unwrap_or_else(|| {
            if !panels.children.is_empty() || !panels.flows.is_empty() || !panels.workers.is_empty() {
                Side::Agents
            } else if self.shell_count.0 > 0 {
                Side::Shells
            } else if !panels.todos.is_empty() {
                Side::Tasks
            } else if !panels.shells.is_empty() {
                Side::Shells
            } else {
                Side::Files
            }
        })
    }
    fn ordered_cards(&mut self, panels: &PanelSnapshot, now_ms: i64) -> Option<Arc<RailRows>> {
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
        if let Some((cached, rows)) = cache
            && *cached == revision
        {
            return Some(rows.clone());
        }
        let mut rows = RailRows::default();
        let entries = order(&mut self.order, panels, now_ms);
        let placed = entries.into_iter().map(|entry| {
            if !rows.items.is_empty() {
                rows.height += agent_card::GAP;
            }
            let y = rows.height;
            rows.push(height, entry.row());
            // An open workflow's steps go with its card.
            if let order::Key::Flow(id) = &entry.key
                && self.open_flows.contains(id)
                && let Some(flow) = panels.flows.iter().find(|f| &f.run.run_id == id)
            {
                flow_rows(&mut rows, flow);
            }
            (entry, y, height)
        });
        let placed = order::Placed::new(placed);
        rows.placed = placed;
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
        let warn_w = (width - 28.0).max(40.0);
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
                DiffLoadState::Loading => {
                    out.push(20.0, RailRow::MutedNote("Loading turn diff…".to_owned()));
                }
                DiffLoadState::Error(why) => {
                    let h = p.paragraph_height(Face::Ui, 11.0, warn_w, why) + 6.0;
                    out.push(h, RailRow::WarningLine { text: why.clone(), danger: false });
                    out.push(26.0, RailRow::RetryButton { label: "Retry", hit: PanelHit::RefreshDiff });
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
    fn build_details(&self, p: &mut Painter, panels: &PanelSnapshot, width: f32, now_ms: i64) -> RailRows {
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
            let estimate = ctx.side_cost_nanos.map(|_| true).or(ctx.estimated);
            let cost_val = match estimate {
                Some(false) => "unknown".to_owned(),
                Some(true) => format!("~{} (estimate)", format_usd(ctx.total_cost_usd())),
                None if ctx.descendant_cost_nanos > 0 => format!("{} (+sub)", format_usd(ctx.total_cost_usd())),
                None => format_usd(ctx.total_cost_usd()),
            };
            out.push(ROW_H, RailRow::Stat { label: Cow::Borrowed("Cost"), value: cost_val, tone: StatTone::Normal });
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
                if b.reasoning > 0 {
                    parts.push(format!("Reason {}", format_compact_tokens(b.reasoning)));
                }
                if cache > 0 {
                    parts.push(format!("Cache {}", format_compact_tokens(cache)));
                }
                let line = parts.join(" · ");
                let h = p.paragraph_height(Face::Ui, 11.0, text_w, &line) + 6.0;
                out.push(h, RailRow::MutedNote(line));
            }
        }

        // 2. Magic Context section (hidden completely when plugin not present)
        match &panels.magic_sidebar {
            MagicContextSidebarState::Hidden => {}
            MagicContextSidebarState::Unavailable(reason) => {
                if push_section(&mut out, Section::MagicContext, "Magic Context", "Unavailable".to_owned()) {
                    let msg = reason.summary();
                    let h = p.paragraph_height(Face::Ui, 11.0, warn_w, &msg) + 8.0;
                    out.push(h, RailRow::WarningLine { text: msg, danger: false });
                    out.push(28.0, RailRow::MagicActions);
                }
            }
            MagicContextSidebarState::Ready(snap) => {
                let compaction_off = snap.compaction_enabled == Some(false);
                let note = if compaction_off {
                    if snap.context_limit > 0 {
                        let pct = ((snap.input_tokens as f64 / snap.context_limit as f64) * 1000.0).round() as u32;
                        format_tenths_pct(pct)
                    } else {
                        "native".to_owned()
                    }
                } else {
                    format_tenths_pct(snap.usage_pct_tenths)
                };
                if push_section(&mut out, Section::MagicContext, "Magic Context", note) {
                    if let Some(err) = &snap.last_transform_error {
                        let h = p.paragraph_height(Face::Ui, 11.0, warn_w, err) + 6.0;
                        out.push(h, RailRow::WarningLine { text: err.clone(), danger: true });
                    }
                    if let Some(warn) = &snap.project_binding_warning {
                        let h = p.paragraph_height(Face::Ui, 11.0, warn_w, warn) + 6.0;
                        out.push(h, RailRow::WarningLine { text: warn.clone(), danger: false });
                    }
                    if snap.fork_history_gap {
                        let msg = "Fork history gap — rebuild needed".to_owned();
                        let h = p.paragraph_height(Face::Ui, 11.0, warn_w, &msg) + 6.0;
                        out.push(h, RailRow::WarningLine { text: msg, danger: false });
                    }
                    if snap.input_tokens > 0 {
                        let left = if compaction_off {
                            "Native compaction".to_owned()
                        } else {
                            format!(
                                "{} / {}{}",
                                format_tenths_pct(snap.usage_pct_tenths),
                                format_tenths_pct(snap.execute_threshold_tenths),
                                if snap.execute_threshold_clamped { "*" } else { "" }
                            )
                        };
                        let right = format!(
                            "{} / {}",
                            format_compact_tokens(snap.input_tokens),
                            if snap.context_limit > 0 { format_compact_tokens(snap.context_limit) } else { "?".into() }
                        );
                        let tone = if compaction_off {
                            StatTone::Accent
                        } else if snap.usage_pct_tenths >= 800 {
                            StatTone::Danger
                        } else if snap.usage_pct_tenths >= 650 {
                            StatTone::Warn
                        } else {
                            StatTone::Accent
                        };
                        out.push(20.0, RailRow::Stat { label: Cow::Owned(left), value: right, tone });
                    }
                    let segments = magic_segments(snap);
                    if !segments.is_empty() {
                        out.push(14.0, RailRow::MagicBar(segments.clone()));
                        let total = snap.input_tokens.max(1) as f64;
                        for seg in &segments {
                            let pct = ((seg.tokens as f64 / total) * 100.0).round() as u32;
                            out.push(
                                19.0,
                                RailRow::MagicCategory {
                                    color: seg.color,
                                    label: seg.label,
                                    value: format!("{} ({pct}%)", format_compact_tokens(seg.tokens)),
                                },
                            );
                        }
                    }
                    if let Some(h) = &snap.tail_hygiene {
                        let sev = h.severity_bps as f64 / 100.0;
                        let val = format!(
                            "{sev:.1}% · {}/{}",
                            format_compact_tokens(h.u_tokens),
                            format_compact_tokens(h.t_tokens)
                        );
                        out.push(
                            ROW_H,
                            RailRow::Stat {
                                label: Cow::Borrowed("Hygiene"),
                                value: val,
                                tone: if h.evaluable { StatTone::Normal } else { StatTone::Warn },
                            },
                        );
                    }
                    if !compaction_off {
                        out.push(
                            ROW_H,
                            RailRow::Stat {
                                label: Cow::Borrowed("Historian"),
                                value: if snap.historian_running {
                                    format!("running · C:{}", snap.compartment_count)
                                } else {
                                    format!("idle · C:{}", snap.compartment_count)
                                },
                                tone: if snap.historian_running { StatTone::Warn } else { StatTone::Muted },
                            },
                        );
                    }
                    if let Some(recomp) = &snap.recomp_progress {
                        let frac = if recomp.total_messages > 0 {
                            recomp.processed_messages as f32 / recomp.total_messages as f32
                        } else {
                            0.0
                        };
                        let label = format!(
                            "{} ({}) {}/{}",
                            recomp.kind, recomp.phase, recomp.processed_messages, recomp.total_messages
                        );
                        out.push(
                            ROW_H,
                            RailRow::Stat { label: Cow::Borrowed("Recomp"), value: label, tone: StatTone::Warn },
                        );
                        if recomp.total_messages > 0 {
                            out.push(
                                10.0,
                                RailRow::ProgressBar { marker: None, fraction: frac, tone: BarTone::Accent },
                            );
                        }
                    }
                    let mem_val = if snap.memory_block_count > 0 {
                        format!("{}/{}", snap.memory_block_count, snap.memory_count)
                    } else {
                        snap.memory_count.to_string()
                    };
                    out.push(
                        ROW_H,
                        RailRow::Stat { label: Cow::Borrowed("Memories"), value: mem_val, tone: StatTone::Accent },
                    );
                    if snap.pending_ops_count > 0 {
                        out.push(
                            ROW_H,
                            RailRow::Stat {
                                label: Cow::Borrowed("Queue"),
                                value: format!("{} pending", snap.pending_ops_count),
                                tone: StatTone::Warn,
                            },
                        );
                    }
                    if snap.session_note_count > 0 {
                        out.push(
                            ROW_H,
                            RailRow::Stat {
                                label: Cow::Borrowed("Notes"),
                                value: snap.session_note_count.to_string(),
                                tone: StatTone::Muted,
                            },
                        );
                    }
                    if snap.ready_smart_note_count > 0 {
                        out.push(
                            ROW_H,
                            RailRow::Stat {
                                label: Cow::Borrowed("Smart Notes"),
                                value: format!("{} ready", snap.ready_smart_note_count),
                                tone: StatTone::Accent,
                            },
                        );
                    }
                    if let Some(dp) = &snap.dreamer_progress {
                        out.push(
                            ROW_H,
                            RailRow::Stat {
                                label: Cow::Borrowed("Dreamer"),
                                value: format!("{} {}/{}", dp.task, dp.processed, dp.total),
                                tone: StatTone::Warn,
                            },
                        );
                    } else if let Some(ts) = snap.last_dreamer_run_at {
                        out.push(
                            ROW_H,
                            RailRow::Stat {
                                label: Cow::Borrowed("Dreamer"),
                                value: format!("last {}", format_relative_ms(ts, now_ms)),
                                tone: StatTone::Muted,
                            },
                        );
                    }
                    out.push(28.0, RailRow::MagicActions);
                }
            }
        }

        // 3. MCP servers (status only; loading, empty, failed, needs-auth all visible)
        let mcp_note = match &panels.mcp {
            McpLoadState::Loading => "…".to_owned(),
            McpLoadState::Error(_) => "!".to_owned(),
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
                McpLoadState::Error(why) => {
                    let h = p.paragraph_height(Face::Ui, 11.0, warn_w, why) + 6.0;
                    out.push(h, RailRow::WarningLine { text: why.clone(), danger: false });
                    out.push(26.0, RailRow::RetryButton { label: "Retry", hit: PanelHit::RefreshMcp });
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
                            McpStatus::Failed(_) => McpDotTone::Failed,
                            McpStatus::Other(_) => McpDotTone::Disabled,
                        };
                        out.push(
                            ROW_H,
                            RailRow::Mcp {
                                name: srv.display_name().to_owned(),
                                status_label: srv.status.label().to_owned(),
                                dot_tone,
                            },
                        );
                        if let Some(err) = srv.status.error() {
                            let h = p.paragraph_height(Face::Ui, 11.0, warn_w, err) + 6.0;
                            out.push(
                                h,
                                RailRow::WarningLine {
                                    text: err.to_owned(),
                                    danger: matches!(srv.status, McpStatus::Failed(_)),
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
    Accent,
    Warn,
    Danger,
}

impl StatTone {
    fn color(self, pal: &Palette) -> Rgb {
        match self {
            StatTone::Normal => pal.text,
            StatTone::Muted => pal.muted,
            StatTone::Accent => pal.accent,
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
    MagicBar(Vec<CategorySegment>),
    MagicCategory {
        color: Rgb,
        label: &'static str,
        value: String,
    },
    MagicActions,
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
    },
    RetryButton {
        label: &'static str,
        hit: PanelHit,
    },
}

// ---- shared formatting & bar painting helpers -----------------------------------------------

pub(super) fn magic_segments(s: &SidebarSnapshot) -> Vec<CategorySegment> {
    let mut out = Vec::new();
    let mut push = |label: &'static str, tokens: u64, color: Rgb, always: bool| {
        if always || tokens > 0 {
            out.push(CategorySegment { label, tokens, color });
        }
    };
    push("System", s.system_prompt_tokens, MC_COLOR_SYSTEM, false);
    push("Docs", s.docs_tokens, MC_COLOR_DOCS, false);
    if s.compaction_enabled != Some(false) {
        push("Compartments", s.compartment_tokens, MC_COLOR_COMPARTMENTS, false);
    }
    push("Facts", s.fact_tokens, MC_COLOR_FACTS, false);
    push("Memories", s.memory_tokens, MC_COLOR_MEMORIES, false);
    push("User Profile", s.profile_tokens, MC_COLOR_PROFILE, false);
    push("Conversation", s.conversation_tokens, MC_COLOR_CONVERSATION, s.input_tokens > 0);
    push("Tool Calls", s.tool_call_tokens, MC_COLOR_TOOL_CALLS, false);
    push("Tool Defs", s.tool_definition_tokens, MC_COLOR_TOOL_DEFS, false);
    out
}

pub(super) fn draw_stacked_bar(p: &mut Painter, pal: &Palette, bar: Rect, segments: &[CategorySegment]) {
    if bar.w <= 0.0 || bar.h <= 0.0 {
        return;
    }
    p.rbox(bar, bar.h * 0.5, pal.line);
    let active: Vec<&CategorySegment> = segments.iter().filter(|s| s.tokens > 0).collect();
    if active.is_empty() {
        return;
    }
    let total: u64 = active.iter().map(|s| s.tokens).sum();
    if total == 0 {
        return;
    }
    let clip = p.clip(bar);
    let min_px = 2.0_f32.min(bar.w / active.len() as f32);
    let flex_w = (bar.w - min_px * active.len() as f32).max(0.0);
    let mut x = bar.x;
    for (i, seg) in active.iter().enumerate() {
        let w = if i + 1 == active.len() {
            (bar.right() - x).max(0.0)
        } else {
            (min_px + flex_w * (seg.tokens as f64 / total as f64) as f32).round().max(min_px)
        };
        if w > 0.0 {
            p.fill(Rect::new(x, bar.y, w, bar.h), seg.color);
            x += w;
        }
    }
    p.restore(clip);
}

pub(super) fn pressure_color(pal: &Palette, pct_tenths: u32) -> Rgb {
    if pct_tenths >= 800 {
        pal.danger
    } else if pct_tenths >= 650 {
        pal.warn
    } else {
        pal.accent
    }
}

pub(super) fn format_tenths_pct(tenths: u32) -> String {
    if tenths.is_multiple_of(10) { format!("{}%", tenths / 10) } else { format!("{}.{}%", tenths / 10, tenths % 10) }
}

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

pub(super) fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1_024 {
        format!("{} KB", (bytes as f64 / 1_024.0).round() as u64)
    } else {
        format!("{bytes} B")
    }
}

pub(super) fn format_relative_ms(ts_ms: i64, now_ms: i64) -> String {
    let diff = now_ms.saturating_sub(ts_ms);
    if diff < 60_000 {
        "just now".to_owned()
    } else if diff < 3_600_000 {
        format!("{}m ago", diff / 60_000)
    } else if diff < 86_400_000 {
        format!("{}h ago", diff / 3_600_000)
    } else {
        format!("{}d ago", diff / 86_400_000)
    }
}

pub(super) fn format_remaining_ms(ms: i64) -> String {
    let total_secs = (ms.max(0) as f64 / 1000.0).round() as u64;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins == 0 {
        format!("{secs}s")
    } else if mins < 60 {
        format!("{mins}m {secs}s")
    } else {
        format!("{}h {}m", mins / 60, mins % 60)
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
