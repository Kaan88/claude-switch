//! The "Unread since 20:41" line (owner, 2026-12-17; docs/DESIGN.md, "Unread since"): a chat tab
//! that got new entries while another tab was shown marks the first of them with a divider when
//! the owner comes back, until the tab is left again.
//!
//! Everything is decided on a tab switch and at the layouts the conversation makes anyway (they
//! run when the rows change, not per frame). Each layout of the conversation notes where what it
//! showed ends; leaving keeps the last such note and whether the view followed the end; coming
//! back names the range from there to where the conversation ends at that moment; the first
//! layout that holds a row of that range puts the line above it, once, and keeps it on that row.

use claude_switch_core::transcript::{ItemId, timestamp_ms};
use mdshared_app::fmt::Civil;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::theme::Palette;

use super::rows::{Id, Row, Style};
use crate::view::model::Model;

/// The line's height, its air included: a row below it starts this much lower.
pub(super) const UNREAD_H: f32 = 32.0;
/// Room left above the line when a tab opens scrolled to it.
const ABOVE: f32 = 12.0;

/// What the last layout of the conversation showed: entries from `from` on were not in it.
#[derive(Clone, Debug, PartialEq)]
struct Seen {
    generation: u64,
    agent: Option<String>,
    from: ItemId,
}

/// The conversation as the tab left it.
#[derive(Clone, Debug, PartialEq)]
struct Left {
    seen: Seen,
    /// The view followed the end: coming back opens at the line.
    following: bool,
    /// When the tab was left (Unix seconds): the line's time when the entry has none.
    at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum State {
    #[default]
    Off,
    /// Shown again: the first row from `seen.from` and before `before` that is a new entry of its
    /// own gets the line. What a Claude tab's reader had not read yet when the tab was shown
    /// comes with its next poll; until a row of the range is laid out nothing is placed.
    Pending { seen: Seen, before: ItemId, scroll: bool, at: i64 },
    /// Above this row until the tab is left, or dropped when the row is gone. An OpenCode chat
    /// whose message parts are numbered again is read afresh (a reset): the line goes with it.
    Placed {
        generation: u64,
        agent: Option<String>,
        before: ItemId,
        row: ItemId,
        /// The entry's time (Unix seconds), its words, and until when they hold (the next local
        /// midnight, when "20:41" has to say its date).
        secs: i64,
        label: String,
        until: i64,
        top: Option<f32>,
    },
}

/// Where the rows builder puts the line ([`super::rows::Rows`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Place {
    #[default]
    Off,
    /// The first row (not a prompt, not a step of a run) whose entry is in `from..before`.
    Range { from: ItemId, before: ItemId },
    /// The row it was placed above before.
    Row(ItemId),
}

impl Place {
    /// Whether the line goes above `row`: asked once per row until it is placed. The steps of a
    /// run never get it, open or folded: a run on screen before that grew while away is not new,
    /// and a new run has its own line first.
    fn here(self, row: &Row, in_run: bool) -> bool {
        if row.style == Style::Prompt || in_run || row.step.is_some() {
            return false;
        }
        let (Id::Message(id) | Id::Tool(id) | Id::Group(id)) = row.id else { return false };
        match self {
            Place::Off => false,
            Place::Range { from, before } => from <= id && id < before,
            Place::Row(row) => row == id,
        }
    }
}

/// The rows builder's part: where the line goes, where it went (the row and the line's top), and
/// whether the rows being laid out are the steps of a run.
#[derive(Default)]
pub(super) struct Marker {
    place: Place,
    pub at: Option<(ItemId, f32)>,
    pub in_run: bool,
}

impl Marker {
    pub(super) fn new(place: Place) -> Self {
        Self { place, ..Self::default() }
    }

    /// The line goes above `row` (not yet placed): where its id is.
    pub(super) fn here(&self, row: &Row) -> Option<ItemId> {
        if self.at.is_some() || !self.place.here(row, self.in_run) {
            return None;
        }
        let (Id::Message(id) | Id::Tool(id) | Id::Group(id)) = row.id else { return None };
        Some(id)
    }
}

