//! The "Unread since 20:41" line (owner, 2026-12-17; docs/DESIGN.md, "Unread since"): a chat tab
//! that got new entries while another tab was shown marks the first of them with a divider when
//! the owner comes back, until the tab is left again.
//!
//! Everything is decided on a tab switch and at the layouts the conversation makes anyway (they
//! run when the rows change, not per frame): leaving notes the newest entry and whether the view
//! followed the end; coming back names the range of what arrived meanwhile; the first layout that
//! holds a row of that range puts the line above it, once, and keeps it on that row.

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

/// The conversation as the tab left it.
#[derive(Clone, Debug, PartialEq)]
struct Left {
    generation: u64,
    agent: Option<String>,
    /// The newest entry there was: anything after it is new.
    newest: Option<ItemId>,
    /// The view followed the end: coming back opens at the line.
    following: bool,
    /// When the tab was left (Unix seconds): the line's time when the entry has none.
    at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum State {
    #[default]
    Off,
    /// Shown again: the first row after `after` and before `before` that is not a prompt gets
    /// the line. A tab whose conversation reads its new entries only once it shows (a Claude
    /// tab's transcript) gets them a poll later; until then nothing is placed.
    Pending { generation: u64, agent: Option<String>, after: Option<ItemId>, before: ItemId, scroll: bool, at: i64 },
    /// Above this row until the tab is left, or dropped when the row is gone.
    Placed { generation: u64, agent: Option<String>, row: ItemId, label: String, top: Option<f32> },
}

/// Where the rows builder puts the line ([`super::rows::Rows`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Place {
    #[default]
    Off,
    /// The first row (not a prompt) whose entry is in the range, both ends left out.
    Range { after: Option<ItemId>, before: ItemId },
    /// The row it was placed above before.
    Row(ItemId),
}

impl Place {
    /// Whether the line goes above `row`: called once per row while it has not been placed.
    pub(super) fn here(self, row: &Row) -> bool {
        if row.style == Style::Prompt {
            return false;
        }
        let (Id::Message(id) | Id::Tool(id) | Id::Group(id)) = row.id else { return false };
        match self {
            Place::Off => false,
            Place::Range { after, before } => after.is_none_or(|after| id > after) && id < before,
            Place::Row(row) => row == id,
        }
    }
}

#[derive(Default)]
pub(super) struct Unread {
    left: Option<Left>,
    state: State,
    /// The tab opened following the end and the line was just placed: open at it.
    scroll: bool,
}

impl Unread {
    /// The tab stops showing: what it holds now is what was seen, and the line goes. True when
    /// a line was drawn (the rows lose its room).
    pub(super) fn leave(&mut self, m: &Model, following: bool, now: i64) -> bool {
        self.left = Some(Left {
            generation: m.generation,
            agent: m.agent.clone(),
            newest: m.items.keys().next_back().copied(),
            following,
            at: now,
        });
        self.scroll = false;
        matches!(std::mem::take(&mut self.state), State::Placed { .. })
    }

    /// The tab shows again; `before` is where the conversation ended at this moment (left out):
    /// what lies between the tab's leaving and it arrived while away. Nothing for a tab never
    /// left since it opened, nor when the conversation was read afresh meanwhile (its entries
    /// may have been numbered again).
    pub(super) fn arrive(&mut self, m: &Model, before: Option<ItemId>) {
        self.scroll = false;
        self.state = State::Off;
        let Some(left) = self.left.take() else { return };
        let Some(before) = before else { return };
        if left.generation != m.generation || left.agent != m.agent || left.newest.is_some_and(|n| n >= before) {
            return;
        }
        self.state = State::Pending {
            generation: left.generation,
            agent: left.agent,
            after: left.newest,
            before,
            scroll: left.following,
            at: left.at,
        };
    }

    /// Forgets what was seen and any line: the entries were numbered again.
    pub(super) fn forget(&mut self) -> bool {
        self.left = None;
        self.scroll = false;
        !matches!(std::mem::take(&mut self.state), State::Off)
    }

    /// Where the next layout of the conversation puts the line. Off (and dropped) once the
    /// conversation is another one: read afresh, or a subagent's.
    pub(super) fn place(&mut self, m: &Model, shown: bool) -> Place {
        let same = |generation: &u64, agent: &Option<String>| *generation == m.generation && *agent == m.agent;
        match &self.state {
            State::Off => Place::Off,
            State::Pending { generation, agent, .. } | State::Placed { generation, agent, .. }
                if !same(generation, agent) =>
            {
                self.state = State::Off;
                Place::Off
            }
            _ if !shown => Place::Off,
            State::Pending { after, before, .. } => Place::Range { after: *after, before: *before },
            State::Placed { row, .. } => Place::Row(*row),
        }
    }

