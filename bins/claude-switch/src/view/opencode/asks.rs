//! Permission and question cards above the OpenCode message box.
//!
//! Styled to match Claude's Chat cards (`view::chat::question::cards`), showing the oldest
//! pending request with `"1 of N"` when more wait and a subagent badge when a subagent asks.
//!
//! # Public interface
//!
//! ```ignore
//! pub enum AskEvent {
//!     Command(Command),
//!     Terminal,
//!     Redraw,
//! }
//!
//! impl Default for Asks
//! impl Asks {
//!     pub fn set(&mut self, asks: &[Ask]);
//!     pub fn height(&self, width: f32, p: &mut Painter) -> f32;
//!     pub fn draw(&mut self, p: &mut Painter, area: Rect, pal: &Palette);
//!     pub fn key(&mut self, k: &KeyPress, now: Instant) -> Option<AskEvent>;
//!     pub fn text(&mut self, text: &str, now: Instant) -> Option<AskEvent>;
//!     pub fn preedit(&mut self, preedit: Option<Preedit>) -> Option<AskEvent>;
//!     pub fn pointer_move(&mut self, x: f32, y: f32, now: Instant) -> Option<AskEvent>;
//!     pub fn pointer_press(&mut self, x: f32, y: f32, button: Button, mods: Mods, now: Instant) -> Option<AskEvent>;
//!     pub fn pointer_release(&mut self, x: f32, y: f32, button: Button, now: Instant) -> Option<AskEvent>;
//!     pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> Option<AskEvent>;
//!     pub fn lost(&mut self) -> Option<AskEvent>;
//!     pub fn deadline(&self) -> Option<Instant>;
//!     // Additional helpers for timers, cursor shape and IME candidate placement:
//!     pub fn tick(&mut self, now: Instant) -> Option<AskEvent>;
//!     pub fn cursor_at(&self, x: f32, y: f32) -> Option<Cursor>;
//!     pub fn ime_rect(&self) -> Option<Rect>;
//!     pub fn is_empty(&self) -> bool;
//! }
//! ```

#![allow(dead_code)]

mod draw;
mod layout;
#[cfg(test)]
mod shots;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::{Button, KeyPress};
use mdshared_ui::keys::{self, KeyName, Mods};
use mdshared_ui::textfield::{EditLabels, FieldArea, FieldInput, FieldOutcome, Preedit, TextField};
use mdshared_ui::theme::Palette;
use serde_json::Value;

use crate::fieldmouse::with_gfx;
use crate::opencode_chat::types::{Ask, Command, Decision, Field, FieldKind, FormAsk};

/// How long a newly appeared or moved card ignores clicks and keys, matching Claude's cards.
const ARM_DELAY: Duration = Duration::from_millis(500);
/// How long buttons stay disabled after an answer before coming back if the ask never left.
const PENDING_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq)]
pub enum AskEvent {
    Command(Command),
    Terminal,
    Redraw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Close,
    ToggleExpand,
    AllowOnce,
    AlwaysAllow,
    Reject,
    FieldOption(usize, usize),
    FieldText(usize),
    FieldYesNo(usize, bool),
    SendAnswer,
    OpenTerminal,
    Dismiss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusTarget {
    ToggleExpand,
    AllowOnce,
    AlwaysAllow,
    Reject,
    FieldOption(usize, usize),
    FieldText(usize),
    FieldYesNo(usize, bool),
    Dismiss,
    SendAnswer,
    OpenTerminal,
}

pub(super) struct TextEntry {
    pub(super) field: TextField,
    pub(super) input: FieldInput,
    pub(super) area: Option<FieldArea>,
    pub(super) caret: Option<Rect>,
}

impl TextEntry {
    fn new() -> Self {
        let mut field = TextField::new();
        field.set_undo(true);
        let input = FieldInput::new().undo_rows(true).labels(EditLabels::ENGLISH);
        Self { field, input, area: None, caret: None }
    }
}

pub(super) enum FieldDraft {
    Text(TextEntry),
    One { selected: Option<usize>, custom: Option<TextEntry> },
    Many { checked: Vec<bool>, custom: Option<TextEntry> },
    YesNo(Option<bool>),
}

impl FieldDraft {
    fn for_field(field: &Field) -> Self {
        match &field.kind {
            FieldKind::Text => Self::Text(TextEntry::new()),
            FieldKind::One { custom, .. } => Self::One { selected: None, custom: custom.then(TextEntry::new) },
            FieldKind::Many { options, custom } => {
                Self::Many { checked: vec![false; options.len()], custom: custom.then(TextEntry::new) }
            }
            FieldKind::YesNo => Self::YesNo(None),
        }
    }

    fn matches_field(&self, field: &Field) -> bool {
        match (self, &field.kind) {
            (Self::Text(_), FieldKind::Text) => true,
            (Self::One { selected, custom }, FieldKind::One { options, custom: want_custom }) => {
                custom.is_some() == *want_custom && selected.is_none_or(|i| i < options.len())
            }
            (Self::Many { checked, custom }, FieldKind::Many { options, custom: want_custom }) => {
                custom.is_some() == *want_custom && checked.len() == options.len()
            }
            (Self::YesNo(_), FieldKind::YesNo) => true,
            _ => false,
        }
    }

    pub(super) fn text_entry(&self) -> Option<&TextEntry> {
        match self {
            Self::Text(e) => Some(e),
            Self::One { custom, .. } | Self::Many { custom, .. } => custom.as_ref(),
            Self::YesNo(_) => None,
        }
    }

