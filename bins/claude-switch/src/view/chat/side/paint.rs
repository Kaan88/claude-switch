use std::cell::OnceCell;
use std::path::Path;
use std::time::Instant;

use claude_switch_core::transcript::TaskStatus;
use mdshared_ui::gfx::{Face, Painter, Rect, Wrap, mix};
use mdshared_ui::glyph;
use mdshared_ui::theme::Palette;

use super::{Details, Hit, Key, Model, Part, Side, plan_update, task_key};
use crate::state::Target;
use crate::view::agent_card::{self, Card, Entry};
use crate::view::chat::Control;
use crate::view::look;
use crate::view::model::TaskState;
use crate::view::scroll::{GUTTER, Scrollbar};
use crate::view::segment::{Segment, State, wrapped_rects};
use crate::view::text::TextLayout;

pub(super) const ROW: f32 = 26.0;
const INDENT: f32 = 22.0;
const BODY_SIZE: f32 = 11.5;
/// A section's head, and a row of a section's own list (a task, a changed file).
const SECTION: f32 = 30.0;
const ITEM: f32 = 28.0;

pub(in crate::view) struct Frame<'a> {
    pub tab: u64,
    pub area: Rect,
    /// The page shown (the Session view's tab), or the section last asked for (Chat).
    pub side: Side,
    /// Chat's panel: every section that has something, in one scrolling list. Otherwise the
    /// one page `side` names, under its heading (the Session view).
    pub sections: bool,
    pub model: &'a Model,
    pub cwd: &'a Path,
    pub hover: Option<Target>,
    pub now: Instant,
    pub motion: bool,
    /// The colours of added and removed lines.
    pub diff: look::Diff,
}

impl<'a> Frame<'a> {
    /// One page under its heading, as the Session view shows it.
    #[cfg(test)]
    pub(in crate::view) fn page(
        tab: u64,
        area: Rect,
        side: Side,
        model: &'a Model,
        cwd: &'a Path,
        hover: Option<Target>,
    ) -> Self {
        let diff = look::Diff::fallback(&mdshared_ui::theme::DARK);
        Self { tab, area, side, sections: false, model, cwd, hover, diff, now: Instant::now(), motion: false }
    }
}