    /// What the layout did with `place`: the row the line went above and its top, if any. A
    /// line not placed again lost its row (a rewind took it, or its run was folded): it goes,
    /// rather than move to another row.
    pub(super) fn placed(&mut self, place: Place, at: Option<(ItemId, f32)>, m: &Model, today: impl FnOnce() -> Civil) {
        match (&mut self.state, at) {
            (State::Pending { generation, agent, scroll, at: left_at, .. }, Some((row, top))) => {
                let secs = m.items.get(&row).and_then(|i| i.timestamp.as_deref()).and_then(timestamp_ms);
                let secs = secs.map_or(*left_at, |ms| ms.div_euclid(1000));
                self.scroll = *scroll;
                self.state = State::Placed {
                    generation: *generation,
                    agent: agent.take(),
                    row,
                    label: label(crate::local_clock::at(secs), today()),
                    top: Some(top),
                };
            }
            (State::Placed { top, .. }, Some((_, at))) => *top = Some(at),
            (State::Placed { .. }, None) if place != Place::Off => self.state = State::Off,
            (State::Placed { top, .. }, None) => *top = None,
            _ => {}
        }
    }

    /// The line's top in the rows, while it is laid out.
    pub(super) fn top(&self) -> Option<f32> {
        match &self.state {
            State::Placed { top, .. } => *top,
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn label(&self) -> Option<&str> {
        match &self.state {
            State::Placed { label, top: Some(_), .. } => Some(label),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn pending(&self) -> bool {
        matches!(self.state, State::Pending { .. })
    }

    /// Where to scroll so the line is in view near the top, once, right after it was placed in
    /// a tab that had followed the end. `None` when the end already shows it.
    pub(super) fn take_scroll(&mut self, max: f32) -> Option<f32> {
        if !std::mem::take(&mut self.scroll) {
            return None;
        }
        let target = (self.top()? - ABOVE).max(0.0);
        (target < max).then_some(target)
    }
}

/// "Unread since 20:41", in the time format of the messages' own times (the date too when it is
/// not today).
fn label(at: Civil, today: Civil) -> String {
    format!("Unread since {}", super::paint::message_time(at, today))
}

/// The line across the conversation with its words in the middle, as the handover's line is
/// drawn: hairlines in the line colour, the words muted.
pub(super) fn paint(p: &mut Painter, pal: &Palette, body: Rect, y: f32, label: &str) {
    let cy = y + UNREAD_H / 2.0;
    let room = (body.w - 12.0).max(0.0);
    let text = (p.measure(Face::Ui, 12.0, label) + 2.0).min(room);
    let x = body.cx() - text / 2.0;
    super::handover::rule(p, pal, body, cy, x, text);
    p.text(Face::Ui, 12.0, x, cy, label, pal.muted, text);
}

impl super::Ui {
    /// The tab stops showing (`AppState::note_shown_tab`).
    pub(in crate::view) fn tab_left(&mut self, m: &Model, now: i64) {
        let following = self.follow.active() && self.page == super::Page::Conversation;
        if self.unread.leave(m, following, now) {
            self.cache = None;
        }
    }

    /// The tab shows again; `before` is where its conversation ends now (left out).
    pub(in crate::view) fn tab_shown(&mut self, m: &Model, before: Option<ItemId>) {
        self.unread.arrive(m, before);
        self.cache = None;
    }

    /// The conversation's entries were numbered again (an OpenCode chat read afresh).
    pub(in crate::view) fn forget_unread(&mut self) {
        if self.unread.forget() {
            self.cache = None;
        }
    }

    pub(super) fn paint_unread(&self, p: &mut Painter, pal: &Palette) {
        let (Some(top), State::Placed { label, .. }) = (self.unread.top(), &self.unread.state) else { return };
        let body = self.shown_body();
        let y = body.y + top - self.offset;
        if y + UNREAD_H <= body.y || y >= body.bottom() {
            return;
        }
        let clip = p.clip(body);
        paint(p, pal, body, y, label);
        p.restore(clip);
    }

    #[cfg(test)]
    pub(in crate::view) fn unread_label(&self) -> Option<&str> {
        self.unread.label()
    }

    #[cfg(test)]
    pub(in crate::view) fn unread_top(&self) -> Option<f32> {
        self.unread.top()
    }
}

#[cfg(test)]
#[path = "unread/tests.rs"]
mod tests;