    pub(super) fn text_entry_mut(&mut self) -> Option<&mut TextEntry> {
        match self {
            Self::Text(e) => Some(e),
            Self::One { custom, .. } | Self::Many { custom, .. } => custom.as_mut(),
            Self::YesNo(_) => None,
        }
    }
}

pub(super) struct FormDraft {
    pub(super) fields: Vec<FieldDraft>,
    pub(super) missing: Vec<bool>,
}

impl FormDraft {
    fn for_fields(fields: &[Field]) -> Self {
        Self { fields: fields.iter().map(FieldDraft::for_field).collect(), missing: vec![false; fields.len()] }
    }

    fn sync(&mut self, fields: &[Field]) {
        if self.fields.len() == fields.len()
            && self.fields.iter().zip(fields).all(|(draft, field)| draft.matches_field(field))
        {
            return;
        }
        *self = Self::for_fields(fields);
    }
}

pub(super) struct PendingReply {
    pub(super) id: String,
    pub(super) until: Instant,
}

#[derive(Default)]
pub(super) struct PaintedLayout {
    pub(super) area: Rect,
    pub(super) scale: f32,
    pub(super) body_rect: Rect,
    pub(super) well_rect: Option<Rect>,
    pub(super) card_over: f32,
    pub(super) well_over: f32,
    pub(super) hits: Vec<(Rect, Hit)>,
    pub(super) focus_spans: Vec<(FocusTarget, f32, f32)>,
    pub(super) ime_rect: Option<Rect>,
}

#[derive(Default)]
pub struct Asks {
    pub(super) asks: Vec<Ask>,
    pub(super) drafts: HashMap<String, FormDraft>,
    card_gen: u64,
    painted_gen: Option<u64>,
    last_area: Option<Rect>,
    armed_at: Option<Instant>,
    pub(super) pending: Option<PendingReply>,
    pub(super) focus: Option<FocusTarget>,
    pub(super) hover: Option<Hit>,
    pressed: Option<(u64, Hit)>,
    pub(super) card_scroll: f32,
    pub(super) well_scroll: f32,
    pub(super) well_expanded: bool,
    pub(super) notice: Option<(String, bool)>,
    pub(super) painted: PaintedLayout,
    #[cfg(test)]
    test_clock: Option<Instant>,
}

impl Asks {
    /// Updates the queue of pending asks (oldest first). Preserves typed text and ticks
    /// for requests that remain in the list; resets input state when the front ask changes.
    pub fn set(&mut self, asks: &[Ask]) {
        let prev_front = self.asks.first().map(|a| a.id().to_owned());
        let next_front = asks.first().map(|a| a.id().to_owned());

        self.asks = asks.to_vec();

        // Keep drafts for requests still in the list; drop gone ones.
        self.drafts.retain(|id, _| self.asks.iter().any(|a| a.id() == id));
        for ask in &self.asks {
            if let Ask::Form(FormAsk { id, fields: Some(fields), .. }) = ask {
                self.drafts
                    .entry(id.clone())
                    .and_modify(|d| d.sync(fields))
                    .or_insert_with(|| FormDraft::for_fields(fields));
            }
        }

        // Clear pending lock as soon as the answered request leaves the list.
        if let Some(pending) = &self.pending
            && !self.asks.iter().any(|a| a.id() == pending.id)
        {
            self.pending = None;
        }

        if prev_front != next_front {
            self.card_gen = self.card_gen.wrapping_add(1);
            self.cancel_all_fields();
            self.clear_all_preedits();
            self.pressed = None;
            self.hover = None;
            self.focus = None;
            self.notice = None;
            self.card_scroll = 0.0;
            self.well_scroll = 0.0;
            self.well_expanded = false;
            self.armed_at = None;
            self.last_area = None;
            if self.asks.is_empty() {
                self.painted = PaintedLayout::default();
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.asks.is_empty()
    }

    /// The card's wanted height for `width` (0 when nothing is asked).
    pub fn height(&self, width: f32, p: &mut Painter) -> f32 {
        let Some(front) = self.asks.first() else {
            return 0.0;
        };
        let status =
            layout::status_line(self.pending.as_ref(), front.id(), self.notice.as_ref().map(|(s, w)| (s.as_str(), *w)));
        let draft = self.drafts.get(front.id());
        let (_, capped) = layout::measure_card_height(front, draft, self.well_expanded, status.as_ref(), width, p);
        capped
    }

    /// Paints the oldest pending ask inside `area`, plus any open text-field edit menu on top.
    pub fn draw(&mut self, p: &mut Painter, area: Rect, pal: &Palette) {
        if self.asks.is_empty() || area.w <= 0.0 || area.h <= 0.0 {
            self.painted = PaintedLayout::default();
            return;
        }
        let now = self.clock_now();
        self.expire_timers(now);

        let new_card = self.painted_gen != Some(self.card_gen);
        let moved = self.last_area.is_some_and(|prev| area_changed(prev, area));
        if new_card || moved {
            self.armed_at = Some(now + ARM_DELAY);
            self.pressed = None;
        }
        self.painted_gen = Some(self.card_gen);
        self.last_area = Some(area);

        self.draw_inner(p, area, pal);
    }

    /// Next wake-up needed for safe-input arming, pending-reply timeout, or text-field edge scroll / menu.
    pub fn deadline(&self) -> Option<Instant> {
        let mut earliest = self.armed_at;
        if let Some(p) = &self.pending {
            earliest = min_instant(earliest, Some(p.until));
        }
        if let Some(draft) = self.front_draft() {
            for field in &draft.fields {
                if let Some(entry) = field.text_entry() {
                    earliest = min_instant(earliest, entry.input.deadline());
                }
            }
        }
        earliest
    }

    /// Advances timers due at `now` (cooldown, pending reply recovery, and field edge-scroll).
    pub fn tick(&mut self, now: Instant) -> Option<AskEvent> {
        let mut changed = self.expire_timers(now);
        if let Some(draft) = self.front_draft_mut() {
            for field in &mut draft.fields {
                if let Some(entry) = field.text_entry_mut()
                    && let Some(area) = entry.area
                {
                    let outcome = with_gfx(|gfx| entry.input.tick(&mut entry.field, gfx, area, now));
                    changed |= outcome.redraw();
                }
            }
        }
        changed.then_some(AskEvent::Redraw)
    }

    /// Cursor shape over the card: arrow while an edit menu is open, I-beam over text fields.
    pub fn cursor_at(&self, x: f32, y: f32) -> Option<Cursor> {
        if self.asks.is_empty() {
            return None;
        }
        if let Some(draft) = self.front_draft() {
            for field in &draft.fields {
                if let Some(entry) = field.text_entry() {
                    if entry.input.menu_open() {
                        return Some(Cursor::Default);
                    }
                    if let Some(area) = entry.area
                        && let Some(cursor) = entry.input.cursor_at(area, (x, y))
                    {
                        return Some(cursor);
                    }
                }
            }
        }
        None
    }

    /// Caret rectangle of the focused text field for platform IME candidate placement.
    pub fn ime_rect(&self) -> Option<Rect> {
        self.painted.ime_rect
    }

    /// Cancels held presses, field drags and open edit menus when the window loses focus/capture.
    pub fn lost(&mut self) -> Option<AskEvent> {
        let had_press = self.pressed.take().is_some();
        let had_hover = self.hover.take().is_some();
        let closed_menu = self.cancel_all_fields();
        (had_press || had_hover || closed_menu).then_some(AskEvent::Redraw)
    }

    pub fn pointer_move(&mut self, x: f32, y: f32, now: Instant) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        let timer_changed = self.expire_timers(now);

        if let Some(fi) = self.active_field_menu_or_drag() {
            let had_hover = self.hover.take().is_some();
            let outcome = self.route_field_move(fi, (x, y), now);
            return (timer_changed || had_hover || outcome.redraw()).then_some(AskEvent::Redraw);
        }

        let next_hover = if self.painted.area.contains(x, y) { self.hit_at(x, y) } else { None };
        let hover_changed = std::mem::replace(&mut self.hover, next_hover) != next_hover;
        (timer_changed || hover_changed).then_some(AskEvent::Redraw)
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, button: Button, mods: Mods, now: Instant) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        self.expire_timers(now);

        // An open field edit menu takes every press first (and dismisses on outside click).
        if let Some(fi) = self.open_menu_field() {
            self.pressed = None;
            self.hover = None;
            let outcome = self.route_field_press(fi, (x, y), button, mods, now);
            if outcome == FieldOutcome::Edited {
                self.on_field_edited(fi);
            }
            return Some(AskEvent::Redraw);
        }

        // Press outside the card: cancel any field drag/click-run and let the event pass through.
        if !self.painted.area.contains(x, y) {
            self.pressed = None;
            let mut closed = false;
            if let Some(draft) = self.front_draft_mut() {
                for field in &mut draft.fields {
                    if let Some(entry) = field.text_entry_mut() {
                        let area = entry.area.unwrap_or_else(empty_field_area);
                        let outcome = with_gfx(|gfx| match button {
                            Button::Left => entry.input.press(&mut entry.field, gfx, area, (x, y), mods, now),
                            Button::Right => entry.input.secondary_press(&mut entry.field, gfx, area, (x, y), now),
                            _ => entry.input.other_press((x, y)),
                        });
                        closed |= outcome.redraw();
                    }
                }
            }
            if matches!(self.focus, Some(FocusTarget::FieldText(_))) {
                self.clear_all_preedits();
                self.focus = None;
            }
            return closed.then_some(AskEvent::Redraw);
        }

        // Inside the card: check unseen / cooldown guard.
        if self.painted_gen != Some(self.card_gen) || self.is_cooling(now) {
            self.pressed = None;
            if button == Button::Left && self.hit_at(x, y).is_some() {
                self.notice = Some(("Just appeared — wait a moment.".into(), false));
            }
            return Some(AskEvent::Redraw);
        }

        let hit = self.hit_at(x, y);

        // While waiting for a reply, only the read-only resource expand toggle remains active.
        if self.is_pending(now) {
            self.pressed = (button == Button::Left && hit == Some(Hit::ToggleExpand))
                .then_some((self.card_gen, Hit::ToggleExpand));
            return Some(AskEvent::Redraw);
        }

        // Route pointer press to every text field so clicks in padding, drags, double/triple clicks
        // and right-click menus all go through `FieldInput`.
        if let Some(taken) = self.route_all_fields_press((x, y), button, mods, now) {
            return Some(taken);
        }

        if button == Button::Left {
            self.pressed = hit.map(|h| (self.card_gen, h));
            if matches!(self.focus, Some(FocusTarget::FieldText(_))) {
                self.clear_all_preedits();
                self.focus = None;
            }
            return Some(AskEvent::Redraw);
        }

        self.pressed = None;
        Some(AskEvent::Redraw)
    }