#[derive(Default)]
pub(super) struct Unread {
    seen: Option<Seen>,
    left: Option<Left>,
    state: State,
    /// The line was placed in a tab that followed the end: open at it once the reading that the
    /// switch began has caught up.
    scroll: bool,
    /// The host's word that the conversation is read in (an OpenCode chat: its history loaded);
    /// `None` takes the model's.
    ready: Option<bool>,
    /// A test's own "now" (Unix seconds): the line's words never depend on the wall clock there.
    #[cfg(test)]
    now: Option<i64>,
}

impl Unread {
    /// A layout showed the conversation: what it holds was seen. While it is being read in again
    /// (a reconnect) what was seen before stands; nothing is noted while it is read in, nor when
    /// an empty view has earlier history to load (its entries would read as new).
    fn drawn(&mut self, m: &Model) {
        if !self.ready.unwrap_or(m.loaded) {
            return;
        }
        self.seen = None;
        let from = match (m.read_to(), m.items.keys().next_back()) {
            (Some(offset), _) => ItemId { offset, block: 0 },
            (None, Some(id)) => ItemId { offset: id.offset, block: id.block + 1 },
            (None, None) if m.has_earlier => return,
            (None, None) => ItemId { offset: 0, block: 0 },
        };
        self.seen = Some(Seen { generation: m.generation, agent: m.agent.clone(), from });
    }

    /// The tab stops showing: what its last layout showed was seen, and the line goes. Only
    /// Chat's conversation counts. True when a line was laid out (the rows lose its room).
    fn leave(&mut self, chat: bool, following: bool, now: i64) -> bool {
        self.left = self.seen.clone().filter(|_| chat).map(|seen| Left { seen, following, at: now });
        self.scroll = false;
        matches!(std::mem::take(&mut self.state), State::Placed { .. })
    }

    /// The tab shows again; `before` is where the conversation ends at this moment (left out):
    /// what lies between what was seen and it arrived while away. Nothing for a tab not shown
    /// since it opened, for a subagent's conversation, nor when the conversation was read afresh
    /// meanwhile (its entries may have been numbered again). True when a row of the range is
    /// already there to place the line on.
    fn arrive(&mut self, m: &Model, before: Option<ItemId>) -> bool {
        self.scroll = false;
        self.state = State::Off;
        let (Some(Left { seen, following, at }), Some(before)) = (self.left.take(), before) else { return false };
        if m.agent.is_some() || seen.agent.is_some() || seen.generation != m.generation || seen.from >= before {
            return false;
        }
        let there = m.items.range(seen.from..before).next().is_some();
        self.state = State::Pending { seen, before, scroll: following, at };
        there
    }

    /// Forgets what was seen and any line: the entries were numbered again.
    fn forget(&mut self) -> bool {
        self.seen = None;
        self.left = None;
        self.scroll = false;
        !matches!(std::mem::take(&mut self.state), State::Off)
    }

    /// The owner scrolled: no automatic scroll to the line after that.
    fn cancel_scroll(&mut self) {
        self.scroll = false;
        if let State::Pending { scroll, .. } = &mut self.state {
            *scroll = false;
        }
    }

    /// Where the next layout of the conversation puts the line. Off (and dropped) once the
    /// conversation is another one (read afresh, a subagent's) or the line's row is gone.
    fn place(&mut self, m: &Model, shown: bool) -> Place {
        let place = match &self.state {
            State::Off => return Place::Off,
            State::Pending { seen, .. } if seen.generation != m.generation || seen.agent != m.agent => None,
            State::Placed { generation, agent, row, .. }
                if *generation != m.generation || *agent != m.agent || !m.items.contains_key(row) =>
            {
                None
            }
            _ if !shown => Some(Place::Off),
            State::Pending { seen, before, .. } => Some(Place::Range { from: seen.from, before: *before }),
            State::Placed { row, .. } => Some(Place::Row(*row)),
        };
        place.unwrap_or_else(|| {
            self.state = State::Off;
            self.scroll = false;
            Place::Off
        })
    }

