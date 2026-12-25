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
//!
//! A closed compaction summary is searched too, in the text it shows when open. It is opened while
//! the current match is in it, and stays open when the bar is closed there.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use mdshared_term::Point;
use mdshared_ui::gfx::Rect;
use mdshared_ui::theme::Palette;

use super::rows::Id;
use super::{ItemId, Model, Page, Surface, Ui, intersection};
use crate::termfind::{Find, Hit, Options};

pub(super) const TYPING: Duration = Duration::from_millis(150);
const STREAMING: Duration = Duration::from_millis(400);
/// A conversation this small (in characters) is searched on each key.
const SMALL: usize = 200_000;
/// The match is scrolled to when it is not at least this far under the top (the bar is there).
const EDGE: f32 = 56.0;
/// Rectangles drawn for the matches of one row at most.
const MARKED: usize = 500;

/// A layout of the rows: the number [`Ui::rows_gen`] had when they were built.
type Key = u64;

/// The find bar over the conversation and what it found.
pub(crate) struct ConvFind {
    find: Find,
    /// The characters of each row's text, by row, for the layout `built` names.
    texts: Vec<Vec<char>>,
    built: Option<Key>,
    /// A conversation of up to this many bytes of text is searched on each key.
    small: usize,
    /// What the matches were found for.
    searched: Option<(String, Options, Key)>,
    /// The query or a toggle changed at this time and is not searched yet.
    edited: Option<Instant>,
    last: Option<Instant>,
    /// A search that waits for its time.
    due: Option<Instant>,
    /// For each row with matches: their places in the bar's list and the length of the text they
    /// were found in (a row that grew since is not marked until it is searched again).
    by_row: BTreeMap<Id, (Range<usize>, usize)>,
    /// The closed summary that was opened for the current match, and is closed when that moves on.
    opened: Option<ItemId>,
    /// A summary was opened or closed for the current match: it is scrolled to once the rows are
    /// laid out again.
    reveal: bool,
}