    pub fn pointer_release(&mut self, x: f32, y: f32, button: Button, now: Instant) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        let timer_changed = self.expire_timers(now);

        if let Some(fi) = self.active_field_menu_or_drag() {
            if button == Button::Left {
                let outcome = self.route_field_release(fi, (x, y), now);
                return (timer_changed || outcome.redraw()).then_some(AskEvent::Redraw);
            }
            return timer_changed.then_some(AskEvent::Redraw);
        }

        if button != Button::Left {
            return timer_changed.then_some(AskEvent::Redraw);
        }

        let Some((press_gen, target)) = self.pressed.take() else {
            return timer_changed.then_some(AskEvent::Redraw);
        };

        // Ignore releases from another card, before paint, or outside the pressed target.
        if press_gen != self.card_gen || self.painted_gen != Some(self.card_gen) || self.is_cooling(now) {
            return Some(AskEvent::Redraw);
        }
        if self.is_pending(now) && target != Hit::ToggleExpand {
            return Some(AskEvent::Redraw);
        }
        if self.hit_at(x, y) != Some(target) {
            return Some(AskEvent::Redraw);
        }

        self.activate_hit(target, now)
    }

    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        // Open edit menu takes the wheel first (scrolls overflowing menus and blocks card scroll).
        if let Some(fi) = self.open_menu_field() {
            if let Some(entry) = self.field_entry_mut(fi) {
                let outcome = entry.input.wheel((x, y), dy);
                return outcome.taken().then_some(AskEvent::Redraw);
            }
            return Some(AskEvent::Redraw);
        }
        if !self.painted.area.contains(x, y) {
            return None;
        }
        // Wheel sign follows winit / Event::Wheel: negative dy scrolls down (increases offset).
        let delta = if dy.abs() < 1.0 { if dy < 0.0 { layout::WHEEL_STEP } else { -layout::WHEEL_STEP } } else { -dy };

