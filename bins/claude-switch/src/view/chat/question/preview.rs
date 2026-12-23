//! The preview of a question's option: the `preview` Claude gave it in the call's input
//! (monospace text such as a mock-up, code or a layout), read from the transcript, never from the
//! screen. It is drawn as the terminal draws text, with the conversation's grid renderer
//! (`view/ui/grid.rs`: the terminal's font, cell grid and theme colours), so box-drawing lines
//! meet and columns line up.
//!
//! The card shows the preview of the option under the pointer, or of the one ↑ and ↓ moved to,
//! beside the choices when the card is wide enough ([`SIDE_MIN`]) and under them otherwise. Its
//! height is bounded ([`MAX_ROWS`] rows, fewer when the window is short) and the wheel scrolls a
//! longer one. A drag selects in it, and Ctrl+C or Copy copies plain text (the grid's own text: a
//! wrapped line comes out as one line). The text gets smaller to fit the pane's width, down to
//! [`MIN_FONT`]; past that, lines wrap as a terminal that wide would show them. Nothing here
//! writes to the terminal.
use claude_switch_core::transcript::QuestionOption;
use mdshared_term::str_width;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::termview::Metrics;

use super::cards::Part;
use super::*;
use crate::view::chat::input::Control;
use crate::view::ui::grid::{FONT_SIZE, Grid, Look};

/// The card's inner width from which the preview stands beside the choices.
pub(super) const SIDE_MIN: f32 = 720.0;
/// The share of the card's width the preview takes beside the choices.
const SIDE_SHARE: f32 = 0.56;
/// Between the choices and the preview beside them.
pub(super) const GAP: f32 = 12.0;
/// The row over the preview: what it shows, and Copy.
const HEADER: f32 = 26.0;
/// Around the grid inside its box.
const INNER: f32 = 8.0;
/// The most rows of a preview shown at once, and the fewest a short window cuts it to.
pub(super) const MAX_ROWS: usize = 16;
pub(super) const LEAST_ROWS: usize = 5;
/// The smallest text a preview is set in to fit its width.
const MIN_FONT: f32 = 9.0;
/// A tab's widest step, for measuring lines.
const TAB: usize = 8;

/// The preview's place as laid out: its question index, width and how many of its rows show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::view::chat) struct Size {
    pub question: usize,
    pub w: f32,
    pub rows: usize,
    /// One row's height.
    pub cell: f32,
}

impl Size {
    pub(super) fn h(&self) -> f32 {
        HEADER + self.rows as f32 * self.cell + 2.0 * INNER
    }
}

/// The previews of the question on the card, laid out for a width and scale.
struct Laid {
    texts: Vec<String>,
    labels: Vec<String>,
    width: f32,
    scale: f32,
    metrics: Metrics,
    /// One per option; `None` for an option without a preview.
    grids: Vec<Option<Grid>>,
}

/// One question's preview pane: which option shows, how far it is scrolled, and its selection.
#[derive(Default)]
struct Pane {
    /// The option shown, from the pointer or the keyboard; the first with a preview without.
    at: Option<usize>,
    laid: Option<Laid>,
    look: Look,
    /// Rows scrolled past the top.
    scroll: usize,
    /// A selection in the shown preview's text: where it started and where it ends.
    selection: Option<(usize, usize)>,
    dragging: bool,
    /// Where the last frame drew the shown grid: inside its box, and its top (scrolled).
    view: Rect,
    /// Visible slice of `view` clipped to the card's scroll body (empty when scrolled offscreen).
    hit: Rect,
    top: f32,
}

/// All preview panes on the card, indexed by question (0 for a single question).
#[derive(Default)]
pub(in crate::view::chat) struct State {
    panes: Vec<Pane>,
    /// The question whose preview pane was most recently interacted with.
    active: Option<usize>,
}

/// How many cells a line takes, a tab its widest step.
fn cells(line: &str) -> usize {
    line.split('\t').map(str_width).sum::<usize>() + TAB * line.matches('\t').count()
}

impl Pane {
    fn shown(&self) -> Option<usize> {
        let laid = self.laid.as_ref()?;
        self.at.filter(|&at| at < laid.grids.len()).or_else(|| laid.grids.iter().position(Option::is_some))
    }

    fn grid(&self) -> Option<&Grid> {
        let at = self.shown()?;
        self.laid.as_ref()?.grids.get(at)?.as_ref()
    }

