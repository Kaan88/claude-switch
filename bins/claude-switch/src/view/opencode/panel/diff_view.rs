//! Modal diff viewer overlay for inspecting a changed file from the OpenCode side panel.
//! Reuses Switch's unified patch parser (`opencode_chat::session::tools::parse_unified_patch_with_limit`)
//! and `look::Diff` row tinting (`view/ui/paint.rs::draw_edit`).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;
use mdshared_ui::tokens::legible;

use crate::opencode_chat::panels::FileDiffItem;
use crate::opencode_chat::session::tools::parse_unified_patch_with_limit;
use crate::view::look;
use crate::view::scroll::{GUTTER, Press, Scrollbar, Visibility};

const MAX_VIEWER_DIFF_LINES: usize = 400;
const LINE_H: f32 = 19.0;
const HUNK_HEAD_H: f32 = 22.0;
const HEADER_H: f32 = 44.0;
const NUM_GUTTER_W: f32 = 52.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiffHit {
    Close,
    Prev,
    Next,
    Scroll,
    Line(usize),
    Comment,
}

#[derive(Default)]
pub(super) struct DiffOverlay {
    pub open_index: Option<usize>,
    offset: f32,
    max: f32,
    scrollbar: Option<Scrollbar>,
    grab: Option<f32>,
    pub visibility: Visibility,
    card: Rect,
    body: Rect,
    hits: Vec<(Rect, DiffHit)>,
    hover: Option<DiffHit>,
    pressed: Option<DiffHit>,
    extend: bool,
    pub comments: bool,
    revision: Option<u64>,
    anchor: Option<usize>,
    end: Option<usize>,
    location: Option<String>,
}

impl DiffOverlay {
    pub fn is_open(&self) -> bool {
        self.open_index.is_some()
    }

    pub fn open(&mut self, index: usize) {
        self.open_index = Some(index);
        self.offset = 0.0;
        self.grab = None;
        self.pressed = None;
        self.clear_selection();
    }

    pub fn close(&mut self) {
        self.open_index = None;
        self.offset = 0.0;
        self.grab = None;
        self.pressed = None;
        self.scrollbar = None;
        self.hits.clear();
        self.clear_selection();
    }

    fn clear_selection(&mut self) {
        self.revision = None;
        self.anchor = None;
        self.end = None;
        self.location = None;
    }

    pub fn cancel(&mut self) -> bool {
        self.grab.take().is_some() || self.pressed.take().is_some()
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.visibility.deadline()
    }

    pub fn cursor(&self, x: f32, y: f32) -> Cursor {
        if self.hit(x, y).is_some_and(|h| h != DiffHit::Scroll) { Cursor::Hand } else { Cursor::Default }
    }

    fn hit(&self, x: f32, y: f32) -> Option<DiffHit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    #[cfg(test)]
    pub(super) fn line_rect(&self, index: usize) -> Rect {
        self.hits.iter().find(|(_, hit)| *hit == DiffHit::Line(index)).unwrap().0
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        if let (Some(bar), Some(grab)) = (self.scrollbar, self.grab) {
            let next = bar.drag(y, grab);
            let changed = (next - self.offset).abs() > 0.1;
            self.offset = next;
            return changed;
        }
        let next_hover = self.hit(x, y);
        let changed = next_hover != self.hover;
        self.hover = next_hover;
        changed
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, button: Button, mods: Mods) -> bool {
        if button != Button::Left {
            return true;
        }
        if !self.card.contains(x, y) {
            self.close();
            return true;
        }
        if let Some(bar) = self.scrollbar
            && bar.track.contains(x, y)
        {
            match bar.press(y, self.offset) {
                Press::Thumb(frac) => self.grab = Some(frac),
                Press::Page(off) => self.offset = off,
            }
            return true;
        }
        if let Some(h) = self.hit(x, y) {
            self.pressed = Some(h);
            self.extend = mods.shift;
        }
        true
    }

    pub fn pointer_release(&mut self, x: f32, y: f32, button: Button, file_count: usize) -> Option<String> {
        if button != Button::Left || self.grab.take().is_some() {
            return None;
        }
        if let Some(pressed) = self.pressed.take() {
            if self.hit(x, y) == Some(pressed) {
                match pressed {
                    DiffHit::Close => self.close(),
                    DiffHit::Prev => self.step(false, file_count),
                    DiffHit::Next => self.step(true, file_count),
                    DiffHit::Scroll => {}
                    DiffHit::Line(index) => {
                        if !self.extend || self.anchor.is_none() {
                            self.anchor = Some(index);
                        }
                        self.end = Some(index);
                        self.location = None;
                    }
                    DiffHit::Comment => return self.location.clone(),
                }
            }
        }
        None
    }

