//! The scrolling folder list of the New session dialog: the folders, the filtered rows, the
//! keyboard's highlight and the scroll position.

use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::KeyName;
use mdshared_ui::pane::draw_row_fill;
use mdshared_ui::scroll::{BarPointer, Bars, draw_scrollbar, scrollbar};
use mdshared_ui::viewport::Viewport;
use std::time::Instant;

use super::{Draw, ROW};
use crate::list::{ago, now_ms};
use crate::recent_folders::{Folder, matching};
use crate::state::Target;

pub const ROW_H: f32 = 28.0;
/// The rows shown at once, in a window with room for them.
pub const ROWS: usize = 8;

pub struct List {
    all: Vec<Folder>,
    /// Indices into `all`: the rows, after the filter.
    shown: Vec<usize>,
    query: String,
    /// The row the keyboard is on, which Enter picks.
    pub highlight: Option<usize>,
    scroll: f32,
    /// What the last frame laid out.
    area: Rect,
    track: Option<(Rect, Rect)>,
    /// The scrollbar's mouse: the held thumb, and the track's paging that repeats while held
    /// (toolkit `scroll::BarPointer`, 2026-12-06).
    bar: BarPointer,
}

impl List {
    pub fn new(all: Vec<Folder>) -> Self {
        let shown = matching(&all, "");
        Self {
            all,
            shown,
            query: String::new(),
            highlight: None,
            scroll: 0.0,
            area: Rect::new(0.0, 0.0, 0.0, ROWS as f32 * ROW_H),
            track: None,
            bar: BarPointer::default(),
        }
    }

    pub fn folder(&self, row: usize) -> Option<&Folder> {
        self.shown.get(row).map(|&i| &self.all[i])
    }

    #[cfg(test)]
    pub fn folders(&self) -> impl Iterator<Item = &Folder> {
        self.shown.iter().map(|&i| &self.all[i])
    }

    #[cfg(test)]
    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    #[cfg(test)]
    pub fn track(&self) -> Option<(Rect, Rect)> {
        self.track
    }

    /// New folders (a finished disk check or scan); the filter and the highlighted folder stay.
    pub fn set_folders(&mut self, all: Vec<Folder>) {
        let key = self.highlight.and_then(|row| self.folder(row)).map(|f| f.key.clone());
        self.shown = matching(&all, &self.query);
        self.all = all;
        self.highlight = key.and_then(|key| self.shown.iter().position(|&i| self.all[i].key == key));
        self.clamp();
    }

    /// The field's text. Words that are not a path highlight the first match, so Enter picks it;
    /// a typed path is left for Enter to start.
    pub fn filter(&mut self, text: &str) {
        self.query = text.to_string();
        self.shown = matching(&self.all, text);
        let words = !text.trim().is_empty() && !text.contains(['\\', '/', ':']);
        self.highlight = (words && !self.shown.is_empty()).then_some(0);
        self.scroll = 0.0;
    }

    /// The list's height with `room` for it: whole rows, at most [`ROWS`]. It follows the number
    /// of folders, not of matches, so the dialog stays still while filtering.
    pub fn height(&self, room: f32) -> f32 {
        let fits = ((room / ROW_H).floor() as usize).clamp(1, ROWS);
        self.all.len().clamp(1, fits) as f32 * ROW_H
    }

    /// "3 of 57" while the filter hides some, else how many there are when they do not all show.
    pub fn count(&self) -> Option<String> {
        if self.shown.len() < self.all.len() {
            Some(format!("{} of {}", self.shown.len(), self.all.len()))
        } else {
            (self.all.len() > self.page()).then(|| format!("{} folders", self.all.len()))
        }
    }

    /// Whole rows in view.
    pub fn page(&self) -> usize {
        ((self.area.h / ROW_H) as usize).max(1)
    }

    fn max_scroll(&self) -> f32 {
        (self.shown.len() as f32 * ROW_H - self.area.h).max(0.0)
    }

    fn clamp(&mut self) {
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
    }

    /// Moves the highlight for an arrow, page, Home or End key and brings it into view. False
    /// with no rows.
    pub fn step(&mut self, key: &KeyName) -> bool {
        let Some(last) = self.shown.len().checked_sub(1) else { return false };
        let page = self.page();
        let to = match (key, self.highlight) {
            (KeyName::Home, _) => 0,
            (KeyName::End, _) => last,
            (_, None) => 0,
            (KeyName::Up, Some(row)) => row.saturating_sub(1),
            (KeyName::Down, Some(row)) => row + 1,
            (KeyName::PageUp, Some(row)) => row.saturating_sub(page),
            (KeyName::PageDown, Some(row)) => row + page,
            (_, Some(row)) => row,
        }
        .min(last);
        self.highlight = Some(to);
        let top = to as f32 * ROW_H;
        self.scroll = self.scroll.min(top).max(top + ROW_H - self.area.h);
        self.clamp();
        true
    }