    fn show(&mut self, at: usize) {
        if self.shown() != Some(at) {
            self.scroll = 0;
            self.selection = None;
            self.dragging = false;
        }
        self.at = Some(at);
    }

    fn hover(&mut self, at: usize) -> bool {
        if self.laid.as_ref().is_some_and(|laid| at < laid.grids.len()) {
            self.show(at);
            return true;
        }
        false
    }

    fn step(&mut self, down: bool) -> bool {
        let Some(count) = self.laid.as_ref().map(|laid| laid.grids.len()) else { return false };
        let at = self.shown().unwrap_or(0);
        let to = if down { (at + 1).min(count.saturating_sub(1)) } else { at.saturating_sub(1) };
        self.show(to);
        true
    }

    fn clear(&mut self) {
        self.laid = None;
        self.view = Rect::default();
        self.hit = Rect::default();
        self.dragging = false;
        self.selection = None;
    }

    fn unselect(&mut self) {
        self.selection = None;
        self.dragging = false;
    }

    fn copy_text(&self, selected: bool) -> Option<String> {
        let text = self.grid()?.text();
        if !selected {
            return Some(text.to_owned());
        }
        let (a, b) = self.selection?;
        let range = a.min(b)..a.max(b).min(text.len());
        (!range.is_empty()).then(|| text.get(range).map(str::to_owned)).flatten()
    }

    fn place_at(&self, x: f32, y: f32) -> Option<usize> {
        let grid = self.grid()?;
        Some(grid.at((x - self.view.x).max(0.0), (y - self.top).max(0.0)))
    }

    fn press(&mut self, x: f32, y: f32) {
        self.selection = self.place_at(x, y).map(|at| (at, at));
        self.dragging = self.selection.is_some();
    }

    fn drag_to(&mut self, x: f32, y: f32) -> bool {
        if !self.dragging {
            return false;
        }
        // Past the top or the bottom the preview scrolls on, a row at a time.
        let rows = self.grid().map_or(0, |g| (g.height() / self.cell()).round() as usize);
        let shown = ((self.view.h / self.cell()).floor() as usize).max(1);
        if y < self.view.y && self.scroll > 0 {
            self.scroll -= 1;
        } else if y > self.view.bottom() && self.scroll + shown < rows {
            self.scroll += 1;
        }
        let y = y.clamp(self.view.y, (self.view.bottom() - 1.0).max(self.view.y));
        if let (Some(at), Some(sel)) = (self.place_at(x, y), self.selection.as_mut()) {
            sel.1 = at;
        }
        true
    }

    fn release(&mut self, point: Option<(f32, f32)>) -> bool {
        if let Some((x, y)) = point {
            self.drag_to(x, y);
        }
        std::mem::take(&mut self.dragging)
    }

    fn cell(&self) -> f32 {
        self.laid.as_ref().map_or(16.0, |laid| laid.metrics.cell_h()).max(1.0)
    }

    fn wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        if !self.hit.contains(x, y) {
            return false;
        }
        let rows = self.grid().map_or(0, |g| (g.height() / self.cell()).round() as usize);
        let shown = ((self.view.h / self.cell()).floor() as usize).max(1);
        let over = rows.saturating_sub(shown);
        if over == 0 {
            return false;
        }
        let step = 3;
        let next = if dy < 0.0 { (self.scroll + step).min(over) } else { self.scroll.saturating_sub(step) };
        if next == self.scroll {
            return false;
        }
        self.scroll = next;
        true
    }

    fn lay_pane(
        &mut self,
        question: usize,
        width: f32,
        scale: f32,
        options: &[QuestionOption],
    ) -> Option<(Size, bool)> {
        if options.iter().all(|o| o.preview.is_empty()) {
            self.clear();
            return None;
        }
        let side = width >= SIDE_MIN;
        let pane_w = if side { (width * SIDE_SHARE).floor() } else { width };
        let grid_w = (pane_w - 2.0 * INNER).max(1.0);
        let same_texts =
            self.laid.as_ref().is_some_and(|laid| laid.texts.iter().eq(options.iter().map(|o| &o.preview)));
        let fresh = same_texts && self.laid.as_ref().is_some_and(|laid| laid.width == grid_w && laid.scale == scale);
        if !same_texts {
            // Another question: from its first preview, at the top.
            self.at = None;
            self.scroll = 0;
            self.selection = None;
            self.dragging = false;
        }
        if !fresh {
            let texts: Vec<String> = options.iter().map(|o| o.preview.clone()).collect();
            let widest = texts.iter().flat_map(|t| t.lines()).map(cells).max().unwrap_or(0);
            let metrics = fit(&mut self.look, widest, grid_w, scale);
            let grids = texts.iter().map(|t| (!t.is_empty()).then(|| Grid::new(t, metrics, grid_w))).collect();
            let labels = options.iter().map(|o| o.label.clone()).collect();
            self.laid = Some(Laid { texts, labels, width: grid_w, scale, metrics, grids });
        }
        let laid = self.laid.as_ref()?;
        let cell = laid.metrics.cell_h().max(1.0);
        // As tall as the tallest preview (up to the bound): the card does not jump as the pointer
        // moves from one option to the next.
        let rows = laid.grids.iter().flatten().map(|g| (g.height() / cell).round() as usize).max().unwrap_or(1);
        Some((Size { question, w: pane_w, rows: rows.clamp(1, MAX_ROWS), cell }, side))
    }
}