    pub fn wheel(&mut self, dy: f32) -> bool {
        let next = (self.offset - dy).clamp(0.0, self.max);
        let changed = (next - self.offset).abs() > 0.1;
        self.offset = next;
        changed
    }

    pub fn key(&mut self, name: Option<&KeyName>, mods: Mods, file_count: usize) -> Option<String> {
        let name = name?;
        match name {
            KeyName::Escape => self.close(),
            KeyName::Enter if mods.none() => return self.location.clone(),
            KeyName::Left if mods.none() => self.step(false, file_count),
            KeyName::Right if mods.none() => self.step(true, file_count),
            KeyName::Up if mods.none() => self.offset = (self.offset - LINE_H * 3.0).clamp(0.0, self.max),
            KeyName::Down if mods.none() => self.offset = (self.offset + LINE_H * 3.0).clamp(0.0, self.max),
            KeyName::PageUp => self.offset = (self.offset - (self.body.h * 0.85).max(LINE_H)).clamp(0.0, self.max),
            KeyName::PageDown => self.offset = (self.offset + (self.body.h * 0.85).max(LINE_H)).clamp(0.0, self.max),
            _ => {}
        }
        None
    }

    fn step(&mut self, forward: bool, file_count: usize) {
        let Some(idx) = self.open_index else { return };
        if file_count == 0 {
            self.close();
            return;
        }
        let next = if forward { (idx + 1).min(file_count - 1) } else { idx.saturating_sub(1) };
        if next != idx {
            self.open_index = Some(next);
            self.offset = 0.0;
            self.clear_selection();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        area: Rect,
        files: &[FileDiffItem],
        diff_colours: look::Diff,
        now: Instant,
        motion: bool,
    ) {
        self.hits.clear();
        let Some(raw_idx) = self.open_index else { return };
        if files.is_empty() {
            self.close();
            return;
        }
        let idx = raw_idx.min(files.len() - 1);
        self.open_index = Some(idx);
        let file = &files[idx];
        if self.comments {
            let mut hash = DefaultHasher::new();
            file.file.hash(&mut hash);
            file.patch.hash(&mut hash);
            let revision = hash.finish();
            if self.revision != Some(revision) {
                self.clear_selection();
                self.pressed = None;
                self.revision = Some(revision);
            }
        }

        // Dimmed backdrop.
        p.rbox_a(area, 0.0, if pal.dark { mdshared_ui::gfx::rgb(0x000000) } else { pal.text }, 0.42);

        let margin = 28.0;
        let card_w = (area.w - 2.0 * margin).clamp(320.0, 880.0).min(area.w.max(100.0));
        let card_h = (area.h - 2.0 * margin).clamp(240.0, 680.0).min(area.h.max(100.0));
        let card = Rect::new(
            (area.x + (area.w - card_w) * 0.5).round(),
            (area.y + (area.h - card_h) * 0.5).round(),
            card_w,
            card_h,
        );
        self.card = card;

        let ground = pal.field;
        p.shadow_with(card, 12.0, false, if pal.dark { 0.45 } else { 0.25 });
        p.frame(card, 12.0, ground, look::edge(pal));

        let head = Rect::new(card.x, card.y, card.w, HEADER_H);
        let ink = diff_colours.on(ground);

        // Close button (rightmost).
        let close_r = Rect::new(head.right() - 34.0, head.y + 9.0, 26.0, 26.0);
        let close_hot = self.hover == Some(DiffHit::Close);
        if close_hot {
            p.rbox(close_r, 6.0, pal.hover);
        }
        p.icon(glyph::CLOSE, 13.0, close_r.cx(), close_r.cy(), if close_hot { pal.text } else { pal.muted });
        self.hits.push((close_r, DiffHit::Close));

        let mut right_x = close_r.x - 8.0;

        // Prev / Next buttons when >1 file.
        if files.len() > 1 {
            let next_r = Rect::new(right_x - 24.0, head.y + 10.0, 24.0, 24.0);
            let prev_r = Rect::new(next_r.x - 26.0, head.y + 10.0, 24.0, 24.0);
            let can_next = idx + 1 < files.len();
            let can_prev = idx > 0;
            for (r, hit, enabled, rot) in
                [(prev_r, DiffHit::Prev, can_prev, 180.0), (next_r, DiffHit::Next, can_next, 0.0)]
            {
                if enabled && self.hover == Some(hit) {
                    p.rbox(r, 5.0, pal.hover);
                }
                p.icon_rotated(glyph::RIGHT, 11.0, r.cx(), r.cy(), rot, if enabled { pal.text } else { pal.faint });
                if enabled {
                    self.hits.push((r, hit));
                }
            }
            let counter = format!("{} / {}", idx + 1, files.len());
            let cw = p.text_right(Face::Ui, 11.5, prev_r.x - 6.0, head.cy(), &counter, pal.muted);
            right_x = prev_r.x - cw - 14.0;
        }

        // Counts (+N -M) and status pill.
        let del_str = format!("−{}", file.deletions);
        let add_str = format!("+{}", file.additions);
        let del_w = p.text_right(Face::Semibold, 12.0, right_x, head.cy(), &del_str, ink.del);
        let add_w = p.text_right(Face::Semibold, 12.0, right_x - del_w - 6.0, head.cy(), &add_str, ink.add);
        let scope = format!("{} · Latest turn", file.status.label());
        let scope_w = p.text_right(Face::Ui, 11.0, right_x - del_w - add_w - 16.0, head.cy(), &scope, pal.muted);
        let title_max = (right_x - del_w - add_w - scope_w - 32.0 - (head.x + 16.0)).max(40.0);
        let display_path = file.file.replace('\\', "/");
        p.text(Face::Mono, 12.5, head.x + 16.0, head.cy(), &display_path, pal.text, title_max);

        p.fill(Rect::new(card.x + 1.0, head.bottom(), card.w - 2.0, p.px()), pal.line);

        let footer_h = if self.comments { 38. } else { 0. };
        let body = Rect::new(
            card.x + 1.0,
            head.bottom() + 1.0,
            (card.w - 2.0 - GUTTER).max(1.0),
            (card.h - HEADER_H - 2.0 - footer_h).max(1.0),
        );
        self.body = body;

        // Parse hunks via existing parser.
        let hunks = parse_unified_patch_with_limit(&file.patch, MAX_VIEWER_DIFF_LINES);
        let mut rows: Vec<ViewerRow> = Vec::new();
        let mut hidden_lines = 0usize;
        for (h_idx, hunk) in hunks.iter().enumerate() {
            if h_idx > 0 {
                rows.push(ViewerRow::HunkHeader(format!("@@ -{} +{} @@", hunk.old_start, hunk.new_start)));
            }
            let (mut old, mut new) = (hunk.old_start, hunk.new_start);
            for line in &hunk.lines {
                let sign = line.chars().next().unwrap_or(' ');
                let num = if sign == '-' { old } else { new };
                let before = (sign != '+').then_some(old);
                let after = (sign != '-').then_some(new);
                old += usize::from(sign != '+');
                new += usize::from(sign != '-');
                let text = line.get(sign.len_utf8()..).unwrap_or("");
                rows.push(ViewerRow::Code { num, sign, text: text.to_owned(), before, after });
            }
            hidden_lines += hunk.more;
        }
        if file.more || hidden_lines > 0 {
            let note = if hidden_lines > 0 {
                format!("{hidden_lines} more lines not shown (patch truncated)")
            } else {
                "Patch truncated by server — more lines not shown".to_owned()
            };
            rows.push(ViewerRow::Truncated(note));
        }

        let total_h: f32 = if rows.is_empty() {
            48.0
        } else {
            rows.iter()
                .map(|r| match r {
                    ViewerRow::HunkHeader(_) => HUNK_HEAD_H,
                    ViewerRow::Code { .. } => LINE_H,
                    ViewerRow::Truncated(_) => 32.0,
                })
                .sum::<f32>()
                + 12.0
        };
        self.max = (total_h - body.h).max(0.0);
        self.offset = self.offset.clamp(0.0, self.max);
        let selected = self.anchor.zip(self.end).map(|(a, b)| a.min(b)..=a.max(b));
        self.location = selected.as_ref().and_then(|range| {
            let rows = rows.get(range.clone())?;
            selection_location(&display_path, rows)
        });

        let clip = p.clip(body);
        if rows.is_empty() {
            p.text(
                Face::Ui,
                12.5,
                body.x + 16.0,
                body.y + 24.0,
                "No text patch available for this file.",
                pal.muted,
                (body.w - 32.0).max(0.0),
            );
        } else {
            let faint = legible(pal.faint, ground, 3.0);
            let mut y = body.y + 6.0 - self.offset;
            for (i, row) in rows.iter().enumerate() {
                let h = match row {
                    ViewerRow::HunkHeader(_) => HUNK_HEAD_H,
                    ViewerRow::Code { .. } => LINE_H,
                    ViewerRow::Truncated(_) => 32.0,
                };
                if y + h >= body.y && y <= body.bottom() {
                    let r = Rect::new(body.x, y, body.w, h);
                    match row {
                        ViewerRow::HunkHeader(hdr) => {
                            p.fill(Rect::new(r.x, r.y, r.w, p.px()), pal.line);
                            p.fill(r, mix(ground, pal.line, 0.35));
                            p.text(Face::Mono, 10.5, r.x + 12.0, r.cy(), hdr, pal.muted, (r.w - 24.0).max(0.0));
                        }
                        ViewerRow::Code { num, sign, text, .. } => {
                            let tone = match sign {
                                '+' => Some(ink.add),
                                '-' => Some(ink.del),
                                _ => None,
                            };
                            if let Some(tone) = tone {
                                p.fill(r, mix(ground, tone, if pal.dark { 0.17 } else { 0.13 }));
                            }
                            if self.comments {
                                let hit = DiffHit::Line(i);
                                if selected.as_ref().is_some_and(|range| range.contains(&i)) {
                                    p.fill(r, pal.selection);
                                } else if self.hover == Some(hit) {
                                    p.fill(r, pal.hover);
                                }
                                let y = r.y.max(body.y);
                                self.hits.push((Rect::new(r.x, y, r.w, r.bottom().min(body.bottom()) - y), hit));
                            }
                            p.text_right(Face::Mono, 10.5, r.x + NUM_GUTTER_W - 8.0, r.cy(), &num.to_string(), faint);
                            if let Some(tone) = tone {
                                let glyph_s = if *sign == '+' { "+" } else { "−" };
                                p.text(Face::Mono, 11.5, r.x + NUM_GUTTER_W, r.cy(), glyph_s, tone, 12.0);
                            }
                            let tx = r.x + NUM_GUTTER_W + 16.0;
                            p.text(Face::Mono, 11.5, tx, r.cy(), text, pal.text, (r.right() - tx - 8.0).max(0.0));
                        }
                        ViewerRow::Truncated(note) => {
                            p.text(Face::Ui, 11.5, r.x + 16.0, r.cy(), note, pal.muted, (r.w - 32.0).max(0.0));
                        }
                    }
                }
                y += h;
            }
        }
        p.restore(clip);

        if self.comments {
            let foot = Rect::new(card.x + 12., body.bottom(), card.w - 24., footer_h);
            let comment = Rect::new(foot.right() - 94., foot.y + 5., 94., 26.);
            let enabled = self.location.is_some();
            p.rbox(comment, 5., if self.hover == Some(DiffHit::Comment) { pal.hover } else { pal.bar });
            p.text(
                Face::Ui,
                12.,
                comment.x + 9.,
                comment.cy(),
                "Add comment",
                if enabled { pal.text } else { pal.faint },
                82.,
            );
            let label = self.location.as_deref().unwrap_or("Click a line. Shift-click for a range.");
            p.text(Face::Ui, 11.5, foot.x, comment.cy(), label, pal.muted, (comment.x - foot.x - 8.).max(1.));
            if enabled {
                self.hits.push((comment, DiffHit::Comment));
            }
        }

        let track = Rect::new(body.right() + 1.0, body.y, GUTTER - 1.0, body.h);
        self.scrollbar = Scrollbar::new(track, self.max);
        if let Some(bar) = self.scrollbar {
            let dragging = self.grab.is_some();
            let hot = dragging || self.hover == Some(DiffHit::Scroll);
            let alpha = self.visibility.observe(self.offset, hot, now, motion);
            bar.draw(p, pal, self.offset, hot, dragging, alpha);
            self.hits.push((track, DiffHit::Scroll));
        }
    }
}

enum ViewerRow {
    HunkHeader(String),
    Code { num: usize, sign: char, text: String, before: Option<usize>, after: Option<usize> },
    Truncated(String),
}

fn selection_location(file: &str, rows: &[ViewerRow]) -> Option<String> {
    let mut before = Vec::new();
    let mut after = Vec::new();
    for row in rows {
        if let ViewerRow::Code { before: old, after: new, .. } = row {
            before.extend(old);
            after.extend(new);
        }
    }
    let lines = |numbers: &[&usize]| match (numbers.first(), numbers.last()) {
        (Some(first), Some(last)) if first == last => format!("line {first}"),
        (Some(first), Some(last)) => format!("lines {first}–{last}"),
        _ => String::new(),
    };
    match (before.is_empty(), after.is_empty()) {
        (true, true) => None,
        (false, true) => Some(format!("{file}, old {}", lines(&before))),
        (true, false) => Some(format!("{file}, {}", lines(&after))),
        (false, false) => Some(format!("{file}, old {}; new {}", lines(&before), lines(&after))),
    }
}