    /// What the layout did with `place`: the row the line went above and its top, if any. A
    /// line not placed again lost its row (a rewind took it, or its run was folded): it goes,
    /// rather than move to another row.
    fn placed(&mut self, place: Place, at: Option<(ItemId, f32)>, m: &Model, now: impl FnOnce() -> i64) {
        match (&mut self.state, at) {
            (State::Pending { seen, before, scroll, at: left_at }, Some((row, top))) => {
                let Some(item) = m.items.get(&row) else { return };
                let secs = item.timestamp.as_deref().and_then(timestamp_ms).map_or(*left_at, |ms| ms.div_euclid(1000));
                let (label, until) = words(secs, now());
                self.scroll = *scroll;
                self.state = State::Placed {
                    generation: seen.generation,
                    agent: seen.agent.take(),
                    before: *before,
                    row,
                    secs,
                    label,
                    until,
                    top: Some(top),
                };
            }
            (State::Placed { top, .. }, Some((_, at))) => *top = Some(at),
            (State::Placed { .. }, None) if place != Place::Off => {
                self.state = State::Off;
                self.scroll = false;
            }
            (State::Placed { top, .. }, None) => *top = None,
            _ => {}
        }
    }

    /// The line's top in the rows, while it is laid out.
    fn top(&self) -> Option<f32> {
        match &self.state {
            State::Placed { top, .. } => *top,
            _ => None,
        }
    }

    /// The reading the switch began has caught up: a Claude tab's reader has looked at the
    /// transcript as far as it went then (a tab hidden is read only now and then), a record still
    /// being written included, which may never end. In memory, at once.
    fn caught_up(&self, m: &Model) -> bool {
        match &self.state {
            State::Placed { before, .. } => m.read_through().is_none_or(|at| at >= before.offset),
            _ => true,
        }
    }

    /// Where to scroll so the line is in view near the top, once, after it was placed in a tab
    /// that had followed the end. While the end shows the line and more may still be read in,
    /// it waits; once all is in and the end still shows it, nothing.
    fn take_scroll(&mut self, max: f32, m: &Model) -> Option<f32> {
        if !self.scroll {
            return None;
        }
        let top = self.top()?;
        let target = (top - ABOVE).max(0.0);
        if target < max {
            self.scroll = false;
            return Some(target);
        }
        if self.caught_up(m) {
            self.scroll = false;
        }
        None
    }

    /// Unix seconds now, or the time a test fixed.
    fn clock(&self) -> impl Fn() -> i64 + use<> {
        let fixed = self.fixed_now();
        move || fixed.unwrap_or_else(|| (crate::list::now_ms() / 1000) as i64)
    }

    #[cfg(test)]
    fn fixed_now(&self) -> Option<i64> {
        self.now
    }

    #[cfg(not(test))]
    fn fixed_now(&self) -> Option<i64> {
        None
    }

    /// The line's words, said again when the day they were said on is over.
    fn label(&mut self, now: i64) -> Option<&str> {
        let State::Placed { secs, label, until, .. } = &mut self.state else { return None };
        if now >= *until {
            (*label, *until) = words(*secs, now);
        }
        Some(label)
    }
}

/// "Unread since 20:41" for an entry at `secs`, and until when that holds: the next local
/// midnight after `now`, from which it says the date too.
fn words(secs: i64, now: i64) -> (String, i64) {
    (label(crate::local_clock::at(secs), crate::local_clock::at(now)), next_day(now, crate::local_clock::at))
}