impl State {
    fn active_pane_index(&self) -> Option<usize> {
        self.active
            .filter(|&qi| self.panes.get(qi).is_some_and(|p| p.laid.is_some()))
            .or_else(|| self.panes.iter().position(|p| p.laid.is_some()))
    }

    pub(super) fn shown_option(&self) -> Option<(usize, usize)> {
        let qi = self.active_pane_index()?;
        Some((qi, self.panes.get(qi)?.shown()?))
    }

    /// The pointer or keyboard focus is over option `at` of question `qi`.
    pub(super) fn hover_for(&mut self, qi: usize, at: usize) {
        if let Some(pane) = self.panes.get_mut(qi)
            && pane.hover(at)
        {
            self.active = Some(qi);
        }
    }

    /// The pointer is over option `at` of a single-question card.
    pub(super) fn hover(&mut self, at: usize) {
        self.hover_for(0, at);
    }

    /// ↑ or ↓: the previous or next option's preview on the active preview pane.
    pub(super) fn step(&mut self, down: bool) -> bool {
        let Some(qi) = self.active_pane_index() else { return false };
        if self.panes[qi].step(down) {
            self.active = Some(qi);
            return true;
        }
        false
    }

    /// No previews: the card shows none.
    pub(super) fn clear(&mut self) {
        for pane in &mut self.panes {
            pane.clear();
        }
        self.active = None;
    }

    /// A press anywhere but in a preview: all preview selections go, so Ctrl+C copies what was
    /// selected since (the conversation, the message box), not this.
    pub(in crate::view::chat) fn unselect(&mut self) {
        for pane in &mut self.panes {
            pane.unselect();
        }
    }

    /// The shown preview's plain text, or the selected part of it, for question `qi`.
    pub(in crate::view::chat) fn copy_text_for(&self, qi: usize, selected: bool) -> Option<String> {
        self.panes.get(qi)?.copy_text(selected)
    }

    /// The selected (or active) preview's plain text (for Ctrl+C and single-question tests).
    pub(in crate::view::chat) fn copy_text(&self, selected: bool) -> Option<String> {
        if selected {
            return self.panes.iter().find_map(|p| p.copy_text(true));
        }
        let qi = self.active_pane_index()?;
        self.panes.get(qi)?.copy_text(false)
    }

    /// A press in question `qi`'s preview: a selection starts there (clearing any other pane).
    pub(in crate::view::chat) fn press_for(&mut self, qi: usize, x: f32, y: f32) {
        for (i, pane) in self.panes.iter_mut().enumerate() {
            if i != qi {
                pane.unselect();
            }
        }
        if let Some(pane) = self.panes.get_mut(qi) {
            pane.press(x, y);
            self.active = Some(qi);
        }
    }

    /// The pointer moved with the button down: true while a selection in any preview follows it.
    pub(in crate::view::chat) fn drag_to(&mut self, x: f32, y: f32) -> bool {
        self.panes.iter_mut().any(|pane| pane.drag_to(x, y))
    }

    /// The button went up: true when a selection in any preview was being made.
    pub(in crate::view::chat) fn release(&mut self, point: Option<(f32, f32)>) -> bool {
        let mut any = false;
        for pane in &mut self.panes {
            any |= pane.release(point);
        }
        any
    }

    /// Clears every pane's visible hit rectangle before a new frame paints, so panes scrolled
    /// completely offscreen never retain stale rectangles from an earlier frame.
    pub(super) fn clear_hits(&mut self) {
        for pane in &mut self.panes {
            pane.hit = Rect::default();
        }
    }