    /// A wheel movement, positive away from the user (towards the top).
    pub fn wheel(&mut self, dy: f32) {
        self.scroll -= dy;
        self.clamp();
    }

    fn viewport(&self) -> Viewport {
        let content = self.shown.len() as f32 * ROW_H;
        Viewport {
            content: (0.0, f64::from(content)),
            view: (0.0, f64::from(self.area.h)),
            offset: (0.0, f64::from(self.scroll)),
        }
    }

    /// Runs `f` on the bar with the list's viewport and keeps the offset it leaves.
    fn with_bar<R>(&mut self, f: impl FnOnce(&mut BarPointer, &mut Viewport, Bars) -> R) -> R {
        let mut vp = self.viewport();
        let bars = (self.track, None);
        let out = f(&mut self.bar, &mut vp, bars);
        self.scroll = vp.offset.1 as f32;
        self.clamp();
        out
    }

    /// A press on the scrollbar: the thumb is taken where it was pressed, or the track pages
    /// once towards the press and again while it is held. True when the bar took it.
    pub fn scroll_press(&mut self, x: f32, y: f32, now: Instant) -> bool {
        self.with_bar(|bar, vp, bars| bar.press(vp, bars, x, y, now).over)
    }

    /// The pointer moved; true while the bar holds a press (the thumb follows the pointer), or
    /// when the pointer came onto the bar or left it (it widens while hovered).
    pub fn scroll_drag(&mut self, x: f32, y: f32) -> bool {
        self.with_bar(|bar, vp, bars| {
            let out = bar.pointer_move(vp, bars, x, y);
            out.over && bar.held().is_some() || out.changed
        })
    }

    /// The button went up; true when the bar held the press.
    pub fn scroll_release(&mut self, x: f32, y: f32) -> bool {
        let held = self.bar.held().is_some();
        let bars = (self.track, None);
        let out = self.bar.release(bars, x, y);
        held || out.over
    }

    /// The press was lost (focus went): nothing more pages; the offset stays.
    pub fn scroll_cancel(&mut self) -> bool {
        let held = self.bar.held().is_some();
        self.bar.cancel();
        held
    }

    /// When the held track pages next.
    pub fn scroll_deadline(&self) -> Option<Instant> {
        self.bar.deadline()
    }

    /// The held track's next page, when due. True when the list moved.
    pub fn scroll_tick(&mut self, now: Instant) -> bool {
        self.with_bar(|bar, vp, bars| bar.tick(vp, bars, now).scrolled)
    }

    /// Draws the rows in view into `area`. `chosen` is the key of the folder in the field.
    pub fn draw(&mut self, d: &mut Draw<'_>, p: &mut Painter, area: Rect, chosen: &str, focused: bool) {
        let pal = d.pal;
        self.area = area;
        self.clamp();
        p.frame(area.inset(-1.0), 5.0, pal.field, if focused { pal.accent } else { pal.line });
        let content = self.shown.len() as f32 * ROW_H;
        self.track = scrollbar(area, content, area.h, self.scroll);
        if self.shown.is_empty() {
            let text = if self.all.is_empty() { "No recent folders." } else { "No folder matches." };
            p.text(Face::Ui, 12.0, area.x + 10.0, area.y + ROW_H / 2.0, text, pal.muted, area.w - 20.0);
            return;
        }
        let width = area.w - if self.track.is_some() { 12.0 } else { 0.0 };
        let now = now_ms();
        let old = p.clip(area);
        let first = (self.scroll / ROW_H) as usize;
        for row in first..self.shown.len() {
            let r = Rect::new(area.x, area.y + row as f32 * ROW_H - self.scroll, width, ROW_H);
            if r.y >= area.bottom() {
                break;
            }
            let folder = &self.all[self.shown[row]];
            let target = Target::Dialog(ROW + row as u32);
            let selected = match self.highlight {
                Some(highlight) => highlight == row,
                None => folder.key == chosen,
            };
            draw_row_fill(p, &pal, r, d.hover == Some(target), d.pressed == Some(target), selected);

            let time = ago(now, folder.last_active_ms);
            let time_w = p.text_right(Face::Ui, 12.0, r.right() - 10.0, r.cy(), &time, pal.muted);
            let left = r.x + 10.0;
            let room = (r.right() - 10.0 - time_w - 16.0 - left).max(0.0);
            let name_w = p.text(Face::Ui, 13.0, left, r.cy(), &folder.name, pal.text, room);
            let parent_x = left + name_w + 10.0;
            let rest = left + room - parent_x;
            if rest > 24.0 {
                p.text(Face::Ui, 12.0, parent_x, r.cy(), &folder.parent, pal.muted, rest);
            }

            let top = r.y.max(area.y);
            let hit = Rect::new(r.x, top, r.w, (r.bottom().min(area.bottom()) - top).max(0.0));
            d.hits.push((hit, target));
        }
        p.restore(old);
        if let Some((track, thumb)) = self.track {
            draw_scrollbar(p, &pal, track, thumb, self.bar.active().0);
        }
    }
}