pub(super) enum Line {
    /// A row: its arrow expands it; with `split`, its name is a separate target that opens the
    /// item's work when `opens` (otherwise the name is muted), and without, the whole row expands.
    Header {
        label: String,
        index: usize,
        expanded: bool,
        active: bool,
        split: bool,
        opens: bool,
    },
    Detail(String),
    OtherJobs,
    Button {
        label: String,
        index: usize,
        part: Part,
    },
    Heading(&'static str),
    ShellMeta(String),
    Tail(claude_switch_core::transcript::ItemId, Vec<String>),
    Actions(usize, Vec<(&'static str, Part)>),
    Output(usize, String, String),
    Agent(usize, bool),
    McpBody(usize),
    /// A section's head: its name, a note at the right (a count), and whether it is folded.
    Section {
        part: Part,
        title: &'static str,
        note: String,
        folded: bool,
    },
    /// The task list's progress: done of all.
    Bar(usize, usize),
    /// A task with its mark: done, current or waiting. The row expands to the whole text.
    Task {
        label: String,
        status: TaskState,
        index: usize,
        expanded: bool,
    },
    /// A changed file: its name opens it when `opens`, the arrow lists its edits.
    File {
        name: String,
        added: usize,
        removed: usize,
        index: usize,
        expanded: bool,
        opens: bool,
    },
    /// A hairline between sections.
    Rule,
    /// A line whose targets name a workflow run (its launching result) instead of an index.
    Flow(claude_switch_core::transcript::ItemId, Box<Line>),
    /// A phase of a run: its title, its counts, and whether agents in it are at work.
    Phase {
        title: String,
        note: String,
        current: bool,
    },
    /// An agent of a run: its mark, label, and a note at the right (model, state).
    FlowAgent {
        hash: u64,
        mark: &'static str,
        label: String,
        note: String,
        busy: bool,
    },
    /// The last tool call of a running agent of a run, under its row.
    AgentTool(String),
}

pub(in crate::view) struct Lines {
    /// Each line's top, height, the page its targets belong to, and what it is.
    lines: Vec<(f32, f32, Side, Line)>,
    pub(in crate::view) height: f32,
    pub(in crate::view) reveal: Option<(f32, f32)>,
    /// The page the lines being added belong to.
    side: Side,
}

impl Lines {
    pub(super) fn push(&mut self, h: f32, line: Line) {
        self.lines.push((self.height, h, self.side, line));
        self.height += h;
    }

    pub(super) fn detail(&mut self, p: &mut Painter, width: f32, text: String) {
        let h = p.paragraph_height_wrapped(Face::Ui, BODY_SIZE, width, &text, Wrap::Anywhere);
        self.push(h + 10.0, Line::Detail(text));
    }
}

pub(super) struct AgentCards {
    key: (u64, u64, f32, f32, Palette),
    cards: Vec<CachedCard>,
}

struct CachedCard {
    entry: Entry,
    card: Card,
    detail: TextLayout,
    /// The height the details take: fixed for an agent's card, what they need for the others.
    detail_h: f32,
    /// Shaped on the first expansion in this model revision, at the cached width and scale.
    body: OnceCell<TextLayout>,
}

impl Details {
    pub(in crate::view) fn draw_tabs(
        &self,
        p: &mut Painter,
        pal: &Palette,
        f: &mut Frame<'_>,
        pressed: Option<Target>,
        hits: &mut Vec<(Rect, Target)>,
    ) {
        let m = f.model;
        let files = self.file_count(m);
        let tabs = [Side::Tasks, Side::Agents, Side::Shells, Side::Files, Side::Outputs].map(|side| {
            let (label, count) = side.tab(m, files);
            (side, Segment::new(p, label, count))
        });
        let row = f.area.inset(8.0);
        let rects = wrapped_rects(row, p.px(), &tabs);
        let extra = rects.last().map_or(0.0, |r| r.y - row.y);
        for ((side, tab), r) in tabs.into_iter().zip(rects) {
            let target = Target::Chat(Control::SideTab(side));
            let state =
                State { selected: side == f.side, hot: f.hover == Some(target), pressed: pressed == Some(target) };
            tab.draw(p, pal, r, state);
            let visible = Rect::new(r.x, r.y, r.w, r.h.min(f.area.bottom() - r.y));
            if visible.h > 0.0 {
                hits.push((visible, target));
            }
        }
        f.area.y += extra;
        f.area.h = (f.area.h - extra).max(0.0);
    }

    fn layout_agents(&mut self, model: &Model, pal: &Palette, scale: f32, width: f32) {
        let key = (model.generation, model.revision, width, scale, *pal);
        if self.agent_cards.as_ref().is_some_and(|cards| cards.key == key) {
            return;
        }
        let text_w = Card::detail_rect(Rect::new(0.0, 0.0, width, agent_card::HEAD + agent_card::BOTTOM)).w;
        let cards = agent_card::entries(model)
            .into_iter()
            .map(|(entry, card)| {
                let size = agent_card::DETAIL_SIZE;
                let (detail, detail_h) = match &card.parts {
                    Some(parts) => {
                        let text = parts
                            .iter()
                            .map(|(part, lines)| TextLayout::clamp_lines(part, pal, scale, text_w, size, *lines))
                            .collect::<Vec<_>>()
                            .join("\n");
                        let fixed = agent_card::AGENT_LINES as f32 * TextLayout::line_height(pal, scale, size);
                        (TextLayout::new(&text, pal, scale, text_w, size, None, false), fixed)
                    }
                    None => {
                        let detail = TextLayout::new(&card.detail, pal, scale, text_w, size, None, false);
                        let h = detail.height();
                        (detail, h)
                    }
                };
                CachedCard { entry, card, detail, detail_h, body: OnceCell::new() }
            })
            .collect();
        self.agent_cards = Some(AgentCards { key, cards });
    }

    pub(in crate::view) fn draw(&mut self, p: &mut Painter, pal: &Palette, f: Frame<'_>) -> Vec<(Rect, Target)> {
        if f.sections {
            self.refresh_all(f.model, f.cwd);
        } else {
            self.refresh(f.model, f.cwd, f.side);
        }
        self.visible_shells.clear();
        self.visible_agent_timer = false;
        let area = f.area;
        // A page has its heading over the list; Chat's sections name themselves.
        let top = if f.sections { 8.0 } else { 64.0 };
        if !f.sections {
            let heading = match f.side {
                Side::Tasks => "Tasks",
                Side::Agents => "Agents",
                Side::Files => "Changed files · from tool results",
                Side::Shells => "Background shells",
                Side::Outputs => "Session outputs",
            };
            p.text(Face::Semibold, 12.0, area.x + 12.0, area.y + 53.0, heading, pal.muted, area.w - 24.0);
        }
        let body = Rect::new(
            area.x + 8.0,
            area.y + top,
            (area.w - 8.0 - GUTTER).max(0.0),
            (area.h - top - if self.message.is_some() { 37.0 } else { 6.0 }).max(0.0),
        );
        if let Some(message) = self.message {
            p.text(Face::Ui, BODY_SIZE, body.x + 4.0, body.bottom() + 15.0, message, pal.warn, body.w - 8.0);
        }
        if body.w <= INDENT || body.h <= 0.0 {
            self.hide_scrollbar();
            return Vec::new();
        }
        let show_agents = if f.sections { !self.folded.contains(&Side::Shells) } else { f.side == Side::Agents };
        if show_agents {
            self.layout_agents(f.model, pal, p.scale, body.w);
        }
        // Only the runs shown open have their agents read.
        self.visible_workflows = if show_agents { self.expanded_runs(f.model) } else { Vec::new() };
        let width = (body.w - INDENT - 9.0).max(1.0);
        let rows = if f.sections { self.sections(p, &f, width) } else { self.lines(p, &f, width) };
        self.max = (rows.height - body.h).max(0.0);
        if let Some((start, end)) = rows.reveal {
            self.offset = self.offset.max(end - body.h).min(start);
        }
        self.reveal = None;
        self.offset = self.offset.clamp(0.0, self.max);
        let mut hits = self.paint_lines(p, pal, &f, &rows, body);
        let track = Rect::new(body.right() + 1.0, body.y, GUTTER - 1.0, body.h);
        self.scrollbar = Scrollbar::new(track, self.max);
        if let Some(bar) = self.scrollbar {
            let target = Target::Chat(Control::DetailScroll);
            let dragging = self.grab.is_some();
            let hot = dragging || f.hover == Some(target);
            let alpha = self.visibility.observe(self.offset, hot, f.now, f.motion);
            bar.draw(p, pal, self.offset, hot, dragging, alpha);
            hits.push((track, target));
        } else {
            self.hide_scrollbar();
        }
        hits
    }

    /// The native rail owns the scrolling region, including the turn diff
    /// that follows the session's file list. Share the rows and hit tests.
    pub(in crate::view) fn rail_lines(&mut self, p: &mut Painter, f: &Frame<'_>, width: f32) -> Lines {
        self.refresh(f.model, f.cwd, f.side);
        let rows = self.lines(p, f, (width - INDENT - 9.).max(1.));
        self.reveal = None;
        rows
    }

    pub(in crate::view) fn paint_lines(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        f: &Frame<'_>,
        rows: &Lines,
        body: Rect,
    ) -> Vec<(Rect, Target)> {
        let width = (body.w - INDENT - 9.0).max(1.0);
        self.visible_shells.clear();
        let c = p.clip(body);
        let mut hits = Vec::new();
        if rows.lines.is_empty() {
            p.text(Face::Ui, 12.0, body.x + 4.0, body.y + 15.0, "Nothing to show yet", pal.muted, body.w - 8.0);
        }
        let ink = f.diff.on(pal.pane);
        let first = rows.lines.partition_point(|(y, h, _, _)| *y + *h <= self.offset);
        for (y, h, side, line) in &rows.lines[first..] {
            let r = Rect::new(body.x, body.y + y - self.offset, body.w, *h);
            if r.y >= body.bottom() {
                break;
            }
            let (flow, line) = match line {
                Line::Flow(at, inner) => (Some(*at), &**inner),
                other => (None, other),
            };
            let indent = if *side == Side::Agents { agent_card::INSET } else { INDENT };
            let mut button = |r: Rect, index, part| {
                let hit = match flow {
                    Some(at) => Hit::flow(f.model, f.tab, *side, at, part),
                    None => Hit::new(f.model, f.tab, *side, index, part),
                };
                let t = Target::Chat(Control::Detail(hit));
                let y = r.y.max(body.y);
                let h = r.bottom().min(body.bottom()) - y;
                if h > 0.0 {
                    hits.push((Rect::new(r.x, y, r.w, h), t));
                }
                f.hover == Some(t)
            };
            match line {
                Line::OtherJobs => {
                    let y = r.y.max(body.y);
                    hits.push((Rect::new(r.x, y, r.w, r.bottom().min(body.bottom()) - y), Target::OtherJobs));
                    crate::view::other_jobs::link(p, pal, r, f.hover == Some(Target::OtherJobs));
                }
                Line::Header { label, index, expanded, active, split, opens } => {
                    let arrow = Rect::new(r.x, r.y + 1.0, INDENT, r.h - 2.0);
                    let main = Rect::new(arrow.right(), arrow.y, r.w - INDENT, arrow.h);
                    let toggle = if *split { arrow } else { Rect::new(r.x, arrow.y, r.w, arrow.h) };
                    let toggle_hot = button(toggle, *index, Part::Expand);
                    let open_hot = *opens && button(main, *index, Part::Open);
                    if toggle_hot || *expanded {
                        p.rbox(toggle, 5.0, if toggle_hot { pal.hover } else { pal.on });
                    }
                    if open_hot {
                        p.rbox(main, 5.0, pal.hover);
                    }
                    p.text_center(
                        Face::Semibold,
                        12.0,
                        arrow,
                        if *expanded { "▾" } else { "▸" },
                        if *expanded { pal.accent } else { pal.muted },
                    );
                    let color = if *active || open_hot {
                        pal.accent
                    } else if *split && !*opens {
                        pal.muted
                    } else {
                        pal.text
                    };
                    p.text(Face::Ui, 12.0, main.x + 4.0, main.cy(), label, color, main.w - 8.0);
                }
                Line::McpBody(i) => {
                    if let Some(body) =
                        self.agent_cards.as_ref().and_then(|c| c.cards.get(*i)).and_then(|c| c.body.get())
                    {
                        body.draw(p, r.x + indent + 4.0, r.y + 4.0, None, pal);
                    }
                }
                Line::Detail(text) => {
                    p.paragraph_wrapped(
                        Face::Ui,
                        BODY_SIZE,
                        r.x + indent + 4.0,
                        r.y + 4.0,
                        width + INDENT - indent,
                        text,
                        pal.muted,
                        Wrap::Anywhere,
                    );
                }
                Line::Button { label, index, part } => {
                    let r = Rect::new(r.x + INDENT, r.y + 1.0, r.w - INDENT, r.h - 2.0);
                    let hot = button(r, *index, *part);
                    if hot {
                        p.rbox(r, 5.0, pal.hover);
                    }
                    p.text(
                        Face::Ui,
                        BODY_SIZE,
                        r.x + 5.0,
                        r.cy(),
                        label,
                        if hot { pal.accent } else { pal.text },
                        (r.w - 18.0).max(0.0),
                    );
                    p.text(Face::Ui, 14.0, r.right() - 12.0, r.cy(), "›", pal.muted, 9.0);
                }
                Line::Heading(label) => {
                    p.text(Face::Semibold, 11.5, r.x + 4.0, r.cy(), label, pal.muted, r.w - 8.0);
                }
                Line::ShellMeta(label) => {
                    p.text(Face::Ui, 10.5, r.x + INDENT + 4.0, r.cy(), label, pal.muted, r.w - INDENT - 8.0);
                }
                Line::Tail(tool, lines) => {
                    self.visible_shells.push(*tool);
                    let box_ = Rect::new(r.x + 5.0, r.y + 2.0, r.w - 10.0, r.h - 4.0);
                    p.rbox(box_, 5.0, pal.field);
                    for (i, line) in lines.iter().enumerate() {
                        p.text(
                            Face::Mono,
                            10.5,
                            box_.x + 6.0,
                            box_.y + 11.0 + i as f32 * 15.0,
                            line,
                            pal.text,
                            box_.w - 12.0,
                        );
                    }
                }
                Line::Actions(index, actions) => {
                    let mut x = r.x + if *side == Side::Agents { indent } else { 4.0 };
                    for (label, part) in actions {
                        let w = super::workflows::action_width(p, label);
                        let b = Rect::new(x, r.y + 2.0, w.min((r.right() - x).max(0.0)), r.h - 4.0);
                        if b.w > 5.0 {
                            let hot = button(b, *index, *part);
                            super::workflows::paint_action(p, pal, b, label, hot);
                        }
                        x += w + 4.0;
                    }
                }
                Line::Output(index, title, meta) => {
                    // In Chat's panel an output lines up with the sections' rows.
                    let inset = if f.sections { 8.0 } else { 2.0 };
                    let r = Rect::new(r.x + inset, r.y + 2.0, (r.w - 2.0 * inset).max(0.0), r.h - 4.0);
                    let hot = button(r, *index, Part::Open);
                    p.frame(r, 5.0, if hot { pal.hover } else { pal.bar }, pal.line);
                    let icon = f.model.output_list.get(*index).map(|o| o.embed().icon());
                    if let Some(icon) = icon {
                        p.icon(icon, 14.0, r.x + 14.0, r.cy(), pal.muted);
                    }
                    let tx = r.x + if icon.is_some() { 28.0 } else { 7.0 };
                    p.text(Face::Semibold, 11.5, tx, r.y + 10.0, title, pal.text, r.right() - tx - 7.0);
                    p.text(Face::Ui, 10.5, tx, r.y + 25.0, meta, pal.muted, r.right() - tx - 7.0);
                }
                Line::Agent(i, expanded) => {
                    let Some(CachedCard { entry, card, detail, .. }) =
                        self.agent_cards.as_ref().and_then(|cache| cache.cards.get(*i))
                    else {
                        continue;
                    };
                    let r = Rect::new(r.x, r.y, r.w, r.h - agent_card::GAP);
                    let (opens, hot) = match *entry {
                        Entry::Agent(index) => {
                            let Some(agent) = f.model.agents.get(index) else { continue };
                            let opens = f.model.agent.as_deref() != Some(agent.id.as_str());
                            (opens, opens && button(r, index, Part::Open))
                        }
                        Entry::Mcp(i) => {
                            let index = f.model.agents.len() + i;
                            let hot = button(r, index, Part::Expand);
                            // The name keeps its shortcut. The chevron and the details toggle the card.
                            let title = Rect::new(
                                r.x + agent_card::ARROW_HIT,
                                r.y,
                                r.w - agent_card::ARROW_HIT,
                                agent_card::HEAD,
                            );
                            (true, button(title, index, Part::Open) || hot)
                        }
                        Entry::Flow { .. } => (false, button(r, 0, Part::Expand)),
                    };
                    card.paint_heading(p, pal, r, hot, opens, *expanded);
                    let text = Card::detail_rect(r);
                    detail.draw(p, text.x, text.y, None, pal);
                    self.visible_agent_timer |= card.has_timer() && text.y > body.y;
                }
                Line::Section { title, note, folded, part } => {
                    let row = Rect::new(r.x, r.y + 2.0, r.w, r.h - 4.0);
                    let hot = button(row, 0, *part);
                    if hot {
                        p.rbox(row, 5.0, pal.hover);
                    }
                    let chevron = if *folded { glyph::RIGHT } else { glyph::DOWN };
                    p.icon(chevron, 10.0, row.right() - 11.0, row.cy() + 0.5, pal.faint);
                    let note_w = p.text_right(Face::Ui, 12.0, row.right() - 24.0, row.cy(), note, pal.muted);
                    let room = (row.w - 40.0 - note_w).max(0.0);
                    p.text(Face::Semibold, 12.5, row.x + 8.0, row.cy(), title, pal.text, room);
                }
                Line::Bar(done, all) => {
                    let track = Rect::new(r.x + 8.0, r.y + 2.0, (r.w - 16.0).max(0.0), 4.0);
                    p.rbox(track, 2.0, pal.line);
                    if *done > 0 && *all > 0 {
                        let w = (track.w * *done as f32 / *all as f32).round().max(4.0);
                        p.rbox(Rect::new(track.x, track.y, w, track.h), 2.0, pal.accent);
                    }
                }
                Line::Task { label, status, index, expanded } => {
                    let row = Rect::new(r.x, r.y + 1.0, r.w, r.h - 2.0);
                    let hot = button(row, *index, Part::Expand);
                    if hot || *expanded {
                        p.rbox(row, 5.0, if hot { pal.hover } else { pal.on });
                    }
                    let ground = match (hot, *expanded) {
                        (true, _) => pal.hover,
                        (false, true) => pal.on,
                        _ => pal.pane,
                    };
                    let dot = Rect::new(row.x + 8.0, row.cy() - 8.0, 16.0, 16.0);
                    match status {
                        TaskState::Completed => {
                            p.rbox(dot, 8.0, mix(ground, pal.accent, 0.28));
                            p.icon(glyph::CHECK, 10.0, dot.cx(), dot.cy(), pal.accent);
                        }
                        TaskState::Running => {
                            p.rbox(dot, 8.0, pal.accent);
                            p.rbox(dot.inset(1.5), 6.5, ground);
                            p.rbox(dot.inset(5.0), 3.0, pal.accent);
                        }
                        TaskState::Pending | TaskState::Inactive => {
                            p.rbox(dot, 8.0, pal.faint);
                            p.rbox(dot.inset(1.5), 6.5, ground);
                        }
                    }
                    let (face, ink) = match status {
                        TaskState::Completed | TaskState::Inactive => (Face::Ui, pal.muted),
                        TaskState::Running => (Face::Semibold, pal.text),
                        TaskState::Pending => (Face::Ui, pal.text),
                    };
                    p.text(face, 12.5, row.x + 34.0, row.cy(), label, ink, (row.w - 42.0).max(0.0));
                }
                Line::File { name, added, removed, index, expanded, opens } => {
                    let row = Rect::new(r.x, r.y + 1.0, r.w, r.h - 2.0);
                    let arrow = Rect::new(row.right() - 24.0, row.y, 24.0, row.h);
                    let main = Rect::new(row.x, row.y, row.w - 24.0, row.h);
                    let arrow_hot = button(arrow, *index, Part::Expand);
                    // Without a file to open, the whole row lists its edits.
                    let main_hot =
                        if *opens { button(main, *index, Part::Open) } else { button(main, *index, Part::Expand) };
                    if main_hot {
                        p.rbox(main, 5.0, pal.hover);
                    }
                    if arrow_hot || *expanded {
                        p.rbox(arrow, 5.0, if arrow_hot { pal.hover } else { pal.on });
                    }
                    p.icon(glyph::DOC, 14.0, row.x + 16.0, row.cy(), pal.muted);
                    let chevron = if *expanded { glyph::DOWN } else { glyph::RIGHT };
                    p.icon(chevron, 10.0, arrow.cx(), arrow.cy() + 0.5, if *expanded { pal.accent } else { pal.faint });
                    let end = arrow.x - 6.0;
                    let minus = p.text_right(Face::Semibold, 11.5, end, row.cy(), &format!("−{removed}"), ink.del);
                    let plus =
                        p.text_right(Face::Semibold, 11.5, end - minus - 6.0, row.cy(), &format!("+{added}"), ink.add);
                    let room = (end - minus - plus - 16.0 - (row.x + 34.0)).max(0.0);
                    p.text(
                        Face::Ui,
                        12.5,
                        row.x + 34.0,
                        row.cy(),
                        name,
                        if main_hot { pal.accent } else { pal.text },
                        room,
                    );
                }
                Line::Rule => {
                    p.fill(Rect::new(r.x + 8.0, r.cy(), (r.w - 16.0).max(0.0), p.px()), pal.line);
                }
                Line::Flow(..) => {}
                Line::Phase { title, note, current } => {
                    super::workflows::paint_phase(p, pal, r, r.x + indent + 4.0, title, note, *current);
                }
                Line::FlowAgent { hash, mark, label, note, busy } => {
                    let row = Rect::new(r.x + indent, r.y + 1.0, (r.w - indent).max(0.0), r.h - 2.0);
                    let hot = button(row, 0, Part::WfAgent(*hash));
                    super::workflows::paint_agent(p, pal, row, hot, mark, label, note, *busy);
                }
                Line::AgentTool(call) => {
                    let x = r.x + indent + 24.0;
                    p.text(Face::Mono, 10.0, x, r.cy(), call, pal.faint, (r.right() - x - 6.0).max(0.0));
                }
            }
        }
        p.restore(c);
        hits
    }

    /// Chat's panel: Progress, Background, Changed files and Outputs, each only when it has
    /// something, each with a head that folds it.
    fn sections(&self, p: &mut Painter, f: &Frame<'_>, width: f32) -> Lines {
        let mut out = Lines { lines: Vec::new(), height: 0.0, reveal: None, side: Side::Tasks };
        let m = f.model;
        let mut started = false;
        let mut section = |out: &mut Lines, side: Side, title: &'static str, note: String| {
            if std::mem::replace(&mut started, true) {
                out.push(13.0, Line::Rule);
            }
            out.side = side;
            let folded = self.folded.contains(&side);
            out.push(SECTION, Line::Section { title, note, folded, part: Part::Fold });
            !folded
        };
        if !m.tasks.is_empty() {
            let done = m.tasks.iter().filter(|t| t.status == TaskStatus::Completed).count();
            if section(&mut out, Side::Tasks, "Progress", format!("{done} of {}", m.tasks.len())) {
                out.push(14.0, Line::Bar(done, m.tasks.len()));
                self.side_lines(&mut out, p, f, width, Side::Tasks);
            }
        }
        let running = m.running.agents + m.running.shells;
        let background = m.agents.len() + m.shells.len() + m.mcp_tasks.len() + m.workflows.len();
        if background > 0 {
            let note = if running > 0 { format!("{running} running") } else { background.to_string() };
            // The section folds under the shells' page; its agents keep their own targets.
            if section(&mut out, Side::Shells, "Background", note) {
                self.side_lines(&mut out, p, f, width, Side::Agents);
                self.side_lines(&mut out, p, f, width, Side::Shells);
            }
        }
        if !self.files.is_empty() && section(&mut out, Side::Files, "Changed files", self.files.len().to_string()) {
            self.side_lines(&mut out, p, f, width, Side::Files);
        }
        if !m.output_list.is_empty() && section(&mut out, Side::Outputs, "Outputs", m.output_list.len().to_string()) {
            self.side_lines(&mut out, p, f, width, Side::Outputs);
        }
        out
    }

    /// One page, as the Session view shows it under its tab.
    fn lines(&self, p: &mut Painter, f: &Frame<'_>, width: f32) -> Lines {
        let mut out = Lines { lines: Vec::new(), height: 0.0, reveal: None, side: f.side };
        if self.claude {
            let folded = !self.expanded.contains(&Key::Context);
            let note = f.model.chat.effective_context().map_or_else(|| "Unknown".into(), |n| format!("{n} tokens"));
            out.push(SECTION, Line::Section { part: Part::Context, title: "Context", note, folded });
            if !folded {
                out.detail(p, width, format!("Model · {}", f.model.chat.model.as_deref().unwrap_or("Not reported")));
                if let Some(used) = f.model.chat.effective_context()
                    && let Some(model) = f.model.chat.model.as_deref()
                {
                    let window = crate::auto_handover::model_window(Some(model), used, &Default::default());
                    out.push(14., Line::Bar(used.min(window) as usize, window as usize));
                    out.detail(
                        p,
                        width,
                        format!("Estimated window · {} tokens", crate::auto_handover::tokens_label(window)),
                    );
                }
                if f.model.chat.compacted {
                    out.detail(p, width, "After compaction · waiting for the next usage report.".into());
                } else if let Some(at) = f.model.chat.usage_ms {
                    out.detail(
                        p,
                        width,
                        format!("Last usage · {}", crate::local_clock::date_time(at.div_euclid(1000))),
                    );
                } else {
                    out.detail(p, width, "No usage time reported by Claude Code.".into());
                }
            }
            let folded = !self.expanded.contains(&Key::Servers);
            let note = self.servers.as_ref().map_or_else(
                || "Unknown".into(),
                |servers| {
                    format!("{}/{} connected", servers.iter().filter(|(_, s)| s == "connected").count(), servers.len())
                },
            );
            out.push(SECTION, Line::Section { part: Part::Servers, title: "MCP", note, folded });
            if !folded {
                match self.servers.as_deref() {
                    Some([]) => out.detail(p, width, "No servers reported.".into()),
                    None => out.detail(p, width, "Server status unavailable. Use /mcp in Claude Code.".into()),
                    Some(servers) => {
                        for (name, state) in servers.iter() {
                            out.detail(
                                p,
                                width,
                                format!(
                                    "{} · {}",
                                    name.chars().filter(|c| !c.is_control()).take(100).collect::<String>(),
                                    state.chars().filter(|c| !c.is_control()).take(32).collect::<String>()
                                ),
                            );
                        }
                    }
                }
            }
            out.push(13., Line::Rule);
        } else if f.side == Side::Files && !self.files.is_empty() {
            out.detail(p, width, "Changed files · from tool results".into());
        }
        self.side_lines(&mut out, p, f, width, f.side);
        if f.side == Side::Agents {
            out.push(34., Line::OtherJobs);
        }
        out
    }

    /// The rows of one page, added to `out` with that page's targets.
    fn side_lines(&self, out: &mut Lines, p: &mut Painter, f: &Frame<'_>, width: f32, side: Side) {
        out.side = side;
        match side {
            Side::Tasks => {
                let opens = plan_update(f.model).is_some();
                for (index, task) in f.model.tasks.iter().enumerate() {
                    let key = task_key(index, &task.content);
                    let expanded = self.expanded.contains(&key);
                    let state = f.model.task_state(task);
                    let (mark, status) = state.label();
                    // Claude Code keeps a replaced turn's tasks after a rewind: listed, marked.
                    let title = if task.rewound {
                        format!("{} · {}", first_line(&task.content), super::REWOUND)
                    } else {
                        first_line(&task.content).to_owned()
                    };
                    if f.sections {
                        let label = title.clone();
                        out.push(ITEM, Line::Task { label, status: state, index, expanded });
                    } else {
                        let label = format!("{mark}  {title}");
                        out.push(
                            ROW,
                            Line::Header {
                                label,
                                index,
                                expanded,
                                active: state == TaskState::Running,
                                split: opens,
                                opens,
                            },
                        );
                    }
                    if expanded {
                        let top = out.height;
                        let from = if task.rewound { format!(" · {}", super::REWOUND) } else { String::new() };
                        out.detail(p, width, format!("{status}{from}\n{}", task.content));
                        if opens {
                            out.push(
                                ROW,
                                Line::Button { label: "Show the latest plan update".into(), index, part: Part::Open },
                            );
                        }
                        self.reveal(out, &key, top);
                    }
                }
            }
            Side::Agents => {
                let cache = self.agent_cards.as_ref().expect("agent cards are laid out");
                let (_, _, _, scale, ref palette) = cache.key;
                let width = width + INDENT - agent_card::INSET;
                for (i, cached) in cache.cards.iter().enumerate() {
                    let h = agent_card::HEAD + cached.detail_h + agent_card::BOTTOM + agent_card::GAP;
                    match cached.entry {
                        Entry::Agent(index) => {
                            if f.model.agents.get(index).is_some() {
                                out.push(h, Line::Agent(i, false));
                            }
                        }
                        Entry::Mcp(index) => {
                            let Some(task) = f.model.mcp_tasks.get(index) else { continue };
                            let expanded = self.is_open(|k| matches!(k, Key::Mcp(id) if *id == task.id));
                            out.push(h, Line::Agent(i, expanded));
                            if expanded {
                                let key = Key::Mcp(task.id.clone());
                                let body = cached.body.get_or_init(|| {
                                    let text = super::extra::mcp_text(task, f.model.mcp_running(task));
                                    // Muted, as the shell and workflow details (`Line::Detail`)
                                    // and this body before it became one layout: facts, not prose.
                                    let muted = Palette { text: palette.muted, ..*palette };
                                    TextLayout::new(&text, &muted, scale, width, BODY_SIZE, None, false)
                                });
                                let top = out.height;
                                out.push(body.height() + 10.0, Line::McpBody(i));
                                out.push(
                                    ROW,
                                    Line::Actions(f.model.agents.len() + index, super::extra::mcp_actions(task)),
                                );
                                self.reveal(out, &key, top);
                            }
                        }
                        Entry::Flow { at, index } => {
                            let Some(run) = f.model.workflows.get(index).filter(|run| run.at == at) else { continue };
                            let expanded = self.workflow_open(&run.run_id);
                            out.push(h, Line::Flow(at, Box::new(Line::Agent(i, expanded))));
                            if expanded {
                                self.flow_body(out, p, f, width, run);
                            }
                        }
                    }
                }
            }
            Side::Files => {
                for (index, file) in self.files.iter().enumerate() {
                    let key = Key::File(file.key.clone());
                    let expanded = self.expanded.contains(&key);
                    let name = Path::new(&file.path).file_name().and_then(|s| s.to_str()).unwrap_or(&file.path);
                    let name = if file.rewound {
                        format!("{} · {}", first_line(name), super::REWOUND)
                    } else {
                        first_line(name).to_owned()
                    };
                    let opens = file.file.as_ref().is_some_and(|f| f.supports_default_app());
                    // Chat's row, with the lines added and removed, on the Session view's page
                    // too: the page's plain name row was the poorer of the two (owner, 2026-12-01).
                    out.push(
                        ITEM,
                        Line::File {
                            name: name.clone(),
                            added: file.added,
                            removed: file.removed,
                            index,
                            expanded,
                            opens,
                        },
                    );
                    if expanded {
                        let top = out.height;
                        let suffix = if file.file.is_none() {
                            "\nNot available as a local file"
                        } else if !opens {
                            "\nThis file type cannot be opened from Switch."
                        } else {
                            ""
                        };
                        out.detail(p, width, format!("{}{suffix}", file.path));
                        for (j, edit) in file.edits.iter().enumerate() {
                            if edit.rewound {
                                // Not in the conversation: nothing to go to.
                                out.detail(p, width, edit.label.clone());
                            } else {
                                out.push(ROW, Line::Button { label: edit.label.clone(), index, part: Part::Edit(j) });
                            }
                        }
                        self.reveal(out, &key, top);
                    }
                }
            }
            Side::Shells | Side::Outputs => self.extra_lines(out, p, f, width, side),
        }
    }

    pub(super) fn reveal(&self, out: &mut Lines, key: &Key, top: f32) {
        if self.reveal.as_ref() == Some(key) {
            out.reveal = Some((top - ROW, out.height.min(top + ROW * 2.0)));
        }
    }
}

fn first_line(text: &str) -> &str {
    text.trim().split(['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}']).next().unwrap_or("")
}

#[cfg(test)]
#[test]
fn monitor_rows_and_shell_badge_follow_the_owning_process() {
    use crate::view::{agent_status::Parent, model::Source};
    use claude_switch_core::transcript::{BackgroundShell, ItemId, ShellKind, ShellStatus};
    use mdshared_text::bitmap::Bitmap;
    use mdshared_ui::gfx::Gfx;

    let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
    for offset in 1..=9 {
        model.shells.push(BackgroundShell {
            kind: if offset == 9 { ShellKind::Monitor { expires_ms: None } } else { ShellKind::Command },
            tool: ItemId { offset, block: 0 },
            id: format!("b{offset}"),
            command: "CI check".into(),
            output: String::new(),
            status: if offset == 9 { ShellStatus::Running } else { ShellStatus::Finished(Some(0)) },
            start_ms: Some(5000),
            end_ms: None,
        });
    }
    let mut bmp = Bitmap::new(400, 600);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    for (parent, active, badge, state) in [
        (Parent::Running(4000), true, "1 / 9", "Running"),
        (Parent::Exited, false, "9", "Ended"),
        (Parent::Running(6000), false, "9", "Ended"),
        (Parent::Unverified, false, "9", "Not reported"),
    ] {
        model.set_agent_parent(parent);
        let frame = Frame::page(1, Rect::new(0.0, 0.0, 400.0, 600.0), Side::Shells, &model, Path::new("."), None);
        let rows = Details::default().lines(&mut p, &frame, 400.0);
        let mut lines = rows.lines.iter().map(|(_, _, _, line)| line);
        assert!(lines.any(|line| matches!(line, Line::Header { label, active: mark, .. } if label == "Monitor · CI check" && *mark == active)));
        assert!(
            matches!(lines.next(), Some(Line::ShellMeta(meta)) if meta.starts_with(state) && meta.contains(" · Started "))
        );
        assert_eq!(Side::Shells.tab(&model, None).1.unwrap().text(), badge);
    }
}

#[cfg(test)]
#[test]
fn agent_cards_keep_one_height_whatever_their_last_call_and_state() {
    use crate::view::{agent_status::Listed, model::Source};
    use claude_switch_core::transcript::{AgentEnd, EndSource, Subagent};
    use mdshared_text::bitmap::Bitmap;
    use mdshared_ui::gfx::Gfx;
    use mdshared_ui::theme::DARK;

    // The owner's case (2026-12-09): a running agent's last call wrapped to more or fewer lines
    // and the cards below it moved up and down.
    let agent = |id: &str, call: Option<&str>| Subagent {
        id: id.into(),
        agent_type: Some("general-purpose".into()),
        model: Some("opus-5-5".into()),
        effort: Some("xhigh".into()),
        tool_calls: 90,
        started_at: Some("2026-12-09T08:00:00.000Z".into()),
        last_activity_at: Some("2026-12-09T09:00:00.000Z".into()),
        last_tool_summary: call.map(str::to_owned),
        ..Subagent::default()
    };
    let long = format!("cargo test -q -p claude-switch --bin claude-switch {}", "agent_card::layout ".repeat(12));
    let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
    model.agents = vec![
        agent("short", Some("Read src/lib.rs")),
        agent("long", Some(&long)),
        agent("none", None),
        agent("done", Some(&long)),
        agent("unknown", Some(&long)),
    ];
    model.agents[3].end = Some((AgentEnd::Finished, EndSource::Notification));
    let running = ["short", "long", "none"].map(|id| (id.to_string(), Listed::Running));
    model.set_listed(running.into());
    let mut bmp = Bitmap::new(500, 900);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    let mut seen = Vec::new();
    for (width, scale) in [(300.0, 1.0), (220.0, 1.0), (480.0, 1.5)] {
        let mut details = Details::default();
        details.layout_agents(&model, &DARK, scale, width);
        let frame = Frame::page(1, Rect::new(0.0, 0.0, width, 900.0), Side::Agents, &model, Path::new("."), None);
        let rows = details.lines(&mut p, &frame, (width - INDENT - 9.0).max(1.0));
        let heights: Vec<f32> = rows
            .lines
            .iter()
            .filter(|(_, _, _, line)| matches!(line, Line::Agent(..)))
            .map(|(_, h, _, _)| *h)
            .collect();
        assert_eq!(heights.len(), 5, "{width}");
        let line = TextLayout::line_height(&DARK, scale, agent_card::DETAIL_SIZE);
        let fixed = agent_card::HEAD + agent_card::AGENT_LINES as f32 * line + agent_card::BOTTOM + agent_card::GAP;
        assert!(heights.iter().all(|h| (h - fixed).abs() < 0.01), "{width}: {heights:?}, not {fixed}");
        let cards = &details.agent_cards.as_ref().unwrap().cards;
        for cached in cards {
            // Nothing runs past the card's fixed lines.
            assert!(cached.detail.line_count() <= agent_card::AGENT_LINES, "{width}: {}", cached.card.detail);
            assert!(cached.detail.height() <= cached.detail_h + 0.5, "{width}: {}", cached.card.detail);
        }
        let status = |id: usize| model.agent_status(&model.agents[id]).word;
        seen.extend([1, 3, 4].map(status).map(|word| word.to_string()));
    }
    // The cards cover a running, a finished and an unknown agent.
    assert!(seen.iter().any(|w| w == "Running") && seen.iter().any(|w| w == "Finished"), "{seen:?}");
    assert!(seen.iter().any(|w| w == "Unknown"), "{seen:?}");
}

#[cfg(test)]
#[test]
fn a_clamped_text_ends_in_an_ellipsis_only_when_cut() {
    use mdshared_ui::theme::DARK;
    let size = agent_card::DETAIL_SIZE;
    assert_eq!(TextLayout::clamp_lines("Read a.rs", &DARK, 1.0, 200.0, size, 2), "Read a.rs");
    let long = "word ".repeat(80);
    for lines in [1, 2, 3] {
        let cut = TextLayout::clamp_lines(&long, &DARK, 1.0, 200.0, size, lines);
        assert!(cut.ends_with('…'), "{cut}");
        assert_eq!(TextLayout::new(&cut, &DARK, 1.0, 200.0, size, None, false).line_count(), lines, "{cut}");
    }
    assert_eq!(TextLayout::clamp_lines(&long, &DARK, 1.0, 200.0, size, 0), "");
}