    /// Clips every painted pane's wheel hit rectangle to the card's visible scroll viewport.
    pub(super) fn clip_hits(&mut self, shown: Rect) {
        for pane in &mut self.panes {
            pane.hit = cards::clip_rect(pane.hit, shown).unwrap_or_default();
        }
    }

    /// The wheel over any visible preview pane: true when it scrolled.
    pub(in crate::view::chat) fn wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        self.panes.iter_mut().any(|pane| pane.wheel(x, y, dy))
    }

    #[cfg(test)]
    pub(super) fn pane_hit(&self, qi: usize) -> Rect {
        self.panes.get(qi).map_or_else(Rect::default, |p| p.hit)
    }

    #[cfg(test)]
    pub(super) fn pane_scroll(&self, qi: usize) -> usize {
        self.panes.get(qi).map_or(0, |p| p.scroll)
    }
}

/// The largest text from [`FONT_SIZE`] down to [`MIN_FONT`] whose `widest` cells fit `width`.
fn fit(look: &mut Look, widest: usize, width: f32, scale: f32) -> Metrics {
    let mut size = FONT_SIZE;
    loop {
        let metrics = look.font.metrics(size, scale);
        if widest as f32 * metrics.cell_w() <= width || size <= MIN_FONT {
            return metrics;
        }
        size -= 0.5;
    }
}

/// Lays out previews for every question in `questions` that carries a [`Part::Preview`] in
/// `parts`: each preview stands beside its own question's [`Part::Choices`] when `width >= SIDE_MIN`
/// or directly under it otherwise.
pub(super) fn lay_all(card: &mut Card, parts: &mut Vec<Part>, width: f32, scale: f32, questions: &[Question]) {
    if questions.is_empty() || !parts.iter().any(|p| matches!(p, Part::Preview(_))) {
        card.previews.clear();
        return;
    }
    card.previews.panes.resize_with(questions.len(), Pane::default);
    let mut used = vec![false; questions.len()];
    let mut out = Vec::with_capacity(parts.len());
    for part in parts.drain(..) {
        match part {
            Part::Preview(size) => {
                let qi = size.question;
                let Some(q) = questions.get(qi) else { continue };
                let Some((laid_size, side)) = card.previews.panes[qi].lay_pane(qi, width, scale, &q.options) else {
                    continue;
                };
                used[qi] = true;
                if side {
                    if let Some(Part::Choices { side: slot, .. }) =
                        out.iter_mut().rev().find(|p| matches!(p, Part::Choices { .. }))
                    {
                        *slot = Some(laid_size);
                    }
                } else {
                    out.push(Part::Preview(laid_size));
                }
            }
            other => out.push(other),
        }
    }
    *parts = out;
    for (qi, &has) in used.iter().enumerate() {
        if !has {
            card.previews.panes[qi].clear();
        }
    }
    if !used.iter().any(|&has| has) {
        card.previews.active = None;
    }
}

/// Lays out the previews of `options` for a single question (index 0).
#[cfg(test)]
pub(super) fn lay(card: &mut Card, parts: &mut Vec<Part>, width: f32, scale: f32, options: &[QuestionOption]) {
    let q = Question { header: String::new(), question: String::new(), options: options.to_vec(), multi_select: false };
    lay_all(card, parts, width, scale, &[q]);
}

