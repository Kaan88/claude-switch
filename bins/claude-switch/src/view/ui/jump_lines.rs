//! Jump lines (owner, 2026-12-02: "chatgpt like lines to quickly go back to my replies"): a
//! column of short marks at Chat's right edge, one for each message the user sent, placed by where
//! it stands in the conversation. The one in view is drawn in the accent, pointing at one shows
//! its first line, and a click scrolls to it. While earlier pages are not loaded a mark at the top
//! stands for them: a click loads pages until one holds a message of the user's, then scrolls to
//! the newest of those. Nothing shows while the conversation fits the view.
use claude_switch_core::transcript::{ItemId, ItemKind};
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::theme::Palette;

use super::rows::{Id, Style};
use super::scroll::Surface;
use super::{Action, Page, Ui};
use crate::view::model::Model;

/// A mark's length, and its length while pointed at.
const LEN: f32 = 7.0;
const HOT_LEN: f32 = 16.0;
/// The least room between two marks; more marks than fit at it share the column evenly.
const GAP: f32 = 6.0;
/// The room kept above a message a click scrolls to.
const ABOVE: f32 = 8.0;
/// The longest first line a mark's tooltip shows, in characters.
const TIP_CHARS: usize = 80;

#[derive(Default)]
pub(super) struct JumpLines {
    pub(super) visible: bool,
    // Row generation, strip, conversation height and earlier-page availability.
    layout: Option<(u64, Rect, f32, bool)>,
    marks: Vec<Mark>,
    tops: Vec<f32>,
    current: Option<usize>,
    /// Last mark painted at each distinct rounded y. Hits keep their full precision.
    ink: Vec<usize>,
    #[cfg(test)]
    builds: usize,
    /// The mark standing for pages not loaded yet.
    earlier: Option<Rect>,
    /// A click on that mark: pages are loaded until one holds a message of the user's.
    wanted: Option<Wanted>,
}

struct Mark {
    id: ItemId,
    /// Where the pointer takes the mark (the column's width, the mark's share of its height).
    hit: Rect,
    y: f32,
    line: String,
    growth: f32,
    last: Option<std::time::Instant>,
}

#[derive(Clone, Copy)]
struct Wanted {
    generation: u64,
    /// The oldest loaded message of the user's (or the oldest item) when it was asked for: the
    /// jump goes to the newest one before it.
    before: Option<ItemId>,
    /// The page count it waits past.
    version: u64,
}

/// Where marks go in a column from `top`, `height` tall: one for each place (a fraction of the
/// conversation from its start), in order, at least `gap` apart while they fit, else evenly.
pub(super) fn place(fractions: &[f32], top: f32, height: f32, gap: f32) -> Vec<f32> {
    let n = fractions.len();
    if n == 0 {
        return Vec::new();
    }
    let gap = if n > 1 { gap.min(height / (n - 1) as f32) } else { gap };
    let bottom = top + height;
    let mut ys: Vec<f32> = fractions.iter().map(|f| top + f.clamp(0.0, 1.0) * height).collect();
    for i in 1..n {
        ys[i] = ys[i].max(ys[i - 1] + gap);
    }
    // Pushed past the foot: back up from it, keeping the gap.
    let mut limit = bottom;
    for y in ys.iter_mut().rev() {
        *y = y.min(limit);
        limit = *y - gap;
    }
    for y in &mut ys {
        *y = y.max(top);
    }
    ys
}

/// Each mark's box for the pointer: the column's width, at most `GAP` tall, and never into a
/// neighbour's (it ends halfway to it). With the boxes apart, the tooltip and a click pick the
/// same mark however close the marks stand.
pub(super) fn shares(ys: &[f32], x: f32, w: f32) -> Vec<Rect> {
    ys.iter()
        .enumerate()
        .map(|(i, &y)| {
            let above = i.checked_sub(1).map_or(GAP / 2.0, |j| ((y - ys[j]) / 2.0).min(GAP / 2.0));
            let below = ys.get(i + 1).map_or(GAP / 2.0, |next| ((next - y) / 2.0).min(GAP / 2.0));
            // A hair short at the foot, so a point on the border is in one box only.
            Rect::new(x, y - above, w, (above + below - 0.01).max(0.0))
        })
        .collect()
}