        // Scroll the resource well first when the pointer is over it and it can move in that direction.
        if let Some(well) = self.painted.well_rect
            && well.contains(x, y)
            && self.painted.well_over > 0.5
        {
            let next = (self.well_scroll + delta).clamp(0.0, self.painted.well_over);
            if (next - self.well_scroll).abs() > 0.25 {
                self.well_scroll = next;
                return Some(AskEvent::Redraw);
            }
        }

        if self.painted.card_over > 0.5 {
            let next = (self.card_scroll + delta).clamp(0.0, self.painted.card_over);
            if (next - self.card_scroll).abs() > 0.25 {
                self.card_scroll = next;
                return Some(AskEvent::Redraw);
            }
        }

        None
    }

    pub fn key(&mut self, k: &KeyPress, now: Instant) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        self.expire_timers(now);

        // Open edit menu takes every key first (Escape closes it without dismissing the card).
        if let Some(fi) = self.open_menu_field() {
            if let Some(name) = &k.name {
                let outcome = self.route_field_key(fi, name, k.mods, k.text.as_deref());
                if outcome == FieldOutcome::Edited {
                    self.on_field_edited(fi);
                }
            }
            return Some(AskEvent::Redraw);
        }

        // Unseen card or cooldown: block actions and typing until armed.
        if self.painted_gen != Some(self.card_gen) || self.is_cooling(now) {
            if matches!(k.name, Some(KeyName::Enter | KeyName::Space | KeyName::Escape)) && !k.repeat {
                self.notice = Some(("Just appeared — wait a moment.".into(), false));
                return Some(AskEvent::Redraw);
            }
            return None;
        }

        // Pending reply: disable all action keys.
        if self.is_pending(now) {
            return None;
        }

        // Focused text field gets editing keys, shortcuts, Shift+F10 and printable text first.
        if let Some(FocusTarget::FieldText(fi)) = self.focus {
            if let Some(name) = &k.name {
                let outcome = self.route_field_key(fi, name, k.mods, k.text.as_deref());
                if outcome.taken() {
                    if self.open_menu_field().is_some() {
                        self.hover = None;
                        self.clear_all_preedits();
                    }
                    if outcome == FieldOutcome::Edited {
                        self.on_field_edited(fi);
                    }
                    return Some(AskEvent::Redraw);
                }
            } else if let Some(text) = k.text.as_deref()
                && !text.is_empty()
                && keys::types_text(k.mods)
                && !text.chars().any(char::is_control)
                && let Some(entry) = self.field_entry_mut(fi)
                && entry.field.commit_ime(text)
            {
                if entry.input.is_dragging() {
                    entry.input.cancel();
                }
                self.on_field_edited(fi);
                return Some(AskEvent::Redraw);
            }
        }

        let Some(name) = &k.name else {
            return None;
        };

        match name {
            KeyName::Escape if k.mods.none() => {
                if k.repeat {
                    return Some(AskEvent::Redraw);
                }
                self.activate_hit(Hit::Close, now)
            }
            KeyName::Tab if !k.mods.ctrl && !k.mods.alt => {
                self.step_focus(!k.mods.shift);
                Some(AskEvent::Redraw)
            }
            KeyName::Down if k.mods.none() => {
                self.step_focus(true);
                Some(AskEvent::Redraw)
            }
            KeyName::Up if k.mods.none() => {
                self.step_focus(false);
                Some(AskEvent::Redraw)
            }
            KeyName::Left | KeyName::Right
                if k.mods.none() && !matches!(self.focus, Some(FocusTarget::FieldText(_))) =>
            {
                self.step_focus(*name == KeyName::Right);
                Some(AskEvent::Redraw)
            }
            KeyName::PageDown | KeyName::PageUp if k.mods.none() => {
                let sign = if *name == KeyName::PageDown { 1.0 } else { -1.0 };
                let step = sign * (layout::WELL_COLLAPSED_H * 0.8);
                if self.painted.well_over > 0.5 {
                    let next = (self.well_scroll + step).clamp(0.0, self.painted.well_over);
                    if (next - self.well_scroll).abs() > 0.25 {
                        self.well_scroll = next;
                        return Some(AskEvent::Redraw);
                    }
                }
                if self.painted.card_over > 0.5 {
                    let next = (self.card_scroll + step).clamp(0.0, self.painted.card_over);
                    if (next - self.card_scroll).abs() > 0.25 {
                        self.card_scroll = next;
                        return Some(AskEvent::Redraw);
                    }
                }
                None
            }
            KeyName::Space if k.mods.none() && !matches!(self.focus, Some(FocusTarget::FieldText(_))) => {
                if k.repeat {
                    return Some(AskEvent::Redraw);
                }
                let focus = self.focus?;
                self.activate_focus(focus, now)
            }
            KeyName::Enter if k.mods.ctrl && !k.mods.alt && !k.repeat => {
                // Ctrl+Enter submits a form (never approves a permission).
                if matches!(self.asks.first(), Some(Ask::Form(FormAsk { fields: Some(_), .. }))) {
                    self.activate_hit(Hit::SendAnswer, now)
                } else {
                    None
                }
            }
            KeyName::Enter if k.mods.none() => {
                if k.repeat {
                    return Some(AskEvent::Redraw);
                }
                match self.asks.first()? {
                    Ask::Permission(_) => {
                        // Enter never approves a permission unless the user explicitly focused a button.
                        if let Some(focus) = self.focus {
                            self.activate_focus(focus, now)
                        } else {
                            self.notice = Some(("Use Tab or arrow keys to choose an action.".into(), false));
                            Some(AskEvent::Redraw)
                        }
                    }
                    Ask::Form(form) => match self.focus {
                        Some(FocusTarget::FieldText(_)) => {
                            let single = form.fields.as_ref().is_some_and(|f| f.len() == 1);
                            if single {
                                self.activate_hit(Hit::SendAnswer, now)
                            } else {
                                self.step_focus(true);
                                Some(AskEvent::Redraw)
                            }
                        }
                        Some(focus) => self.activate_focus(focus, now),
                        None => None,
                    },
                }
            }
            _ => None,
        }
    }

    /// Committed text from an input method (`Event::Text`).
    pub fn text(&mut self, text: &str, now: Instant) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        self.expire_timers(now);
        if self.open_menu_field().is_some() {
            return Some(AskEvent::Redraw);
        }
        if self.painted_gen != Some(self.card_gen) || self.is_cooling(now) || self.is_pending(now) {
            return None;
        }
        let Some(FocusTarget::FieldText(fi)) = self.focus else {
            return None;
        };
        let entry = self.field_entry_mut(fi)?;
        let had_preedit = entry.field.preedit().is_some();
        let inserted = entry.field.commit_ime(text);
        if inserted {
            if entry.input.is_dragging() {
                entry.input.cancel();
            }
            self.on_field_edited(fi);
            Some(AskEvent::Redraw)
        } else {
            had_preedit.then_some(AskEvent::Redraw)
        }
    }

    /// Input-method preedit composition (`Event::Preedit`).
    pub fn preedit(&mut self, preedit: Option<Preedit>) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        if self.open_menu_field().is_some() {
            return self.clear_all_preedits().then_some(AskEvent::Redraw);
        }
        let Some(FocusTarget::FieldText(fi)) = self.focus else {
            return self.clear_all_preedits().then_some(AskEvent::Redraw);
        };
        let entry = self.field_entry_mut(fi)?;
        let outcome = entry.input.preedit(&mut entry.field, preedit);
        outcome.redraw().then_some(AskEvent::Redraw)
    }

    // ---- internal helpers --------------------------------------------------------------------

    fn clock_now(&self) -> Instant {
        #[cfg(test)]
        if let Some(t) = self.test_clock {
            return t;
        }
        Instant::now()
    }

    fn front_id(&self) -> Option<&str> {
        self.asks.first().map(Ask::id)
    }

    fn front_draft(&self) -> Option<&FormDraft> {
        let id = self.front_id()?;
        self.drafts.get(id)
    }

    fn front_draft_mut(&mut self) -> Option<&mut FormDraft> {
        let id = self.front_id()?.to_owned();
        self.drafts.get_mut(&id)
    }

    fn field_entry_mut(&mut self, fi: usize) -> Option<&mut TextEntry> {
        self.front_draft_mut()?.fields.get_mut(fi)?.text_entry_mut()
    }

    fn is_cooling(&self, now: Instant) -> bool {
        self.armed_at.is_some_and(|at| now < at)
    }

    fn is_pending(&self, now: Instant) -> bool {
        let Some(id) = self.front_id() else { return false };
        self.pending.as_ref().is_some_and(|p| p.id == id && now < p.until)
    }

    pub(super) fn is_disabled_for_paint(&self, ask_id: &str) -> bool {
        self.pending.as_ref().is_some_and(|p| p.id == ask_id)
    }

    fn expire_timers(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.armed_at.is_some_and(|at| now >= at) {
            self.armed_at = None;
            if self.notice.as_ref().is_some_and(|(s, _)| s.starts_with("Just appeared")) {
                self.notice = None;
            }
            changed = true;
        }
        if self.pending.as_ref().is_some_and(|p| now >= p.until) {
            self.pending = None;
            self.notice = Some(("No confirmation yet — you can try again.".into(), false));
            changed = true;
        }
        changed
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.painted.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    fn open_menu_field(&self) -> Option<usize> {
        let draft = self.front_draft()?;
        draft
            .fields
            .iter()
            .enumerate()
            .find_map(|(i, f)| f.text_entry().is_some_and(|e| e.input.menu_open()).then_some(i))
    }

    fn active_field_menu_or_drag(&self) -> Option<usize> {
        let draft = self.front_draft()?;
        draft.fields.iter().enumerate().find_map(|(i, f)| {
            f.text_entry().is_some_and(|e| e.input.menu_open() || e.input.is_dragging()).then_some(i)
        })
    }

    fn cancel_all_fields(&mut self) -> bool {
        let mut closed = false;
        for draft in self.drafts.values_mut() {
            for field in &mut draft.fields {
                if let Some(entry) = field.text_entry_mut() {
                    closed |= entry.input.cancel();
                }
            }
        }
        closed
    }

    fn clear_all_preedits(&mut self) -> bool {
        let mut changed = false;
        for draft in self.drafts.values_mut() {
            for field in &mut draft.fields {
                if let Some(entry) = field.text_entry_mut() {
                    changed |= entry.field.set_preedit(None);
                }
            }
        }
        changed
    }

    fn route_field_press(
        &mut self,
        fi: usize,
        at: (f32, f32),
        button: Button,
        mods: Mods,
        now: Instant,
    ) -> FieldOutcome {
        let Some(entry) = self.field_entry_mut(fi) else {
            return FieldOutcome::Unused;
        };
        let area = entry.area.unwrap_or_else(empty_field_area);
        with_gfx(|gfx| match button {
            Button::Left => entry.input.press(&mut entry.field, gfx, area, at, mods, now),
            Button::Right => entry.input.secondary_press(&mut entry.field, gfx, area, at, now),
            _ => entry.input.other_press(at),
        })
    }

    fn route_field_move(&mut self, fi: usize, at: (f32, f32), now: Instant) -> FieldOutcome {
        let Some(entry) = self.field_entry_mut(fi) else {
            return FieldOutcome::Unused;
        };
        let area = entry.area.unwrap_or_else(empty_field_area);
        with_gfx(|gfx| entry.input.pointer_move(&mut entry.field, gfx, area, at, now))
    }

    fn route_field_release(&mut self, fi: usize, at: (f32, f32), now: Instant) -> FieldOutcome {
        let Some(entry) = self.field_entry_mut(fi) else {
            return FieldOutcome::Unused;
        };
        let area = entry.area.unwrap_or_else(empty_field_area);
        with_gfx(|gfx| entry.input.release(&mut entry.field, gfx, area, at, now))
    }

    fn route_field_key(&mut self, fi: usize, name: &KeyName, mods: Mods, typed: Option<&str>) -> FieldOutcome {
        let Some(entry) = self.field_entry_mut(fi) else {
            return FieldOutcome::Unused;
        };
        let area = entry.area.unwrap_or_else(empty_field_area);
        with_gfx(|gfx| entry.input.key(&mut entry.field, gfx, area, name, mods, typed))
    }

    fn route_all_fields_press(&mut self, at: (f32, f32), button: Button, mods: Mods, now: Instant) -> Option<AskEvent> {
        let count = self.front_draft().map_or(0, |d| d.fields.len());
        let mut taken_by: Option<(usize, FieldOutcome)> = None;
        for fi in 0..count {
            let has_text = self.front_draft().and_then(|d| d.fields.get(fi)).is_some_and(|f| f.text_entry().is_some());
            if !has_text {
                continue;
            }
            let outcome = self.route_field_press(fi, at, button, mods, now);
            if outcome.taken() && taken_by.is_none() {
                taken_by = Some((fi, outcome));
            }
        }
        let (fi, outcome) = taken_by?;
        self.pressed = None;
        if self.focus != Some(FocusTarget::FieldText(fi)) {
            self.clear_all_preedits();
            self.focus = Some(FocusTarget::FieldText(fi));
        }
        if self.open_menu_field().is_some() {
            self.hover = None;
            self.clear_all_preedits();
        }
        if outcome == FieldOutcome::Edited || outcome == FieldOutcome::Focus {
            self.on_field_edited(fi);
        }
        Some(AskEvent::Redraw)
    }

    fn on_field_edited(&mut self, fi: usize) {
        self.notice = None;
        let Some(draft) = self.front_draft_mut() else { return };
        if let Some(m) = draft.missing.get_mut(fi) {
            *m = false;
        }
        // Typing in a single-choice custom box makes custom text the active answer.
        if let Some(FieldDraft::One { selected, custom: Some(entry) }) = draft.fields.get_mut(fi)
            && !entry.field.text().trim().is_empty()
        {
            *selected = None;
        }
    }

    fn focus_stops(&self) -> Vec<FocusTarget> {
        let Some(front) = self.asks.first() else {
            return Vec::new();
        };
        let mut stops = Vec::new();
        match front {
            Ask::Permission(perm) => {
                if self.painted.hits.iter().any(|(_, h)| *h == Hit::ToggleExpand) {
                    stops.push(FocusTarget::ToggleExpand);
                }
                stops.push(FocusTarget::AllowOnce);
                if !perm.save.is_empty() {
                    stops.push(FocusTarget::AlwaysAllow);
                }
                stops.push(FocusTarget::Reject);
            }
            Ask::Form(form) => match &form.fields {
                None => {
                    stops.push(FocusTarget::Dismiss);
                    stops.push(FocusTarget::OpenTerminal);
                }
                Some(fields) => {
                    for (fi, field) in fields.iter().enumerate() {
                        match &field.kind {
                            FieldKind::Text => stops.push(FocusTarget::FieldText(fi)),
                            FieldKind::One { options, custom } | FieldKind::Many { options, custom } => {
                                for oi in 0..options.len() {
                                    stops.push(FocusTarget::FieldOption(fi, oi));
                                }
                                if *custom {
                                    stops.push(FocusTarget::FieldText(fi));
                                }
                            }
                            FieldKind::YesNo => {
                                stops.push(FocusTarget::FieldYesNo(fi, true));
                                stops.push(FocusTarget::FieldYesNo(fi, false));
                            }
                        }
                    }
                    stops.push(FocusTarget::Dismiss);
                    stops.push(FocusTarget::SendAnswer);
                }
            },
        }
        stops
    }

    fn step_focus(&mut self, forward: bool) {
        let stops = self.focus_stops();
        if stops.is_empty() {
            self.focus = None;
            return;
        }
        let prev = self.focus;
        let next = match prev.and_then(|f| stops.iter().position(|&s| s == f)) {
            Some(i) if forward => stops[(i + 1) % stops.len()],
            Some(i) => stops[(i + stops.len() - 1) % stops.len()],
            None if forward => stops[0],
            None => stops[stops.len() - 1],
        };
        if prev != Some(next) {
            self.clear_all_preedits();
        }
        self.focus = Some(next);
        self.notice = None;
        self.scroll_focus_into_view(next);
    }

    fn scroll_focus_into_view(&mut self, target: FocusTarget) {
        if self.painted.card_over <= 0.5 || self.painted.body_rect.h <= 0.0 {
            return;
        }
        let Some(&(_, top, bottom)) = self.painted.focus_spans.iter().find(|(t, _, _)| *t == target) else {
            return;
        };
        let view_h = self.painted.body_rect.h;
        if top < self.card_scroll {
            self.card_scroll = top.clamp(0.0, self.painted.card_over);
        } else if bottom > self.card_scroll + view_h {
            self.card_scroll = (bottom - view_h).clamp(0.0, self.painted.card_over);
        }
    }

    fn activate_focus(&mut self, target: FocusTarget, now: Instant) -> Option<AskEvent> {
        let hit = match target {
            FocusTarget::ToggleExpand => Hit::ToggleExpand,
            FocusTarget::AllowOnce => Hit::AllowOnce,
            FocusTarget::AlwaysAllow => Hit::AlwaysAllow,
            FocusTarget::Reject => Hit::Reject,
            FocusTarget::FieldOption(fi, oi) => Hit::FieldOption(fi, oi),
            FocusTarget::FieldText(fi) => Hit::FieldText(fi),
            FocusTarget::FieldYesNo(fi, yes) => Hit::FieldYesNo(fi, yes),
            FocusTarget::Dismiss => Hit::Dismiss,
            FocusTarget::SendAnswer => Hit::SendAnswer,
            FocusTarget::OpenTerminal => Hit::OpenTerminal,
        };
        self.activate_hit(hit, now)
    }

    fn activate_hit(&mut self, hit: Hit, now: Instant) -> Option<AskEvent> {
        let front = self.asks.first()?.clone();
        match (front, hit) {
            (_, Hit::ToggleExpand) => {
                self.well_expanded = !self.well_expanded;
                if !self.well_expanded {
                    self.well_scroll = 0.0;
                }
                Some(AskEvent::Redraw)
            }
            (Ask::Permission(perm), Hit::AllowOnce) => self.send_permission(perm.id, Decision::Once, now),
            (Ask::Permission(perm), Hit::AlwaysAllow) if !perm.save.is_empty() => {
                self.send_permission(perm.id, Decision::Always, now)
            }
            (Ask::Permission(perm), Hit::Reject | Hit::Close) => self.send_permission(perm.id, Decision::Reject, now),
            (Ask::Form(_), Hit::OpenTerminal) => Some(AskEvent::Terminal),
            (Ask::Form(form), Hit::Dismiss | Hit::Close) => {
                self.mark_pending(form.id.clone(), now);
                Some(AskEvent::Command(Command::FormCancel { id: form.id }))
            }
            (Ask::Form(form), Hit::FieldOption(fi, oi)) => {
                let fields = form.fields.as_deref()?;
                let required = fields.get(fi).is_some_and(|f| f.required);
                let draft = self.drafts.get_mut(&form.id)?;
                if let Some(m) = draft.missing.get_mut(fi) {
                    *m = false;
                }
                match draft.fields.get_mut(fi)? {
                    FieldDraft::One { selected, .. } => {
                        if *selected == Some(oi) && !required {
                            *selected = None;
                        } else {
                            *selected = Some(oi);
                        }
                    }
                    FieldDraft::Many { checked, .. } => {
                        if let Some(on) = checked.get_mut(oi) {
                            *on = !*on;
                        }
                    }
                    _ => return None,
                }
                self.notice = None;
                Some(AskEvent::Redraw)
            }
            (Ask::Form(form), Hit::FieldYesNo(fi, yes)) => {
                let fields = form.fields.as_deref()?;
                let required = fields.get(fi).is_some_and(|f| f.required);
                let draft = self.drafts.get_mut(&form.id)?;
                if let Some(m) = draft.missing.get_mut(fi) {
                    *m = false;
                }
                if let Some(FieldDraft::YesNo(val)) = draft.fields.get_mut(fi) {
                    if *val == Some(yes) && !required {
                        *val = None;
                    } else {
                        *val = Some(yes);
                    }
                }
                self.notice = None;
                Some(AskEvent::Redraw)
            }
            (Ask::Form(form), Hit::SendAnswer) => self.submit_form(&form, now),
            _ => None,
        }
    }

    fn send_permission(&mut self, id: String, decision: Decision, now: Instant) -> Option<AskEvent> {
        self.mark_pending(id.clone(), now);
        Some(AskEvent::Command(Command::Permission { id, decision }))
    }

    fn mark_pending(&mut self, id: String, now: Instant) {
        self.cancel_all_fields();
        self.clear_all_preedits();
        self.pressed = None;
        self.notice = None;
        self.pending = Some(PendingReply { id, until: now + PENDING_TIMEOUT });
    }

    fn submit_form(&mut self, form: &FormAsk, now: Instant) -> Option<AskEvent> {
        let fields = form.fields.as_deref()?;
        let mut answer = serde_json::Map::new();
        let mut first_missing: Option<usize> = None;

        {
            let draft = self.drafts.entry(form.id.clone()).or_insert_with(|| FormDraft::for_fields(fields));
            draft.sync(fields);
            for (fi, (field, fdraft)) in fields.iter().zip(&draft.fields).enumerate() {
                let value = extract_field_value(field, fdraft);
                let is_missing = field.required && value.is_none();
                draft.missing[fi] = is_missing;
                if is_missing {
                    first_missing.get_or_insert(fi);
                } else if let Some(v) = value {
                    answer.insert(field.key.clone(), v);
                }
            }
        }

        if let Some(fi) = first_missing {
            self.notice = Some(("Please answer the required fields.".into(), true));
            let target = match &fields[fi].kind {
                FieldKind::Text => FocusTarget::FieldText(fi),
                FieldKind::One { options, .. } | FieldKind::Many { options, .. } if !options.is_empty() => {
                    FocusTarget::FieldOption(fi, 0)
                }
                FieldKind::One { .. } | FieldKind::Many { .. } => FocusTarget::FieldText(fi),
                FieldKind::YesNo => FocusTarget::FieldYesNo(fi, true),
            };
            self.focus = Some(target);
            self.scroll_focus_into_view(target);
            return Some(AskEvent::Redraw);
        }

        self.mark_pending(form.id.clone(), now);
        Some(AskEvent::Command(Command::FormReply { id: form.id.clone(), answer }))
    }
}