impl Draw<'_> {
    /// The preview pane in `r` (its header and its box), `rows` rows of the grid high.
    pub(super) fn preview(
        &self,
        p: &mut Painter,
        chat: &mut Chat,
        hits: &mut Vec<(Rect, Target)>,
        r: Rect,
        size: &Size,
    ) {
        let pal = self.pal;
        let qi = size.question;
        let Some(state) = chat.question.previews.panes.get_mut(qi) else { return };
        let Some(shown) = state.shown() else { return };
        let label = state.laid.as_ref().and_then(|laid| laid.labels.get(shown).cloned()).unwrap_or_default();
        let cy = r.y + HEADER / 2.0 - 2.0;
        let copy_w = self.plain(p, hits, r.right() + 8.0, cy, "Copy", Hit::CopyPreview(qi), false);
        let word = "Preview";
        let word_w = p.measure(Face::Ui, 11.5, word);
        p.text(Face::Ui, 11.5, r.x, cy, word, pal.muted, word_w + 2.0);
        let x = r.x + word_w + 8.0;
        p.text(Face::Semibold, 12.5, x, cy, &label, pal.text, (r.right() - copy_w - x - 4.0).max(0.0));
        let frame = Rect::new(r.x, r.y + HEADER, r.w, size.rows as f32 * size.cell + 2.0 * INNER);
        p.frame(frame, 6.0, self.scheme.background, pal.line);
        let inside =
            Rect::new(frame.x + INNER, frame.y + INNER, (frame.w - 2.0 * INNER).max(0.0), size.rows as f32 * size.cell);
        let target = Target::Chat(Control::Question(Hit::Preview(qi)));
        hits.push((frame, target));
        let Pane { laid, look, scroll, selection, view, hit, top, .. } = state;
        let Some(grid) = laid.as_ref().and_then(|laid| laid.grids.get(shown)).and_then(Option::as_ref) else {
            *view = Rect::default();
            *hit = Rect::default();
            p.text(
                Face::Ui,
                12.0,
                inside.x,
                inside.y + size.cell / 2.0,
                "No preview for this choice.",
                pal.muted,
                inside.w,
            );
            return;
        };
        let rows = (grid.height() / size.cell).round() as usize;
        let over = rows.saturating_sub(size.rows);
        *scroll = (*scroll).min(over);
        *view = inside;
        *hit = inside;
        *top = inside.y - *scroll as f32 * size.cell;
        look.scheme = Some(self.scheme);
        look.loud = true;
        let clip = p.clip(inside);
        let sel = selection.map(|(a, b)| a.min(b)..a.max(b));
        grid.draw(p, (inside.x, *top), inside, sel, pal, look);
        p.restore(clip);
        if over > 0 {
            // Where the shown rows are in the whole preview, along the box's right edge.
            let track = Rect::new(frame.right() - 5.0, frame.y + 4.0, 2.5, (frame.h - 8.0).max(0.0));
            let thumb_h = (track.h * size.rows as f32 / rows as f32).clamp(12.0_f32.min(track.h), track.h);
            let thumb_y = track.y + (track.h - thumb_h) * (*scroll as f32 / over as f32);
            p.rbox(Rect::new(track.x, thumb_y, track.w, thumb_h), 1.25, pal.thumb);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_core::transcript::QuestionOption;

    #[test]
    fn a_selection_in_the_preview_goes_with_a_press_elsewhere_or_another_option() {
        let option = |label: &str, preview: &str| QuestionOption {
            label: label.into(),
            preview: preview.into(),
            ..Default::default()
        };
        let options = [option("Boxed", "+-----+\n| Map |\n+-----+"), option("Tree", "cache/\n  12/")];
        let mut card = Card::default();
        let mut parts = vec![
            Part::Choices {
                rows: Vec::new(),
                enabled: true,
                side: None,
                kind: cards::ChoiceKind::Radio,
                missing: false,
            },
            Part::Preview(Size { question: 0, w: 400.0, rows: 0, cell: 0.0 }),
        ];
        lay(&mut card, &mut parts, 400.0, 1.0, &options);
        let state = &mut card.previews;
        // As the last frame drew it.
        state.panes[0].view = Rect::new(0.0, 0.0, 380.0, 200.0);
        state.panes[0].top = 0.0;
        let select = |state: &mut State| {
            state.press_for(0, 0.0, 1.0);
            assert!(state.drag_to(300.0, 40.0));
            assert!(state.release(None));
        };
        select(state);
        assert!(state.copy_text(true).is_some_and(|t| t.starts_with("+-----+")));
        // A press elsewhere (the conversation, the message box): Ctrl+C is no longer the preview's.
        state.unselect();
        assert_eq!(state.copy_text(true), None);
        // Another option's preview starts with no selection.
        select(state);
        assert!(state.step(true));
        assert_eq!(state.copy_text(true), None);
        // A pane not drawn yet never panics on a drag.
        state.panes[0].view = Rect::default();
        state.panes[0].dragging = true;
        state.drag_to(5.0, 5.0);
    }

    #[test]
    fn a_line_is_measured_as_the_terminal_draws_it() {
        assert_eq!(cells(crate::term::JOINED), 13);
        assert_eq!(cells("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\t\u{2764}\u{fe0f}\tx"), 2 + TAB + 2 + TAB + 1);
        assert_eq!((cells(""), cells("日本")), (0, 4));
    }
}