/// The first second after `now` that is on another local date, by the zone's own rules (a day of
/// daylight saving's change has 23 or 25 hours): the date changes once within 26 hours, so it is
/// found by halving.
fn next_day(now: i64, local: impl Fn(i64) -> Civil) -> i64 {
    let date = |t| {
        let c = local(t);
        (c.year, c.month, c.day)
    };
    let today = date(now);
    let (mut lo, mut hi) = (now, now + 26 * 3600);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if date(mid) == today {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hi
}

/// "Unread since 20:41", in the time format of the messages' own times (the date too when it is
/// not today).
fn label(at: Civil, today: Civil) -> String {
    format!("Unread since {}", super::paint::message_time(at, today))
}

/// Where the words go across `body`: their left edge and width, centred.
fn span(p: &mut Painter, body: Rect, label: &str) -> (f32, f32) {
    let room = (body.w - 12.0).max(0.0);
    let text = (p.measure(Face::Ui, 12.0, label) + 2.0).min(room);
    (body.cx() - text / 2.0, text)
}

/// The line across the conversation with its words in the middle, as the handover's line is
/// drawn: hairlines in the line colour, the words muted.
fn paint(p: &mut Painter, pal: &Palette, body: Rect, y: f32, label: &str) {
    let cy = y + UNREAD_H / 2.0;
    let (x, text) = span(p, body, label);
    super::handover::rule(p, pal, body, cy, x, text);
    p.text(Face::Ui, 12.0, x, cy, label, pal.muted, text);
}

impl super::Ui {
    /// The tab stops showing (`AppState::note_shown_tab`).
    pub(in crate::view) fn tab_left(&mut self, now: i64) {
        let following = self.follow.active() && self.page == super::Page::Conversation;
        if self.unread.leave(self.chat, following, now) {
            self.relayout = true;
        }
    }

    /// The tab shows again; `before` is where its conversation ends now (left out). The rows are
    /// laid out again only when some of what arrived is already there.
    pub(in crate::view) fn tab_shown(&mut self, m: &Model, before: Option<ItemId>) {
        if self.unread.arrive(m, before) {
            self.relayout = true;
        }
    }

    /// The conversation's entries were numbered again (an OpenCode chat read afresh).
    pub(in crate::view) fn forget_unread(&mut self) {
        if self.unread.forget() {
            self.relayout = true;
        }
    }

    /// Whether the conversation is read in, in the host's words (an OpenCode chat's history).
    pub(in crate::view) fn set_unread_ready(&mut self, ready: bool) {
        // Read in again: the next layout notes what the view shows now, changed or not.
        if ready && self.unread.ready == Some(false) {
            self.relayout = true;
        }
        self.unread.ready = Some(ready);
    }

    pub(super) fn cancel_unread_scroll(&mut self) {
        self.unread.cancel_scroll();
    }

    /// Before a layout of the rows: where the line goes.
    pub(super) fn unread_marker(&mut self, m: &Model) -> Marker {
        let shown = self.chat && self.page == super::Page::Conversation;
        Marker::new(self.unread.place(m, shown))
    }

    /// After a layout of the rows: where the line went, and what the conversation showed.
    pub(super) fn unread_laid_out(&mut self, marker: &Marker, m: &Model) {
        let now = self.unread.clock();
        self.unread.placed(marker.place, marker.at, m, now);
        if self.page == super::Page::Conversation {
            self.unread.drawn(m);
        }
    }

    /// Where to scroll to open at the line (`Unread::take_scroll`).
    pub(super) fn unread_scroll(&mut self, m: &Model) -> Option<f32> {
        self.unread.take_scroll(self.max, m)
    }

    pub(super) fn paint_unread(&mut self, p: &mut Painter, pal: &Palette) {
        let Some(top) = self.unread.top() else { return };
        let body = self.shown_body();
        let y = body.y + top - self.offset;
        if y + UNREAD_H <= body.y || y >= body.bottom() {
            return;
        }
        let now = self.unread.clock()();
        let Some(label) = self.unread.label(now) else { return };
        let clip = p.clip(body);
        paint(p, pal, body, y, label);
        p.restore(clip);
    }

    #[cfg(test)]
    pub(in crate::view) fn unread_label(&self) -> Option<&str> {
        match &self.unread.state {
            State::Placed { label, top: Some(_), .. } => Some(label),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(in crate::view) fn unread_top(&self) -> Option<f32> {
        self.unread.top()
    }
}

#[cfg(test)]
#[path = "unread/tests.rs"]
mod tests;