/// The message in view among those starting at `tops` (in the conversation's own coordinates):
/// the last that starts above two fifths of the view, or at the end of the conversation the last
/// that shows at all.
pub(super) fn current(tops: &[f32], offset: f32, view: f32, max: f32) -> Option<usize> {
    let line = if offset >= max - 1.0 { offset + view } else { offset + view * 0.4 };
    let i = tops.partition_point(|&top| top < line);
    i.checked_sub(1)
}

/// A message's first line as its mark's tooltip says it.
fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Picture");
    if line.chars().count() > TIP_CHARS {
        let cut: String = line.chars().take(TIP_CHARS - 1).collect();
        format!("{}\u{2026}", cut.trim_end())
    } else {
        line.to_owned()
    }
}

/// A message the user sent: not one Claude Code wrote in their name.
fn sent(m: &Model, id: &ItemId) -> bool {
    m.items.get(id).is_some_and(|item| {
        matches!(&item.kind, ItemKind::Prompt { text, pictures, synthetic: false, .. }
            if !text.trim().is_empty() || !pictures.is_empty())
    })
}

impl JumpLines {
    fn at(&self, x: f32, y: f32) -> Option<usize> {
        let strip = self.layout?.1;
        if !self.visible || !strip.contains(x, y) {
            return None;
        }
        let i = self.marks.partition_point(|m| m.hit.y <= y).checked_sub(1)?;
        self.marks[i].hit.contains(x, y).then_some(i)
    }
}

impl Ui {
    /// The marks show: Chat's own conversation (not an agent's, not beside a docked panel), longer
    /// than the view.
    fn jump_lines_shown(&self, m: &Model) -> bool {
        self.page == Page::Conversation
            && self.chat
            && !self.embedded
            && m.agent.is_none()
            && self.markdown.is_none()
            && self.max > 0.0
    }

    /// Draws the marks in `strip` (the column at the conversation's right edge) and takes their
    /// clicks. Called once the rows are laid out.
    pub(super) fn paint_jump_lines(&mut self, p: &mut Painter, pal: &Palette, m: &Model, strip: Rect) {
        if !self.jump_lines_shown(m) || strip.w < 4.0 || strip.h < 4.0 * GAP {
            return;
        }
        self.jump.visible = true;
        let total = (self.max + self.body.h).max(1.0);
        let earlier = m.has_earlier && m.error.is_none();
        let layout = (self.rows_gen, strip, total, earlier);
        if self.jump.layout != Some(layout) {
            self.jump.layout = Some(layout);
            self.layout_jump_lines(m, strip, total, earlier);
        }
        self.jump.current = current(&self.jump.tops, self.offset, strip.h, self.max);
        self.draw_jump_lines(p, pal, strip);
    }