impl ConvFind {
    fn new() -> Self {
        ConvFind {
            find: Find::new(),
            texts: Vec::new(),
            built: None,
            small: SMALL,
            searched: None,
            edited: None,
            last: None,
            due: None,
            by_row: BTreeMap::new(),
            opened: None,
            reveal: false,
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

    pub(crate) fn take_find(&mut self) -> Option<ConvFind> {
        self.find.take()
    }

    pub(crate) fn restore_find(&mut self, mut conv: ConvFind) {
        conv.built = None;
        conv.searched = None;
        conv.texts.clear();
        conv.by_row.clear();
        conv.edited = Some(Instant::now());
        conv.opened = None;
        conv.reveal = false;
        self.find = Some(conv);
    }

    /// The row `id` is the reader's now: find does not close it.
    pub(super) fn find_leaves_open(&mut self, id: ItemId) {
        if let Some(c) = &mut self.find {
            c.opened.take_if(|opened| *opened == id);
        }
    }

    /// Another transcript is shown: its rows may have the same ids.
    pub(super) fn find_opened_none(&mut self) {
        if let Some(c) = &mut self.find {
            c.opened = None;
        }
    }

    /// Find's part of a frame, after the rows are laid out: brings the matches up to date and, when
    /// the current one is in a closed summary or left the one it had opened, lays them out again.
    pub(super) fn find_frame(&mut self, m: &Model, pal: &Palette, scale: f32, now: Instant) {
        let reveals = |ui: &Self| ui.find.as_ref().is_some_and(|c| c.reveal);
        self.find_refresh(now, reveals(self));
        // A second time when the match is in a summary that was left and entered again since the
        // last frame: only the rows without it show that it has to be opened.
        for _ in 0..2 {
            if !reveals(self) || self.page != Page::Conversation || self.find_off() {
                return;
            }
            if self.cache.is_none() {
                self.layout(m, pal, scale);
                self.find_refresh(now, true);
            }
            if let Some(c) = &mut self.find {
                c.reveal = false;
            }
            self.find_reveal();
        }
    }

    /// The query or a toggle changed: search again, at the time the size of the conversation
    /// allows.
    pub(crate) fn find_edited(&mut self, now: Instant) {
        self.navigate();
        if let Some(c) = &mut self.find {
            c.edited = Some(now);
        }
    }

    /// When a search that waits for its time may run.
    pub(super) fn take_find_wake(&mut self, now: Instant) -> bool {
        self.find.as_mut().and_then(|c| c.due.take_if(|at| *at <= now)).is_some()
    }

    pub(crate) fn find_deadline(&self) -> Option<Instant> {
        self.find.as_ref().filter(|_| !self.find_off())?.due
    }

    /// To the match above (`up`) or below, round from either end, scrolled into view.
    pub(crate) fn find_step(&mut self, up: bool, now: Instant) {
        self.navigate();
        self.find_refresh(now, true);
        if self.find.as_mut().and_then(|c| c.find.step(up)).is_some() {
            self.find_reveal();
        }
    }

    /// Brings the matches up to date with the query and the conversation, when they are due (or
    /// `force`), and scrolls to the match a changed query chose.
    pub(super) fn find_refresh(&mut self, now: Instant, force: bool) {
        // Hidden (the drawer has the keyboard): nothing is searched or marked until it shows again.
        if self.page != Page::Conversation || self.find_off() {
            return;
        }
        let Some(c) = self.find.as_mut() else { return };
        let query_same = c
            .searched
            .as_ref()
            .is_some_and(|(q, o, _)| q == c.find.field.text() && *o == c.find.options && c.edited.is_none());
        let content_same = c.searched.as_ref().is_some_and(|(_, _, key)| *key == self.rows_gen);
        if query_same && content_same {
            c.due = None;
            return;
        }
        let due = if !query_same {
            let size: usize = self.rows.iter().map(|r| r.find_len()).sum();
            if size <= c.small { now } else { c.edited.unwrap_or(now) + TYPING }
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
        if matcher.is_some() && c.built != Some(self.rows_gen) {
            c.texts = self.rows.iter().map(|r| r.find_chars().map(|(_, c)| c).collect()).collect();
            c.built = Some(self.rows_gen);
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
                if found.is_empty() {
                    continue;
                }
                let Some(row) = self.rows.get(i) else { continue };
                // Positions of the characters searched are the text's own; a mismatch is skipped, never indexed.
                let starts: Vec<usize> = row.find_chars().map(|(at, _)| at).collect();
                let first = hits.len();
                for &(a, b) in &found {
                    let Some(&start) = starts.get(a) else { continue };
                    let end = starts.get(b + 1).copied().unwrap_or_else(|| row.find_len());
                    hits.push(Hit { start: Point::new(i as u64, start), end: Point::new(i as u64, end) });
                }
                if hits.len() == first {
                    continue;
                }
                let shown = row.body.as_ref().map_or(0, |b| b.text().len());
                by_row.insert(self.rows[i].id.clone(), (first..hits.len(), shown));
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
        c.searched = Some((query, c.find.options, self.rows_gen));
        c.edited = None;
        c.last = Some(now);
        if !query_same && current.is_some() {
            self.find_reveal();
        }
    }

    /// The current match is in the row `at`: opens it if it is a closed summary (`closed`), and
    /// closes the one opened for a match before. True when it did, and the match has to wait for
    /// the rows to be laid out.
    fn find_unfold(&mut self, at: &Id, closed: bool) -> bool {
        let Some(c) = &mut self.find else { return false };
        let left = c.opened.take_if(|opened| Id::Tool(*opened) != *at);
        let entered = if let (Id::Tool(id), true) = (at, closed) { Some(*id) } else { None };
        if left.or(entered).is_none() {
            return false;
        }
        c.opened = entered;
        c.reveal = true;
        if let Some(id) = left {
            self.tool_expanded.remove(&id);
        }
        self.tool_expanded.extend(entered);
        self.folded(at.clone());
        true
    }

    /// Scrolls the conversation so that the current match shows, a third of the way down, unless
    /// it already shows.
    fn find_reveal(&mut self) {
        // The matches name rows of the layout they were found in.
        if self.find.as_ref().is_none_or(|c| c.searched.as_ref().is_none_or(|(_, _, key)| *key != self.rows_gen)) {
            return;
        }
        let Some(hit) = self.find.as_ref().and_then(|c| c.find.current()) else { return };
        let Some(row) = self.rows.get(hit.start.line as usize) else { return };
        let (id, closed) = (row.id.clone(), row.closed_summary());
        if self.find_unfold(&id, closed) {
            return;
        }
        let Some(row) = self.rows.get(hit.start.line as usize) else { return };
        let shown = row.body.as_ref().map_or(0, |b| b.text().len());
        let first = if hit.end.col <= shown {
            let Some(body) = &row.body else { return };
            let Some(first) = body.text_rects(hit.start.col..hit.end.col).first().copied() else { return };
            first
        } else {
            // In a paste's card above the text.
            let Some(card) = card_of(row, hit.start.col) else { return };
            let text = row.body.is_some() || !row.pictures.is_empty();
            let top = -super::rows::pastes_height(row.pastes.len(), text)
                + card as f32 * (super::rows::PASTE_H + super::rows::PASTE_GAP);
            Rect::new(0.0, top, 0.0, super::rows::PASTE_H)
        };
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
        // The first MARKED matches of a row, and the current one wherever it is.
        let current_late = shown.filter(|i| range.contains(i) && *i >= range.start + MARKED);
        for i in range.clone().take(MARKED).chain(current_late) {
            let Some(hit) = matches.get(i) else { break };
            // A match in a paste's card is marked on the card (`find_card_marks`).
            if hit.end.col > *len {
                continue;
            }
            let (colour, alpha) = if shown == Some(i) { (pal.find_current, current) } else { (pal.find_mark, others) };
            for r in text.text_rects(hit.start.col..hit.end.col) {
                let r = Rect::new(at.0 + r.x, at.1 + r.y, r.w, r.h);
                if intersection(r, clip).is_some() {
                    p.fill_a(r, colour, alpha);
                }
            }
        }
    }

    /// For each paste card of `row`, whether a match is in it: `Some(true)` for the current one.
    pub(super) fn find_card_marks(&self, row: &super::rows::Row) -> Vec<Option<bool>> {
        let mut marks = vec![None; row.pastes.len()];
        if row.pastes.is_empty() || self.find_off() {
            return marks;
        }
        let Some(c) = &self.find else { return marks };
        let Some((range, len)) = c.by_row.get(&row.id) else { return marks };
        let shown = c.find.current_index();
        for i in range.clone() {
            let Some(hit) = c.find.matches().get(i) else { break };
            if hit.start.col < *len {
                continue;
            }
            if let Some(card) = card_of(row, hit.start.col).and_then(|card| marks.get_mut(card)) {
                *card = Some(card.unwrap_or(false) || shown == Some(i));
            }
        }
        marks
    }

    /// The matches of the conversation, as the bar counts them.
    #[cfg(test)]
    pub(crate) fn find_matches(&self) -> usize {
        self.find.as_ref().map_or(0, |c| c.find.matches().len())
    }
}

#[cfg(test)]
impl Ui {
    /// A conversation of more than `bytes` of text counts as too long to search on each key.
    pub(super) fn find_small_limit(&mut self, bytes: usize) {
        if let Some(c) = &mut self.find {
            c.small = bytes;
        }
    }

    /// When the matches were last searched, and whether a search waits.
    pub(super) fn find_state(&self) -> (Option<Instant>, Option<Instant>) {
        self.find.as_ref().map_or((None, None), |c| (c.last, c.due))
    }
}

impl Ui {
    /// The bar is not in use: the drawer has the keyboard, or the Session view (not Chat) is drawn.
    pub(super) fn find_off(&self) -> bool {
        self.find_hidden || !self.chat
    }
}

impl Ui {
    /// The conversation's bar is not the one in use: it is not marked or searched while hidden.
    pub(crate) fn set_find_hidden(&mut self, hidden: bool) {
        self.find_hidden = hidden;
    }
}

#[cfg(test)]
impl Ui {
    /// Opens or closes the first tool line or group, as a click on it does: the rows are built again.
    pub(crate) fn toggle_first_fold(&mut self) -> bool {
        let Some(id) = self.rows.iter().find_map(|r| match r.id {
            Id::Tool(id) | Id::Group(id) => Some(id),
            _ => None,
        }) else {
            return false;
        };
        for set in [&mut self.expanded, &mut self.tool_expanded] {
            if !set.remove(&id) {
                set.insert(id);
            }
        }
        self.cache = None;
        true
    }
}

/// The card of `row` whose paste holds the byte `col` of its [`find_text`].
fn card_of(row: &super::rows::Row, col: usize) -> Option<usize> {
    let mut at = row.body.as_ref().map_or(0, |b| b.text().len());
    for (index, card) in row.pastes.iter().enumerate() {
        let start = at + 1;
        at = start + card.text.len();
        if (start..=at).contains(&col) {
            return Some(index);
        }
    }
    None
}
