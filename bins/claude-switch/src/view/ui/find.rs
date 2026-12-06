//! Find in the conversation of Chat (Ctrl+Shift+F while the conversation has the keyboard): the
//! same bar as the terminal's ([`crate::termfind`]), the matches in the text of the rows as they
//! are shown, marked over the text, the current one scrolled into view.
//!
//! The text of the rows is copied once for each layout of the conversation, and only when a
//! search needs it; a search runs when the query or a toggle changed (at once in a conversation
//! of up to [`SMALL`] characters, otherwise [`TYPING`] after the last key) and again at most every
//! [`STREAMING`] while the conversation grows, so that typing or a streaming answer does not read
//! the whole conversation on each frame. A match is a [`Hit`] whose `line` is the row and whose
//! columns are the bytes of the row's text, so the bar's count, previous and next are the
//! terminal's own.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use mdshared_term::Point;
use mdshared_ui::gfx::Rect;
use mdshared_ui::theme::Palette;

use super::rows::Id;
use super::{Page, Surface, Ui, intersection};
use crate::termfind::{Find, Hit, Options};

pub(super) const TYPING: Duration = Duration::from_millis(150);
const STREAMING: Duration = Duration::from_millis(400);
/// A conversation this small (in characters) is searched on each key.
const SMALL: usize = 200_000;
/// The match is scrolled to when it is not at least this far under the top (the bar is there).
const EDGE: f32 = 56.0;
/// Rectangles drawn for the matches of one row at most.
const MARKED: usize = 500;

type Key = (u64, f32, f32, Palette);

/// The find bar over the conversation and what it found.
pub(crate) struct ConvFind {
    find: Find,
    /// The characters of each row's text, by row, for the layout `built` names.
    texts: Vec<Vec<char>>,
    built: Option<Key>,
    /// The characters in all.
    total: usize,
    /// What the matches were found for.
    searched: Option<(String, Options, Option<Key>)>,
    /// The query or a toggle changed at this time and is not searched yet.
    edited: Option<Instant>,
    last: Option<Instant>,
    /// A search that waits for its time.
    due: Option<Instant>,
    /// For each row with matches: their places in the bar's list and the length of the text they
    /// were found in (a row that grew since is not marked until it is searched again).
    by_row: BTreeMap<Id, (Range<usize>, usize)>,
}

impl ConvFind {
    fn new() -> Self {
        ConvFind {
            find: Find::new(),
            texts: Vec::new(),
            built: None,
            total: 0,
            searched: None,
            edited: None,
            last: None,
            due: None,
            by_row: BTreeMap::new(),
        }
    }
}

impl Ui {
    pub(crate) fn find(&self) -> Option<&Find> {
        self.find.as_ref().map(|c| &c.find)
    }

    pub(crate) fn find_mut(&mut self) -> Option<&mut Find> {
        self.find.as_mut().map(|c| &mut c.find)
    }

    /// Opens the bar (or gives it the keyboard again), its text selected.
    pub(crate) fn find_open(&mut self) {
        let c = self.find.get_or_insert_with(ConvFind::new);
        c.find.focused = true;
        c.find.field.select_all();
    }

    pub(crate) fn find_close(&mut self) {
        self.find = None;
    }

    /// The query or a toggle changed: search again, at the time the size of the conversation
    /// allows.
    pub(crate) fn find_edited(&mut self, now: Instant) {
        if let Some(c) = &mut self.find {
            c.edited = Some(now);
        }
    }

    /// When a search that waits for its time may run.
    pub(crate) fn find_deadline(&self) -> Option<Instant> {
        self.find.as_ref()?.due
    }

    /// To the match above (`up`) or below, round from either end, scrolled into view.
    pub(crate) fn find_step(&mut self, up: bool, now: Instant) {
        self.find_refresh(now, true);
        if self.find.as_mut().and_then(|c| c.find.step(up)).is_some() {
            self.find_reveal();
        }
    }