fn extract_field_value(field: &Field, draft: &FieldDraft) -> Option<Value> {
    match (&field.kind, draft) {
        (FieldKind::Text, FieldDraft::Text(entry)) => {
            let trimmed = entry.field.text().trim();
            (!trimmed.is_empty()).then(|| Value::String(trimmed.to_owned()))
        }
        (FieldKind::One { options, custom }, FieldDraft::One { selected, custom: entry }) => {
            if let Some(idx) = *selected
                && let Some(opt) = options.get(idx)
            {
                return Some(Value::String(opt.value.clone()));
            }
            if *custom && let Some(e) = entry {
                let trimmed = e.field.text().trim();
                if !trimmed.is_empty() {
                    return Some(Value::String(trimmed.to_owned()));
                }
            }
            None
        }
        (FieldKind::Many { options, custom }, FieldDraft::Many { checked, custom: entry }) => {
            let mut list: Vec<Value> = options
                .iter()
                .zip(checked)
                .filter(|(_, on)| **on)
                .map(|(opt, _)| Value::String(opt.value.clone()))
                .collect();
            if *custom && let Some(e) = entry {
                let trimmed = e.field.text().trim();
                if !trimmed.is_empty() {
                    list.push(Value::String(trimmed.to_owned()));
                }
            }
            (!list.is_empty()).then_some(Value::Array(list))
        }
        (FieldKind::YesNo, FieldDraft::YesNo(val)) => val.map(Value::Bool),
        _ => None,
    }
}

fn area_changed(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() > 1.0 || (a.y - b.y).abs() > 1.0 || (a.w - b.w).abs() > 1.0 || (a.h - b.h).abs() > 1.0
}

fn min_instant(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

fn empty_field_area() -> FieldArea {
    FieldArea::text_only(mdshared_ui::textfield::FieldHit {
        area: Rect::default(),
        face: mdshared_ui::gfx::Face::Ui,
        size: layout::CHOICE_SIZE,
        scale: 1.0,
    })
}