    fn layout_jump_lines(&mut self, m: &Model, strip: Rect, total: f32, earlier: bool) {
        #[cfg(test)]
        {
            self.jump.builds += 1;
        }
        // An answer can relayout the conversation on every frame. Keep just
        // the active marks by message id, including a hover's first frame
        // when only the clock has started. Paging can change their indices.
        let animated: std::collections::BTreeMap<_, _> = self
            .jump
            .marks
            .drain(..)
            .filter(|mark| mark.growth > 0. || mark.last.is_some())
            .map(|mark| (mark.id, (mark.growth, mark.last)))
            .collect();
        self.jump.ink.clear();
        self.jump.tops.clear();
        self.jump.earlier = None;
        // One pass over the rows: each message's place and first line (no search per mark).
        let prompts: Vec<(ItemId, f32, String)> = self
            .rows
            .iter()
            .filter(|row| row.style == Style::Prompt)
            .filter_map(|row| match row.id {
                Id::Message(id) if sent(m, &id) => {
                    let text = row
                        .body
                        .as_ref()
                        .map_or_else(|| row.pastes.first().map_or("", |c| c.first.as_str()), |b| b.raw());
                    let mut preview = text
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .take(3)
                        .map(first_line)
                        .collect::<Vec<_>>();
                    if let ItemKind::Prompt { pictures, .. } = &m.items[&id].kind {
                        match pictures.len() {
                            0 => {}
                            1 => preview.push("1 picture".into()),
                            n => preview.push(format!("{n} pictures")),
                        }
                    }
                    Some((id, row.top, preview.join("\n")))
                }
                _ => None,
            })
            .collect();
        let mut fractions: Vec<f32> = prompts.iter().map(|(_, top, _)| top / total).collect();
        if earlier {
            fractions.insert(0, 0.0);
        }
        let ys = place(&fractions, strip.y + GAP / 2.0, strip.h - GAP, GAP);
        self.jump.tops.extend(prompts.iter().map(|(_, top, _)| *top));
        let hits = shares(&ys, strip.x, strip.w);
        let mut placed = ys.into_iter().zip(hits);
        if earlier {
            let (_, hit) = placed.next().unwrap();
            self.jump.earlier = Some(hit);
        }
        for (i, ((id, _, line), (y, hit))) in prompts.into_iter().zip(placed).enumerate() {
            if i > 0 && self.jump.marks[i - 1].y.round() == y.round() {
                self.jump.ink.pop();
            }
            self.jump.ink.push(i);
            let (growth, last) = animated.get(&id).copied().unwrap_or_default();
            self.jump.marks.push(Mark { id, hit, y, line, growth, last });
        }
    }

    fn draw_jump_lines(&mut self, p: &mut Painter, pal: &Palette, strip: Rect) {
        let (mx, my) = self.mouse;
        let right = strip.right() - 1.0;
        let px = p.px().max(1.0);
        let thick = (2.0 * px).round().max(px);
        if let Some(r) = self.jump.earlier {
            // Pages not loaded: three dots stacked as a short mark's length.
            let ink = if r.contains(mx, my) { pal.text } else { pal.muted };
            for k in 0..3 {
                p.fill(Rect::new(right - LEN + 2.5 * k as f32, r.cy() - thick / 2.0, thick, thick), ink);
            }
        }
        let hover = self.jump.at(mx, my).filter(|_| !self.overlay_open());
        for &i in &self.jump.ink {
            let mark = &mut self.jump.marks[i];
            let hot = hover == Some(i);
            let target = match hover.map(|h| h.abs_diff(i)) {
                Some(0) => 1.,
                Some(1) => 0.38,
                _ => 0.,
            };
            self.motion.jump_growth(&mut mark.growth, target, &mut mark.last);
            let len = LEN + mark.growth * (HOT_LEN - LEN);
            let ink = if self.jump.current == Some(i) {
                pal.accent
            } else if hot {
                pal.text
            } else {
                pal.muted
            };
            let y = (mark.y - thick / 2.0).round();
            p.fill(Rect::new(right - len, y, len, thick), ink);
        }
        if let Some(i) = hover {
            let mark = &self.jump.marks[i];
            let len = LEN + mark.growth * (HOT_LEN - LEN);
            let ink = if self.jump.current == Some(i) { pal.accent } else { pal.text };
            p.fill(Rect::new(right - len, (mark.y - thick / 2.).round(), len, thick), ink);
        }
        if let Some((text, anchor)) = self.jump_tip_at(mx, my) {
            use mdshared_ui::gfx::Face;
            let width = text
                .lines()
                .map(|l| p.measure(Face::Ui, 12., l))
                .fold(0., f32::max)
                .min(300.)
                .min((self.body.w - 44.).max(0.))
                + 20.;
            let height = text.lines().count() as f32 * 18. + 14.;
            let top = (anchor.cy() - height / 2.).clamp(strip.y, (strip.bottom() - height).max(strip.y));
            if height <= strip.h && width > 20. {
                let card = Rect::new(right - HOT_LEN - 10. - width, top, width, height);
                p.frame(card, 7., pal.bar, pal.line);
                for (index, line) in text.lines().enumerate() {
                    p.text(Face::Ui, 12., card.x + 10., top + 16. + 18. * index as f32, line, pal.text, width - 20.);
                }
            }
        }
    }