    /// Brings the matches up to date with the query and the conversation, when they are due (or
    /// `force`), and scrolls to the match a changed query chose.
    pub(super) fn find_refresh(&mut self, now: Instant, force: bool) {
        if self.page != Page::Conversation {
            return;
        }
        let Some(c) = self.find.as_mut() else { return };
        let query_same = c
            .searched
            .as_ref()
            .is_some_and(|(q, o, _)| q == c.find.field.text() && *o == c.find.options && c.edited.is_none());
        let content_same = c.searched.as_ref().is_some_and(|(_, _, key)| *key == self.cache);
        if query_same && content_same {
            c.due = None;
            return;
        }
        let due = if !query_same {
            if c.total <= SMALL { now } else { c.edited.unwrap_or(now) + TYPING }
        } else {
            c.last.map_or(now, |last| last + STREAMING)
        };
        if !force && now < due {
            c.due = Some(due);
            return;
        }
        c.due = None;
        let query = c.find.field.text().to_owned();
        let matcher = if query_same { c.find.compiled() } else { c.find.compile() };
        if matcher.is_some() && c.built != self.cache {
            c.texts = self
                .rows
                .iter()
                .map(|r| r.body.as_ref().map_or_else(Vec::new, |b| b.text().chars().collect()))
                .collect();
            c.total = c.texts.iter().map(Vec::len).sum();
            c.built = self.cache;
        }
        // The current match, to keep when only the conversation changed: its row and place in it.
        let kept = query_same
            .then(|| {
                let at = c.find.current_index()?;
                let hit = c.find.matches().get(at)?;
                let (id, _) = c.by_row.iter().find(|(_, (range, _))| range.contains(&at))?;
                Some((id.clone(), hit.start.col))
            })
            .flatten();
        let mut hits: Vec<Hit> = Vec::new();
        let mut by_row = BTreeMap::new();
        let mut found = Vec::new();
        if let Some(matcher) = &matcher {
            for (i, chars) in c.texts.iter().enumerate().filter(|(_, chars)| !chars.is_empty()) {
                found.clear();
                matcher.find(chars, &mut found);
                let Some(text) = self.rows.get(i).and_then(|r| r.body.as_ref()).map(|b| b.text()) else { continue };
                if found.is_empty() {
                    continue;
                }
                let starts: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
                let first = hits.len();
                for &(a, b) in &found {
                    let end = starts.get(b + 1).copied().unwrap_or(text.len());
                    hits.push(Hit { start: Point::new(i as u64, starts[a]), end: Point::new(i as u64, end) });
                }
                by_row.insert(self.rows[i].id.clone(), (first..hits.len(), text.len()));
            }
        }
        let empty = hits.is_empty();
        c.find.install(hits, None);
        let current = match kept {
            Some((id, col)) => by_row.get(&id).and_then(|(range, _)| {
                range.clone().find(|i| c.find.matches().get(*i).is_some_and(|h| h.start.col == col))
            }),
            None if query_same => None,
            None => {
                // As the terminal's: the last match that starts above the foot of what is shown.
                let foot = self.rows.partition_point(|r| r.top <= self.offset + self.body.h);
                c.find.last_before(Point::new(foot as u64, 0)).or((!empty).then_some(0))
            }
        };
        let hits = c.find.matches().to_vec();
        c.find.install(hits, current);
        c.by_row = by_row;
        c.searched = Some((query, c.find.options, self.cache));
        c.edited = None;
        c.last = Some(now);
        if !query_same && current.is_some() {
            self.find_reveal();
        }
    }

    /// Scrolls the conversation so that the current match shows, a third of the way down, unless
    /// it already shows.
    fn find_reveal(&mut self) {
        let Some(hit) = self.find.as_ref().and_then(|c| c.find.current()) else { return };
        let Some(row) = self.rows.get(hit.start.line as usize) else { return };
        let Some(body) = &row.body else { return };
        let Some(first) = body.text_rects(hit.start.col..hit.end.col).first().copied() else { return };
        let y = row.top + row.geo.ty + first.y;
        let height = self.shown_body().h;
        if y >= self.offset + EDGE && y + first.h <= self.offset + height {
            return;
        }
        self.scroll_to(Surface::Conversation, (y - height / 3.0).max(0.0));
    }

    /// Marks the matches in the row `id`, whose text is drawn from `(x, y)`, over what is drawn.
    pub(super) fn find_marks(
        find: &Option<ConvFind>,
        p: &mut mdshared_ui::gfx::Painter,
        pal: &Palette,
        id: &Id,
        text: &super::rows::Body,
        at: (f32, f32),
        clip: Rect,
    ) {
        let Some(c) = find else { return };
        let Some((range, len)) = c.by_row.get(id) else { return };
        if *len != text.text().len() {
            return;
        }
        let (others, current) = if pal.dark { (0.38, 0.62) } else { (0.45, 0.62) };
        let matches = c.find.matches();
        let shown = c.find.current_index();
        for i in range.clone().take(MARKED) {
            let Some(hit) = matches.get(i) else { break };
            let (colour, alpha) = if shown == Some(i) { (pal.find_current, current) } else { (pal.find_mark, others) };
            for r in text.text_rects(hit.start.col..hit.end.col) {
                let r = Rect::new(at.0 + r.x, at.1 + r.y, r.w, r.h);
                if intersection(r, clip).is_some() {
                    p.fill_a(r, colour, alpha);
                }
            }
        }
    }

    /// The matches of the conversation, as the bar counts them.
    #[cfg(test)]
    pub(crate) fn find_matches(&self) -> usize {
        self.find.as_ref().map_or(0, |c| c.find.matches().len())
    }
}

#[cfg(test)]
impl Ui {
    /// Makes the next search behave as in a conversation too long to search on each key.
    pub(super) fn find_pretend_large(&mut self) {
        if let Some(c) = &mut self.find {
            c.total = SMALL + 1;
        }
    }

    /// When the matches were last searched, and whether a search waits.
    pub(super) fn find_state(&self) -> (Option<Instant>, Option<Instant>) {
        self.find.as_ref().map_or((None, None), |c| (c.last, c.due))
    }
}