    pub(super) fn jump_action(&self, x: f32, y: f32) -> Option<Action> {
        if !self.jump.visible || self.overlay_open() {
            return None;
        }
        if self.jump.earlier.is_some_and(|r| r.contains(x, y)) {
            return Some(Action::JumpEarlier);
        }
        Some(Action::JumpTo(self.jump.marks[self.jump.at(x, y)?].id))
    }

    /// The first line of the message whose mark is under the pointer, and the mark's box for its
    /// tooltip; for the top mark, what a click does.
    pub fn jump_tip_at(&self, x: f32, y: f32) -> Option<(&str, Rect)> {
        if !self.jump.visible || self.overlay_open() {
            return None;
        }
        if let Some(r) = self.jump.earlier.filter(|r| r.contains(x, y)) {
            return Some(("Earlier messages: click to load", r));
        }
        let mark = &self.jump.marks[self.jump.at(x, y)?];
        Some((mark.line.as_str(), mark.hit))
    }

    /// A click on a mark: the message shows at the top of the view.
    pub(super) fn jump_to_prompt(&mut self, id: ItemId) -> bool {
        let Some(top) = self.rows.iter().find(|row| row.id == Id::Message(id)).map(|row| row.top) else {
            return false;
        };
        self.tool_jump = None;
        self.scroll_to(Surface::Conversation, (top - ABOVE).max(0.0));
        true
    }

    /// A click on the top mark: earlier pages load until one holds a message of the user's.
    pub(super) fn jump_earlier(&mut self, m: &Model) {
        self.navigate();
        if !m.has_earlier || m.error.is_some() {
            return;
        }
        let before = m.items.keys().find(|id| sent(m, id)).or_else(|| m.items.keys().next()).copied();
        self.jump.wanted = Some(Wanted { generation: m.generation, before, version: m.earlier_version });
        m.earlier();
    }

    /// After a page asked for by the top mark arrived (the rows laid out again): the jump, or the
    /// next page while none held a message of the user's.
    pub(super) fn follow_jump_wanted(&mut self, m: &Model) {
        let Some(mut wanted) = self.jump.wanted else { return };
        if wanted.generation != m.generation || m.error.is_some() {
            self.jump.wanted = None;
            return;
        }
        if wanted.version == m.earlier_version {
            return;
        }
        let found = match wanted.before {
            Some(before) => m.items.range(..before).rev().map(|(id, _)| *id).find(|id| sent(m, id)),
            None => m.items.keys().rev().find(|id| sent(m, id)).copied(),
        };
        if let Some(id) = found {
            self.jump.wanted = None;
            self.jump_to_prompt(id);
        } else if m.has_earlier {
            wanted.version = m.earlier_version;
            self.jump.wanted = Some(wanted);
            m.earlier();
        } else {
            self.jump.wanted = None;
        }
    }

    #[cfg(test)]
    pub(in crate::view) fn jump_mark_points(&self) -> Vec<(f32, f32)> {
        if !self.jump.visible {
            return Vec::new();
        }
        self.jump.earlier.iter().chain(self.jump.marks.iter().map(|mark| &mark.hit)).map(|r| (r.cx(), r.cy())).collect()
    }
}

#[cfg(test)]
mod tests;
