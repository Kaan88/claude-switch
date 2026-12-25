//! Permission and question cards above the native message box.
//!
//! Styled to match Claude's Chat cards (`view::chat::question::cards`), showing the oldest
//! pending request with `"1 of N"` when more wait and a subagent badge when a subagent asks.
//!
//! # Public interface
//!
//! ```ignore
//! pub enum AskEvent {
//!     Command(Command),
//!     Redraw,
//! }
//!
//! impl Default for Asks
//! impl Asks {
//!     pub fn set(&mut self, asks: &[Ask]);
//!     pub fn heights(&self, width: f32, p: &mut Painter) -> (f32, f32);
//!     pub fn draw(&mut self, p: &mut Painter, area: Rect, pal: &Palette, uncovered: bool);
//!     pub fn key(&mut self, k: &KeyPress, now: Instant) -> Option<AskEvent>;
//!     pub fn text(&mut self, text: &str, now: Instant) -> Option<AskEvent>;
//!     pub fn preedit(&mut self, preedit: Option<Preedit>) -> Option<AskEvent>;
//!     pub fn pointer_move(&mut self, x: f32, y: f32, now: Instant) -> Option<AskEvent>;
//!     pub fn pointer_press(&mut self, x: f32, y: f32, button: Button, mods: Mods, now: Instant) -> Option<AskEvent>;
//!     pub fn pointer_release(&mut self, x: f32, y: f32, button: Button, now: Instant) -> Option<AskEvent>;
//!     pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> Option<AskEvent>;
//!     pub fn lost(&mut self) -> Option<AskEvent>;
//!     pub fn deadline(&self) -> Option<Instant>;
//!     // Additional helpers for timers and cursor shape:
//!     pub fn tick(&mut self, now: Instant) -> Option<AskEvent>;
//!     pub fn cursor_at(&self, x: f32, y: f32) -> Option<Cursor>;
//!     pub fn is_empty(&self) -> bool;
//! }
//! ```

mod draw;
mod layout;
#[cfg(test)]
mod metrics_tests;
#[cfg(test)]
mod shots;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::host::{Button, KeyPress};
use mdshared_ui::keys::{self, KeyName, Mods};
use mdshared_ui::textfield::{EditLabels, FieldArea, FieldInput, FieldOutcome, Preedit, TextField};
use mdshared_ui::theme::Palette;
use serde_json::Value;

use crate::fieldmouse::with_gfx;
use crate::opencode_chat::types::{
    AnswerProgress, Ask, AskDeadline, AskKey, AskKind, Command, Decision, Field, FieldKind, FormAsk, RequestLists,
    RequestOutcome,
};

/// How long a newly appeared or moved card ignores clicks and keys, matching Claude's cards.
const ARM_DELAY: Duration = Duration::from_millis(500);
/// Only changes the caption. The worker owns the lifetime of the lock.
const SLOW_REPLY_DELAY: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, PartialEq)]
pub enum AskEvent {
    Command(Command),
    Redraw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Close,
    ToggleExpand,
    AllowOnce,
    AllowForSession,
    AlwaysAllow,
    AlwaysWide,
    Reject,
    RejectField,
    RejectSend,
    FieldOption(usize, usize),
    FieldText(usize),
    FieldYesNo(usize, bool),
    SendAnswer,
    Dismiss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusTarget {
    Body,
    FormIntro,
    ToggleExpand,
    AllowOnce,
    AllowForSession,
    AlwaysAllow,
    AlwaysWide,
    Reject,
    RejectField,
    FieldOption(usize, usize),
    FieldText(usize),
    FieldYesNo(usize, bool),
    Dismiss,
    SendAnswer,
}

impl FocusTarget {
    fn hit(self) -> Option<Hit> {
        Some(match self {
            Self::Body | Self::FormIntro => return None,
            Self::ToggleExpand => Hit::ToggleExpand,
            Self::AllowOnce => Hit::AllowOnce,
            Self::AllowForSession => Hit::AllowForSession,
            Self::AlwaysAllow => Hit::AlwaysAllow,
            Self::AlwaysWide => Hit::AlwaysWide,
            Self::Reject => Hit::Reject,
            Self::RejectField => Hit::RejectField,
            Self::FieldOption(field, choice) => Hit::FieldOption(field, choice),
            Self::FieldText(field) => Hit::FieldText(field),
            Self::FieldYesNo(field, yes) => Hit::FieldYesNo(field, yes),
            Self::Dismiss => Hit::Dismiss,
            Self::SendAnswer => Hit::SendAnswer,
        })
    }

    fn field(self) -> Option<usize> {
        match self {
            Self::FieldOption(field, _) | Self::FieldText(field) | Self::FieldYesNo(field, _) => Some(field),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldSlot {
    Form(usize),
    Reject,
}

impl FieldSlot {
    fn focus_target(self) -> FocusTarget {
        match self {
            Self::Form(fi) => FocusTarget::FieldText(fi),
            Self::Reject => FocusTarget::RejectField,
        }
    }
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChoiceKey {
    value: String,
    label: String,
    description: String,
}

impl ChoiceKey {
    fn from_choice(c: &crate::opencode_chat::types::Choice) -> Self {
        Self { value: c.value.clone(), label: c.label.clone(), description: c.description.clone() }
    }

    fn matches(&self, c: &crate::opencode_chat::types::Choice) -> bool {
        self.value == c.value && self.label == c.label && self.description == c.description
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FieldSchemaKind {
    Text,
    One { options: Vec<ChoiceKey>, custom: bool },
    Many { options: Vec<ChoiceKey>, custom: bool },
    YesNo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FieldSchema {
    key: String,
    title: String,
    description: String,
    required: bool,
    kind: FieldSchemaKind,
}

impl FieldSchema {
    fn from_field(field: &Field) -> Self {
        let kind = match &field.kind {
            FieldKind::Text => FieldSchemaKind::Text,
            FieldKind::One { options, custom } => {
                FieldSchemaKind::One { options: options.iter().map(ChoiceKey::from_choice).collect(), custom: *custom }
            }
            FieldKind::Many { options, custom } => {
                FieldSchemaKind::Many { options: options.iter().map(ChoiceKey::from_choice).collect(), custom: *custom }
            }
            FieldKind::YesNo => FieldSchemaKind::YesNo,
        };
        Self {
            key: field.key.clone(),
            title: field.title.clone(),
            description: field.description.clone(),
            required: field.required,
            kind,
        }
    }
}

pub(super) struct FormDraft {
    pub(super) fields: Vec<FieldDraft>,
    pub(super) missing: Vec<bool>,
    schemas: Vec<FieldSchema>,
    title: String,
    description: String,
}

impl FormDraft {
    fn for_fields(title: &str, description: &str, fields: &[Field]) -> Self {
        Self {
            fields: fields.iter().map(FieldDraft::for_field).collect(),
            missing: vec![false; fields.len()],
            schemas: fields.iter().map(FieldSchema::from_field).collect(),
            title: title.to_owned(),
            description: description.to_owned(),
        }
    }

    /// Revalidates every answer against `field.key`, `field.title`, and each option's exact
    /// `(value, label, description)` when the form schema changes, never reusing an old choice
    /// blindly by index.
    fn sync(&mut self, title: &str, description: &str, fields: &[Field]) {
        if self.title != title || self.description != description {
            *self = Self::for_fields(title, description, fields);
            return;
        }
        let new_schemas: Vec<FieldSchema> = fields.iter().map(FieldSchema::from_field).collect();
        if self.schemas == new_schemas
            && self.fields.len() == fields.len()
            && self.fields.iter().zip(fields).all(|(draft, field)| draft.matches_field(field))
        {
            return;
        }
        let mut old: Vec<Option<(FieldSchema, FieldDraft)>> =
            self.schemas.drain(..).zip(self.fields.drain(..)).map(Some).collect();
        let mut rebuilt = Vec::with_capacity(fields.len());
        for field in fields {
            let matched = old.iter_mut().find_map(|slot| {
                if slot.as_ref().is_some_and(|(s, _)| {
                    s.key == field.key
                        && s.title == field.title
                        && s.description == field.description
                        && s.required == field.required
                }) {
                    slot.take()
                } else {
                    None
                }
            });
            let next_draft = match matched {
                Some((old_schema, old_draft)) => match (old_schema.kind, old_draft, &field.kind) {
                    (FieldSchemaKind::Text, FieldDraft::Text(entry), FieldKind::Text) => FieldDraft::Text(entry),
                    (FieldSchemaKind::YesNo, FieldDraft::YesNo(val), FieldKind::YesNo) => FieldDraft::YesNo(val),
                    (
                        FieldSchemaKind::One { options: old_opts, .. },
                        FieldDraft::One { selected, custom: old_custom },
                        FieldKind::One { options, custom: want_custom },
                    ) => {
                        let remapped = selected
                            .and_then(|i| old_opts.get(i))
                            .and_then(|prev| options.iter().position(|opt| prev.matches(opt)));
                        let custom = want_custom.then(|| old_custom.unwrap_or_else(TextEntry::new));
                        FieldDraft::One { selected: remapped, custom }
                    }
                    (
                        FieldSchemaKind::Many { options: old_opts, .. },
                        FieldDraft::Many { checked, custom: old_custom },
                        FieldKind::Many { options, custom: want_custom },
                    ) => {
                        let old_checked: Vec<&ChoiceKey> =
                            old_opts.iter().zip(checked).filter(|(_, on)| *on).map(|(choice, _)| choice).collect();
                        let new_checked =
                            options.iter().map(|opt| old_checked.iter().any(|prev| prev.matches(opt))).collect();
                        let custom = want_custom.then(|| old_custom.unwrap_or_else(TextEntry::new));
                        FieldDraft::Many { checked: new_checked, custom }
                    }
                    _ => FieldDraft::for_field(field),
                },
                None => FieldDraft::for_field(field),
            };
            rebuilt.push(next_draft);
        }
        self.fields = rebuilt;
        self.missing = vec![false; fields.len()];
        self.schemas = new_schemas;
    }
}

pub(super) type AskDraftKey = (String, String);

pub(super) fn draft_key(ask: &Ask) -> AskDraftKey {
    (ask.session().to_owned(), ask.id().to_owned())
}

#[derive(Default)]
pub(super) struct PaintedLayout {
    pub(super) area: Rect,
    pub(super) key: Option<AskKey>,
    pub(super) body_rect: Rect,
    pub(super) well_rect: Option<Rect>,
    pub(super) card_over: f32,
    pub(super) card_scroll: f32,
    pub(super) well_scroll: f32,
    pub(super) permission_scope_complete: bool,
    pub(super) approval_at_top: bool,
    approval_pages: Vec<f32>,
    page_past_preview: bool,
    well_step: f32,
    pub(super) well_over: f32,
    pub(super) hits: Vec<(Rect, Hit)>,
    pub(super) focus_spans: Vec<(FocusTarget, f32, f32)>,
    pub(super) field_spans: Vec<(f32, f32)>,
    pub(super) form_intro_h: f32,
    pub(super) ime_rect: Option<Rect>,
}

// Keep the exact editable values, including whitespace and choice identities.
// The wire representation trims text and cannot distinguish every local edit.
#[derive(PartialEq, Eq)]
struct AnswerField {
    key: String,
    title: String,
    choices: Vec<ChoiceKey>,
    text: String,
    yes_no: Option<bool>,
}

impl AnswerField {
    fn review(&self) -> String {
        let mut values: Vec<_> = self.choices.iter().map(|c| c.label.as_str()).collect();
        if let Some(yes) = self.yes_no {
            values.push(if yes { "Yes" } else { "No" });
        }
        if !self.text.is_empty() {
            values.push(&self.text);
        }
        format!("{}\n{}", self.title, values.join("\n"))
    }
}

impl FormDraft {
    fn version(&self) -> Vec<AnswerField> {
        self.fields
            .iter()
            .zip(&self.schemas)
            .filter_map(|(field, schema)| {
                let mut choices = Vec::new();
                let mut yes_no = None;
                match (field, &schema.kind) {
                    (FieldDraft::One { selected: Some(i), .. }, FieldSchemaKind::One { options, .. }) => {
                        choices.extend(options.get(*i).cloned());
                    }
                    (FieldDraft::Many { checked, .. }, FieldSchemaKind::Many { options, .. }) => {
                        choices.extend(options.iter().zip(checked).filter_map(|(c, on)| on.then_some(c.clone())));
                    }
                    (FieldDraft::YesNo(value), _) => yes_no = *value,
                    _ => {}
                }
                let text = field.text_entry().map_or("", |entry| entry.field.text());
                if text.is_empty() && choices.is_empty() && yes_no.is_none() {
                    return None;
                }
                Some(AnswerField {
                    key: schema.key.clone(),
                    title: schema.title.clone(),
                    choices,
                    text: text.to_owned(),
                    yes_no,
                })
            })
            .collect()
    }
}

fn reason_version(entry: &TextEntry) -> Vec<AnswerField> {
    let text = entry.field.text();
    if text.is_empty() {
        return Vec::new();
    }
    vec![AnswerField {
        key: String::new(),
        title: "Rejection reason".into(),
        choices: Vec::new(),
        text: text.to_owned(),
        yes_no: None,
    }]
}

type RequestKey = (AskKind, String, String);

type Version = Vec<AnswerField>;

struct Attempt {
    seq: u64,
    version: Version,
    // A settlement event or list can beat the HTTP result. Keep the
    // current answer available for review until we know that result.
    settled: Option<(RequestOutcome, Version)>,
}

#[derive(Default)]
struct AnswerHistory {
    pending: HashMap<RequestKey, Attempt>,
    retained: Vec<String>,
    retained_outcome: Option<RequestOutcome>,
}

impl AnswerHistory {
    fn settle(&mut self, key: RequestKey, current: Version, outcome: RequestOutcome) {
        if let Some(attempt) = self.pending.get_mut(&key) {
            attempt.settled = Some((outcome, current));
        } else {
            self.retain(current, Some(outcome));
        }
    }

    // None means our HTTP reply succeeded, but the draft has changed.
    fn retain(&mut self, current: Version, outcome: Option<RequestOutcome>) {
        if !current.is_empty() {
            self.retained_outcome = outcome;
            self.retained.extend(current.iter().map(AnswerField::review));
        }
    }

    fn awaiting_result(&self) -> impl Iterator<Item = &AnswerField> {
        self.pending.values().filter_map(|a| a.settled.as_ref().map(|(_, version)| version)).flatten()
    }
}

/// Disjoint content ranges seen in full lines. Keep gaps until actually
/// painted, even when scrolling backwards or rewrapping a long command.
#[derive(Default)]
struct SeenRanges(Vec<Range<usize>>);

impl SeenRanges {
    fn record(&mut self, mut span: Range<usize>) {
        if span.is_empty() {
            return;
        }
        let start = self.0.partition_point(|r| r.end < span.start);
        let end = self.0.partition_point(|r| r.start <= span.end);
        if start < end {
            span.start = span.start.min(self.0[start].start);
            span.end = span.end.max(self.0[end - 1].end);
        }
        self.0.splice(start..end, [span]);
    }

    fn covers(&self, len: usize) -> bool {
        len == 0 || self.0.first().is_some_and(|r| r.start == 0 && r.end >= len)
    }
}

/// Owned by the front permission. set() clears it on any key, revision
/// or content change. No viewport or scroll coordinates are retained.
#[derive(Default)]
struct PermissionReview {
    heading: bool,
    subagent: SeenRanges,
    message: SeenRanges,
    resources: SeenRanges,
}

/// Only the front permission owns wrapped lines. set() drops them on a card or scope change.
struct CachedWell {
    width: f32,
    scale: f32,
    metrics: layout::WellMetrics,
}

#[derive(Default)]
pub struct Asks {
    well_cache: RefCell<Option<CachedWell>>,
    history: AnswerHistory,
    lists: Arc<RequestLists>,
    pub(super) asks: Vec<Ask>,
    pub(super) drafts: HashMap<AskDraftKey, FormDraft>,
    pub(super) reject_fields: HashMap<AskDraftKey, TextEntry>,
    /// Use native agent wording for the question and reason field.
    pub(super) native: bool,
    card_gen: u64,
    painted_gen: Option<u64>,
    last_area: Option<Rect>,
    armed_at: Option<Instant>,
    answers: AnswerProgress,
    slow_at: Option<Instant>,
    pub(super) focus: Option<FocusTarget>,
    pub(super) hover: Option<Hit>,
    pressed: Option<(u64, AskKey, Hit)>,
    pub(super) card_scroll: f32,
    pub(super) well_scroll: f32,
    pub(super) well_expanded: bool,
    pub(super) notice: Option<(String, bool)>,
    pub(super) painted: PaintedLayout,
    review_geometry: Option<(f32, f32)>,
    reviewed_through: Vec<f32>,
    reviewed_intro: f32,
    permission_review: PermissionReview,
    /// When the cards give up (native agent); empty where they wait for ever.
    deadlines: Vec<AskDeadline>,
    /// The user typed, picked, scrolled or moved into the card since the last frame.
    touched: bool,
    /// The painted "Declined in 4 min" is out of date from then on.
    note_until: Option<Instant>,
    #[cfg(test)]
    test_clock: Option<Instant>,
}

impl Asks {
    /// Match only the call on the visible card. Another session can reuse a tool id.
    pub(super) fn awaited(
        &self,
        model: &crate::view::model::Model,
        parent: Option<&str>,
    ) -> Option<claude_switch_core::transcript::ItemId> {
        use claude_switch_core::transcript::{ItemKind, ToolState};

        let ask = self.asks.first()?;
        if self.is_pending() || model.agent.as_deref().or(parent)? != ask.session() {
            return None;
        }
        model.items.iter().rev().find_map(|(at, item)| match &item.kind {
            ItemKind::Tool { id, state: ToolState::Running, .. } if id == ask.id() => Some(*at),
            _ => None,
        })
    }

    pub(crate) fn has_drafts(&self) -> bool {
        !self.history.retained.is_empty()
            || self.history.awaiting_result().next().is_some()
            || self.reject_fields.values().any(|entry| !entry.field.text().is_empty())
            || self.drafts.values().flat_map(|form| &form.fields).any(|field| {
                field.text_entry().is_some_and(|entry| !entry.field.text().is_empty())
                    || match field {
                        FieldDraft::One { selected, .. } => selected.is_some(),
                        FieldDraft::Many { checked, .. } => checked.contains(&true),
                        FieldDraft::YesNo(value) => value.is_some(),
                        FieldDraft::Text(_) => false,
                    }
            })
    }

    /// Read-only recovery does not need the original server cards to be available.
    pub(crate) fn review_drafts(&self) -> Vec<String> {
        let mut notes = self.history.retained.clone();
        notes.extend(self.history.awaiting_result().map(AnswerField::review));
        for field in self
            .drafts
            .values()
            .flat_map(FormDraft::version)
            .chain(self.reject_fields.values().flat_map(reason_version))
        {
            notes.push(field.review());
        }
        notes.sort();
        notes
    }

    /// A local discard leaves the requests and any in-flight reply alone.
    pub(crate) fn discard_drafts(&mut self) {
        self.clear_focus();
        self.pressed = None;
        self.history = AnswerHistory::default();
        self.drafts.clear();
        self.reject_fields.clear();
        self.set(&self.asks.clone());
    }

    pub(super) fn suspend(&mut self) {
        if !self.asks.is_empty() {
            // Keep the last consumed sequences. A failed refresh must not
            // turn an older successful list into new evidence of absence.
            self.cancel_all_fields();
            self.clear_all_preedits();
            *self = Self {
                history: std::mem::take(&mut self.history),
                drafts: std::mem::take(&mut self.drafts),
                reject_fields: std::mem::take(&mut self.reject_fields),
                lists: self.lists.clone(),
                answers: std::mem::take(&mut self.answers),
                ..Self::default()
            };
        }
    }

    /// A list proves absence only for its own session and kind. Neither
    /// events nor lists prove that our answer reached OpenCode.
    pub(super) fn update_requests(&mut self, asks: &[Ask], lists: &Arc<RequestLists>) {
        if !Arc::ptr_eq(&self.lists, lists) {
            let resolved = |kind, session: &String, id: &String| {
                let key = (kind, session.clone(), id.clone());
                let (old, new) = match kind {
                    AskKind::Form => (&self.lists.forms, &lists.forms),
                    AskKind::Permission => (&self.lists.permissions, &lists.permissions),
                };
                if let Some(&outcome) = lists.settled.get(&key)
                    && !self.lists.settled.contains_key(&key)
                {
                    return Some((key, outcome));
                }
                let list = new.get(session)?;
                if old.get(session).is_some_and(|previous| previous.sequence >= list.sequence) {
                    return None;
                }
                if let Some(&outcome) = list.outcomes.get(id) {
                    return Some((key, outcome));
                }
                (!list.ids.contains(id)).then_some((key, RequestOutcome::Closed))
            };
            self.drafts.retain(|(session, id), draft| {
                let Some((key, outcome)) = resolved(AskKind::Form, session, id) else { return true };
                self.history.settle(key, draft.version(), outcome);
                false
            });
            self.reject_fields.retain(|(session, id), entry| {
                let Some((key, outcome)) = resolved(AskKind::Permission, session, id) else { return true };
                self.history.settle(key, reason_version(entry), outcome);
                false
            });
            self.lists = lists.clone();
        }
        self.set(asks);
    }

    pub(super) fn retained_notice(&self) -> Option<&'static str> {
        if self.history.awaiting_result().next().is_some() {
            Some("Request closed. Waiting for the reply result.")
        } else if !self.history.retained.is_empty() {
            Some(match self.history.retained_outcome {
                Some(RequestOutcome::Answered) => "Request answered elsewhere. Your answer is available for review.",
                None => "An earlier version was sent. Your edits are unsent.",
                Some(RequestOutcome::Cancelled) => "Request cancelled. Your answer is available for review.",
                Some(RequestOutcome::Rejected) => "Request rejected. Your answer is available for review.",
                Some(RequestOutcome::Expired) => "Request expired. Your answer is available for review.",
                Some(RequestOutcome::Closed) => "Request closed. Review your unsent work.",
            })
        } else {
            None
        }
    }

    /// Updates the queue of pending asks (oldest first). Preserves typed text and ticks
    /// for requests that remain in the list; cancels held presses and re-arms whenever the
    /// front request's full [`AskKey`] (session, id, or revision) changes.
    pub fn set(&mut self, asks: &[Ask]) {
        let mut unique: Vec<Ask> = Vec::with_capacity(asks.len());
        for ask in asks {
            if !unique.iter().any(|existing| existing.session() == ask.session() && existing.id() == ask.id()) {
                unique.push(ask.clone());
            }
        }
        let prev_front_key = self.asks.first().map(|a| a.key().clone());
        let next_front_key = unique.first().map(|a| a.key().clone());
        let prev_front_dkey = self.asks.first().map(draft_key);
        let next_front_dkey = unique.first().map(draft_key);

        let changed_scope = matches!(unique.first(), Some(Ask::Permission(_))) && unique.first() != self.asks.first();
        self.asks = unique;
        for ask in &self.asks {
            match ask {
                Ask::Form(FormAsk { key, title, description, fields: Some(fields), .. }) => {
                    self.drafts
                        .entry((key.session.clone(), key.id.clone()))
                        .and_modify(|d| d.sync(title, description, fields))
                        .or_insert_with(|| FormDraft::for_fields(title, description, fields));
                }
                Ask::Permission(perm) => {
                    self.reject_fields
                        .entry((perm.key.session.clone(), perm.key.id.clone()))
                        .or_insert_with(TextEntry::new);
                }
                Ask::Form(_) => {}
            }
        }

        if !self.is_pending() {
            self.slow_at = None;
        }

        if prev_front_key != next_front_key || changed_scope {
            *self.well_cache.get_mut() = None;
            self.permission_review = PermissionReview::default();
            self.reviewed_through.clear();
            self.reviewed_intro = 0.0;
            self.card_gen = self.card_gen.wrapping_add(1);
            self.cancel_all_fields();
            self.clear_all_preedits();
            self.pressed = None;
            self.painted.key = None;
            self.armed_at = None;
            if prev_front_dkey != next_front_dkey || changed_scope {
                self.hover = None;
                self.focus = None;
                self.notice = None;
                self.card_scroll = 0.0;
                self.well_scroll = 0.0;
                self.well_expanded = false;
                self.last_area = None;
            } else if self.focus.is_some_and(|f| !self.focus_stops().contains(&f)) {
                self.focus = None;
            }
            if self.asks.is_empty() {
                self.painted = PaintedLayout::default();
            }
        }
    }

    /// Called when the port rejected an ask command (queue full or shut down) so the card unlocks
    /// and tells the user instead of staying stuck in "Sending…".
    pub fn send_failed(&mut self) {
        // Port rejection is synchronous. The worker never saw this command.
        if let Some(key) = self.answers.in_flight.pop() {
            self.history.pending.remove(&key);
        }
        self.answers.processed -= 1;
        self.slow_at = None;
        self.notice = Some(("Could not send reply right now — try again.".into(), true));
    }

    pub(super) fn set_deadlines(&mut self, deadlines: &[AskDeadline]) {
        self.deadlines = deadlines.to_vec();
    }

    /// What the agent is to hear of the cards' time as the pane is drawn: that they are shown, or
    /// that the user is at one. Not for each key of a word.
    pub(super) fn time_command(&mut self, now: Instant) -> Option<Command> {
        const WORTH_IT: Duration = Duration::from_secs(5);
        let touched = std::mem::take(&mut self.touched);
        if self.deadlines.iter().any(|d| d.at.is_none()) {
            return Some(Command::AsksShown);
        }
        let at = self.front_deadline()?;
        let whole = claude_switch_agent::ANSWER_WITHIN;
        (touched && at.saturating_duration_since(now) + WORTH_IT <= whole).then_some(Command::KeepAsks)
    }

    fn front_deadline(&self) -> Option<Instant> {
        let front = self.asks.first()?;
        self.deadlines.iter().find(|d| d.session == front.session() && d.id == front.id())?.at
    }

    /// The quiet line that says what comes of the front card without an answer, and until when the
    /// line holds.
    fn deadline_note(&self) -> Option<(String, Option<Instant>)> {
        const MINUTE: Duration = Duration::from_secs(60);
        let at = self.front_deadline()?;
        let minutes = at.saturating_duration_since(self.clock_now()).as_secs_f64() / MINUTE.as_secs_f64();
        let minutes = minutes.ceil() as u32;
        let time = if minutes > 1 { format!("in {minutes} min") } else { "in under a minute".into() };
        let what = match self.asks.first()? {
            Ask::Permission(_) => "Declined",
            Ask::Form(_) => "The agent decides",
        };
        let next = (minutes > 1).then(|| at - MINUTE * (minutes - 1));
        Some((format!("{what} {time} if nobody answers"), next))
    }

    pub fn is_empty(&self) -> bool {
        self.asks.is_empty()
    }

    pub fn has_focus(&self) -> bool {
        !self.asks.is_empty() && (self.focus.is_some() || self.open_menu_field().is_some())
    }

    pub fn has_preedit(&self) -> bool {
        self.reject_fields.values().any(|e| e.field.preedit().is_some())
            || self
                .drafts
                .values()
                .any(|d| d.fields.iter().any(|f| f.text_entry().is_some_and(|e| e.field.preedit().is_some())))
    }

    pub fn menu_open(&self) -> bool {
        self.open_menu_field().is_some()
    }

    pub fn clear_focus(&mut self) -> bool {
        let had = self.focus.take().is_some();
        let closed = self.cancel_all_fields();
        let pre = self.clear_all_preedits();
        had || closed || pre
    }

    pub fn enter_focus(&mut self, forward: bool) -> bool {
        let stops = self.focus_stops();
        if stops.is_empty() {
            return false;
        }
        let target = if forward || stops[0] == FocusTarget::FormIntro { stops[0] } else { stops[stops.len() - 1] };
        if self.focus != Some(target) {
            self.clear_all_preedits();
            self.focus = Some(target);
            self.notice = None;
            self.scroll_focus_into_view(target, true);
            self.touched = true;
            return true;
        }
        false
    }

    /// The card's wanted height, including a read-only recovery notice.
    #[cfg(test)]
    pub fn height(&self, width: f32, p: &mut Painter) -> f32 {
        self.heights(width, p).0
    }

    fn measured_well(&self, width: f32, p: &mut Painter) -> Option<layout::WellMetrics> {
        let Ask::Permission(perm) = self.asks.first()? else { return None };
        if perm.resources.is_empty() && perm.preview.is_empty() {
            return None;
        }
        let mut cache = self.well_cache.borrow_mut();
        let scale = p.scale;
        let entry = match cache.as_ref() {
            Some(entry) if entry.width == width && entry.scale == scale => entry,
            _ => {
                let inner_w = (width - 2.0 * layout::INSET).max(40.0);
                let metrics = layout::measure_well(perm, inner_w, false, p);
                cache.insert(CachedWell { width, scale, metrics })
            }
        };
        // Share the lines, but let expansion and short-card painting adjust only this copy.
        let mut well = entry.metrics.clone();
        if self.well_expanded {
            let height = well.content_h.min(layout::WELL_EXPANDED_H);
            well.total_h += height - well.viewport_h;
            well.viewport_h = height;
        }
        Some(well)
    }

    pub fn heights(&self, width: f32, p: &mut Painter) -> (f32, f32) {
        let Some(front) = self.asks.first() else {
            return if self.retained_notice().is_some() { (56.0, 56.0) } else { (0.0, 0.0) };
        };
        let status = self.status_line();
        let draft = self.drafts.get(&draft_key(front));
        let well = self.measured_well(width, p);
        let (_, capped, minimum) = layout::measure_card_height(front, draft, well.as_ref(), status.as_ref(), width, p);
        (capped, minimum)
    }

    /// Paints the oldest pending ask inside `area`, plus any open text-field edit menu on top.
    pub fn draw(&mut self, p: &mut Painter, area: Rect, pal: &Palette, uncovered: bool) {
        if area.w <= 0.0 || area.h <= 0.0 || (self.asks.is_empty() && self.retained_notice().is_none()) {
            self.painted = PaintedLayout::default();
            self.painted_gen = None;
            self.pressed = None;
            self.clear_focus();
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
        self.note_until = self.deadline_note().and_then(|(_, until)| until);
        self.painted_gen = Some(self.card_gen);
        self.last_area = Some(area);

        self.draw_inner(p, area, pal, uncovered);
    }

    /// Next wake-up needed for safe-input arming, slow-reply caption, or text-field edge scroll / menu.
    pub fn deadline(&self) -> Option<Instant> {
        let mut earliest = min_instant(min_instant(self.armed_at, self.slow_at), self.note_until);
        if let Some(entry) = self.front_reject_entry() {
            earliest = min_instant(earliest, entry.input.deadline());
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

    /// Advances timers due at `now` (cooldown, slow-reply caption, and field edge-scroll).
    pub fn tick(&mut self, now: Instant) -> Option<AskEvent> {
        let mut changed = self.expire_timers(now);
        for slot in self.front_field_slots() {
            if let Some(entry) = self.entry_mut(slot)
                && let Some(area) = entry.area
            {
                let outcome = with_gfx(|gfx| entry.input.tick(&mut entry.field, gfx, area, now));
                changed |= outcome.redraw();
            }
        }
        changed.then_some(AskEvent::Redraw)
    }

    /// Cursor shape over the card: arrow while an edit menu is open, I-beam over text fields.
    pub fn cursor_at(&self, x: f32, y: f32) -> Option<Cursor> {
        if self.asks.is_empty() {
            return None;
        }
        for slot in self.front_field_slots() {
            if let Some(entry) = self.entry(slot) {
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
        None
    }

    /// Caret rectangle of the focused text field for platform IME candidate placement.
    #[cfg(test)]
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

        if let Some(slot) = self.active_field_menu_or_drag() {
            let had_hover = self.hover.take().is_some();
            let outcome = self.route_field_move(slot, (x, y), now);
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
        self.touched |= self.menu_open() || self.painted.area.contains(x, y);
        self.expire_timers(now);

        // An open field edit menu takes every press first (and dismisses on outside click).
        if let Some(slot) = self.open_menu_field() {
            self.pressed = None;
            self.hover = None;
            let outcome = self.route_field_press(slot, (x, y), button, mods, now);
            if outcome == FieldOutcome::Edited {
                self.prepare_field(slot);
            }
            return Some(AskEvent::Redraw);
        }

        // Press outside the card: cancel any field drag/click-run and clear card focus so the
        // event passes through cleanly to the composer or conversation.
        if !self.painted.area.contains(x, y) {
            self.pressed = None;
            let mut closed = false;
            for slot in self.front_field_slots() {
                if let Some(entry) = self.entry_mut(slot) {
                    let area = entry.area.unwrap_or_else(empty_field_area);
                    let outcome = with_gfx(|gfx| match button {
                        Button::Left => entry.input.press(&mut entry.field, gfx, area, (x, y), mods, now),
                        Button::Right => entry.input.secondary_press(&mut entry.field, gfx, area, (x, y), now),
                        _ => entry.input.other_press((x, y)),
                    });
                    closed |= outcome.redraw();
                }
            }
            if self.focus.take().is_some() {
                self.clear_all_preedits();
                closed = true;
            }
            return closed.then_some(AskEvent::Redraw);
        }

        // Inside the card: check unseen / key-revision mismatch / cooldown guard.
        let painted_key = self.painted.key.clone();
        if self.painted_gen != Some(self.card_gen) || painted_key.as_ref() != self.front_key() || self.is_cooling(now) {
            self.pressed = None;
            if button == Button::Left && self.hit_at(x, y).is_some() {
                self.notice = Some(("Just appeared — wait a moment.".into(), false));
            }
            return Some(AskEvent::Redraw);
        }
        let Some(painted_key) = painted_key else {
            return Some(AskEvent::Redraw);
        };

        let hit = self.hit_at(x, y);

        // While waiting for a reply, only the read-only resource expand toggle remains active.
        if self.is_pending() {
            self.pressed = (button == Button::Left && hit == Some(Hit::ToggleExpand)).then_some((
                self.card_gen,
                painted_key,
                Hit::ToggleExpand,
            ));
            return Some(AskEvent::Redraw);
        }

        // Route pointer press to every text field so clicks in padding, drags, double/triple clicks
        // and right-click menus all go through `FieldInput`.
        if let Some(taken) = self.route_all_fields_press((x, y), button, mods, now) {
            return Some(taken);
        }

        if button == Button::Left {
            self.pressed = hit.map(|h| (self.card_gen, painted_key, h));
            if self.focused_field_slot().is_some() {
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

        if let Some(slot) = self.active_field_menu_or_drag() {
            if button == Button::Left {
                let outcome = self.route_field_release(slot, (x, y), now);
                return (timer_changed || outcome.redraw()).then_some(AskEvent::Redraw);
            }
            return timer_changed.then_some(AskEvent::Redraw);
        }

        if button != Button::Left {
            return timer_changed.then_some(AskEvent::Redraw);
        }

        let Some((press_gen, press_key, target)) = self.pressed.take() else {
            return timer_changed.then_some(AskEvent::Redraw);
        };

        // Ignore releases from another card, revision, before paint, or outside the pressed target.
        if press_gen != self.card_gen
            || self.painted_gen != Some(self.card_gen)
            || self.painted.key.as_ref() != Some(&press_key)
            || self.front_key() != Some(&press_key)
            || self.is_cooling(now)
        {
            return Some(AskEvent::Redraw);
        }
        if self.is_pending() && target != Hit::ToggleExpand {
            return Some(AskEvent::Redraw);
        }
        if self.hit_at(x, y) != Some(target) {
            return Some(AskEvent::Redraw);
        }

        self.activate_hit(press_key, target, now)
    }

    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        self.touched |= self.menu_open() || self.painted.area.contains(x, y);
        // Open edit menu takes the wheel first (scrolls overflowing menus and blocks card scroll).
        if let Some(slot) = self.open_menu_field() {
            if let Some(entry) = self.entry_mut(slot) {
                let outcome = entry.input.wheel((x, y), dy);
                return outcome.taken().then_some(AskEvent::Redraw);
            }
            return Some(AskEvent::Redraw);
        }
        if !self.painted.area.contains(x, y) {
            return None;
        }
        // A sideways turn moves nothing.
        if dy == 0.0 {
            return None;
        }
        // Wheel sign follows winit / Event::Wheel: negative dy scrolls down (increases offset).
        let delta = if dy.abs() < 1.0 && !matches!(self.asks.first(), Some(Ask::Permission(_))) {
            if dy < 0.0 { layout::WHEEL_STEP } else { -layout::WHEEL_STEP }
        } else {
            -dy
        };

        // Scroll the resource well first when the pointer is over it and it can move in that direction.
        if let Some(well) = self.painted.well_rect
            && well.contains(x, y)
            && self.painted.well_over > 0.5
        {
            let limit = self.painted.well_step;
            let next = (self.well_scroll + delta.clamp(-limit, limit)).clamp(0.0, self.painted.well_over);
            if next != self.well_scroll {
                self.well_scroll = next;
                self.pressed = None;
                return Some(AskEvent::Redraw);
            }
        }

        if self.painted.card_over > 0.5 {
            let delta = self.body_scroll_step(delta);
            let next = (self.card_scroll + delta).clamp(0.0, self.painted.card_over);
            if next != self.card_scroll {
                self.card_scroll = next;
                self.pressed = None;
                return Some(AskEvent::Redraw);
            }
        }

        None
    }

    pub fn key(&mut self, k: &KeyPress, now: Instant) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        self.touched = true;
        self.expire_timers(now);

        // Open edit menu takes every key first (Escape closes it without dismissing the card).
        if let Some(slot) = self.open_menu_field() {
            if let Some(name) = &k.name {
                let outcome = self.route_field_key(slot, name, k.mods, k.text.as_deref());
                if outcome == FieldOutcome::Edited {
                    self.prepare_field(slot);
                }
            }
            return Some(AskEvent::Redraw);
        }

        // Unseen card, stale revision, or cooldown: block actions and typing until armed.
        if self.painted_gen != Some(self.card_gen)
            || self.painted.key.as_ref() != self.front_key()
            || self.is_cooling(now)
        {
            if matches!(k.name, Some(KeyName::Enter | KeyName::Space | KeyName::Escape)) && !k.repeat {
                self.notice = Some(("Just appeared — wait a moment.".into(), false));
                return Some(AskEvent::Redraw);
            }
            return None;
        }
        let painted_key = self.painted.key.clone()?;

        // Pending reply: disable all action keys.
        if self.is_pending() {
            return None;
        }

        // Focused text field gets editing keys, shortcuts, Shift+F10 and printable text first.
        if let Some(slot) = self.focused_field_slot()
            && slot.focus_target().hit().is_some_and(|hit| self.visible_hit(hit))
        {
            if let Some(name) = &k.name {
                let outcome = self.route_field_key(slot, name, k.mods, k.text.as_deref());
                if outcome.taken() {
                    if self.open_menu_field().is_some() {
                        self.hover = None;
                        self.clear_all_preedits();
                    }
                    if outcome == FieldOutcome::Edited {
                        self.prepare_field(slot);
                    }
                    return Some(AskEvent::Redraw);
                }
            } else if let Some(text) = k.text.as_deref()
                && !text.is_empty()
                && keys::types_text(k.mods)
                && !text.chars().any(char::is_control)
                && let Some(entry) = self.entry_mut(slot)
                && entry.field.commit_ime(text)
            {
                if entry.input.is_dragging() {
                    entry.input.cancel();
                }
                self.prepare_field(slot);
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
                // Escape belongs to the armed request, even when both mouse
                // targets have scrolled away. The generation, key and pending
                // checks above apply to this shortcut as well.
                if matches!(self.asks.first(), Some(Ask::Permission(_))) {
                    return self.send_permission(painted_key, Decision::Reject, None, now);
                }
                let hit = if self.visible_hit(Hit::Close) { Hit::Close } else { Hit::Dismiss };
                self.activate_hit(painted_key, hit, now)
            }
            KeyName::Tab if !k.mods.ctrl && !k.mods.alt => {
                self.step_focus(!k.mods.shift, true);
                Some(AskEvent::Redraw)
            }
            KeyName::Down if k.mods.none() => {
                self.step_focus(true, false);
                Some(AskEvent::Redraw)
            }
            KeyName::Up if k.mods.none() => {
                self.step_focus(false, false);
                Some(AskEvent::Redraw)
            }
            KeyName::Left | KeyName::Right if k.mods.none() && self.focused_field_slot().is_none() => {
                self.step_focus(*name == KeyName::Right, false);
                Some(AskEvent::Redraw)
            }
            KeyName::PageDown | KeyName::PageUp if k.mods.none() => {
                let sign = if *name == KeyName::PageDown { 1.0 } else { -1.0 };
                let step = sign * (layout::WELL_COLLAPSED_H - 2.0 * layout::WELL_PAD_Y - layout::WELL_LINE);
                // In short cards, let the user page straight to the choices after seeing the
                // resources. Expanding the preview gives it keyboard paging again.
                if self.painted.well_over > 0.5 && !self.painted.page_past_preview {
                    let inner_step = sign * step.abs().min(self.painted.well_step);
                    let next = (self.well_scroll + inner_step).clamp(0.0, self.painted.well_over);
                    if next != self.well_scroll {
                        self.well_scroll = next;
                        self.pressed = None;
                        return Some(AskEvent::Redraw);
                    }
                }
                if self.painted.card_over > 0.5 {
                    let step = self.body_scroll_step(step);
                    let mut next = (self.card_scroll + step).clamp(0.0, self.painted.card_over);
                    // Stop on the first approval crossed in either direction.
                    // Always allow can be much taller than the other choices.
                    for &page in &self.painted.approval_pages {
                        if step > 0.0 && page > self.card_scroll {
                            next = next.min(page);
                        } else if step < 0.0 && page < self.card_scroll {
                            next = next.max(page);
                        }
                    }
                    if next != self.card_scroll {
                        self.card_scroll = next;
                        self.pressed = None;
                        return Some(AskEvent::Redraw);
                    }
                }
                None
            }
            KeyName::Space if k.mods.none() && self.focused_field_slot().is_none() => {
                if k.repeat {
                    return Some(AskEvent::Redraw);
                }
                let focus = self.focus?;
                self.activate_focus(painted_key, focus, now)
            }
            KeyName::Enter if k.mods.ctrl && !k.mods.alt && !k.repeat => {
                // Ctrl+Enter submits a form (never approves a permission).
                if matches!(self.asks.first(), Some(Ask::Form(FormAsk { fields: Some(_), .. }))) {
                    self.activate_hit(painted_key, Hit::SendAnswer, now)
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
                        if self.focus == Some(FocusTarget::RejectField) {
                            self.submit_reject_reason(painted_key, now)
                        } else if let Some(focus) = self.focus {
                            self.activate_focus(painted_key, focus, now)
                        } else {
                            self.notice = Some(("Use Tab or arrow keys to choose an action.".into(), false));
                            Some(AskEvent::Redraw)
                        }
                    }
                    Ask::Form(form) => match self.focus {
                        Some(FocusTarget::FieldText(_)) => {
                            let single = form.fields.as_ref().is_some_and(|f| f.len() == 1);
                            if single {
                                self.activate_hit(painted_key, Hit::SendAnswer, now)
                            } else {
                                self.step_focus(true, false);
                                Some(AskEvent::Redraw)
                            }
                        }
                        Some(focus) => self.activate_focus(painted_key, focus, now),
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
        self.touched = true;
        self.expire_timers(now);
        if self.open_menu_field().is_some() {
            return Some(AskEvent::Redraw);
        }
        if self.painted_gen != Some(self.card_gen)
            || self.painted.key.as_ref() != self.front_key()
            || self.is_cooling(now)
            || self.is_pending()
        {
            return None;
        }
        let slot = self.focused_field_slot()?;
        if !slot.focus_target().hit().is_some_and(|hit| self.visible_hit(hit)) {
            return None;
        }
        let entry = self.entry_mut(slot)?;
        let had_preedit = entry.field.preedit().is_some();
        let inserted = entry.field.commit_ime(text);
        if inserted {
            if entry.input.is_dragging() {
                entry.input.cancel();
            }
            self.prepare_field(slot);
            Some(AskEvent::Redraw)
        } else {
            had_preedit.then_some(AskEvent::Redraw)
        }
    }

    /// Pastes text into the focused card text field (if any).
    pub fn paste(&mut self, text: &str, now: Instant) -> Option<AskEvent> {
        self.text(text, now)
    }

    /// Input-method preedit composition (`Event::Preedit`).
    pub fn preedit(&mut self, preedit: Option<Preedit>) -> Option<AskEvent> {
        if self.asks.is_empty() {
            return None;
        }
        self.touched |= preedit.is_some();
        if self.is_pending() || self.open_menu_field().is_some() {
            return self.clear_all_preedits().then_some(AskEvent::Redraw);
        }
        let Some(slot) = self.focused_field_slot() else {
            return self.clear_all_preedits().then_some(AskEvent::Redraw);
        };
        let entry = self.entry_mut(slot)?;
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

    fn front_key(&self) -> Option<&AskKey> {
        self.asks.first().map(Ask::key)
    }

    fn front_draft_key(&self) -> Option<AskDraftKey> {
        self.asks.first().map(draft_key)
    }

    fn front_draft(&self) -> Option<&FormDraft> {
        let dk = self.front_draft_key()?;
        self.drafts.get(&dk)
    }

    fn front_draft_mut(&mut self) -> Option<&mut FormDraft> {
        let dk = self.front_draft_key()?;
        self.drafts.get_mut(&dk)
    }

    fn front_reject_entry(&self) -> Option<&TextEntry> {
        match self.asks.first()? {
            Ask::Permission(perm) => self.reject_fields.get(&(perm.key.session.clone(), perm.key.id.clone())),
            Ask::Form(_) => None,
        }
    }

    fn front_reject_entry_mut(&mut self) -> Option<&mut TextEntry> {
        let dk = match self.asks.first()? {
            Ask::Permission(perm) => (perm.key.session.clone(), perm.key.id.clone()),
            Ask::Form(_) => return None,
        };
        self.reject_fields.get_mut(&dk)
    }

    fn focused_field_slot(&self) -> Option<FieldSlot> {
        match self.focus {
            Some(FocusTarget::FieldText(fi)) => Some(FieldSlot::Form(fi)),
            Some(FocusTarget::RejectField) => Some(FieldSlot::Reject),
            _ => None,
        }
    }

    fn front_field_slots(&self) -> Vec<FieldSlot> {
        match self.asks.first() {
            Some(Ask::Permission(_)) => vec![FieldSlot::Reject],
            Some(Ask::Form(_)) => self.front_draft().map_or_else(Vec::new, |d| {
                d.fields
                    .iter()
                    .enumerate()
                    .filter_map(|(i, f)| f.text_entry().is_some().then_some(FieldSlot::Form(i)))
                    .collect()
            }),
            None => Vec::new(),
        }
    }

    fn entry(&self, slot: FieldSlot) -> Option<&TextEntry> {
        match slot {
            FieldSlot::Form(fi) => self.front_draft()?.fields.get(fi)?.text_entry(),
            FieldSlot::Reject => self.front_reject_entry(),
        }
    }

    fn entry_mut(&mut self, slot: FieldSlot) -> Option<&mut TextEntry> {
        match slot {
            FieldSlot::Form(fi) => self.front_draft_mut()?.fields.get_mut(fi)?.text_entry_mut(),
            FieldSlot::Reject => self.front_reject_entry_mut(),
        }
    }

    fn is_cooling(&self, now: Instant) -> bool {
        self.armed_at.is_some_and(|at| now < at)
    }

    pub(super) fn sync_answers(&mut self, progress: &AnswerProgress) {
        // A status queued before our latest click cannot unlock it. Once
        // caught up, the worker's outstanding HTTP requests are authoritative.
        if progress.processed >= self.answers.processed {
            let done: Vec<_> = self
                .history
                .pending
                .iter()
                .filter(|(key, attempt)| attempt.seq <= progress.processed && !progress.in_flight.contains(key))
                .map(|(key, _)| key.clone())
                .collect();
            for key in done {
                let attempt = self.history.pending.remove(&key).unwrap();
                if progress.succeeded.contains(&attempt.seq) {
                    // An event can move the draft off the card before HTTP finishes.
                    let current = attempt.settled.map(|(_, version)| version).or_else(|| {
                        let (kind, session, id) = key;
                        match kind {
                            AskKind::Form => self.drafts.remove(&(session, id)).map(|draft| draft.version()),
                            AskKind::Permission => {
                                self.reject_fields.remove(&(session, id)).map(|entry| reason_version(&entry))
                            }
                        }
                    });
                    if let Some(current) = current
                        && current != attempt.version
                    {
                        self.history.retain(current, None);
                    }
                } else if let Some((outcome, current)) = attempt.settled {
                    self.history.retain(current, Some(outcome));
                }
            }
            self.answers.clone_from(progress);
            if !self.is_pending() {
                self.slow_at = None;
            }
        }
    }

    fn is_pending(&self) -> bool {
        let Some(front) = self.asks.first() else { return false };
        self.answers.in_flight.iter().any(|(kind, session, id)| {
            session == front.session()
                && id == front.id()
                && matches!((kind, front), (AskKind::Permission, Ask::Permission(_)) | (AskKind::Form, Ask::Form(_)))
        })
    }

    fn status_line(&self) -> Option<(String, bool)> {
        if self.is_pending() {
            let text = if self.slow_at.is_some() { "Sending…" } else { "Still sending…" };
            Some((text.into(), false))
        } else {
            self.notice.clone().or_else(|| Some((self.deadline_note()?.0, false)))
        }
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
        if self.slow_at.is_some_and(|at| now >= at) {
            self.slow_at = None;
            changed = true;
        }
        if self.note_until.is_some_and(|at| now >= at) {
            self.note_until = None;
            changed = true;
        }
        changed
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        self.painted.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h).filter(|&h| self.visible_hit(h))
    }

    fn open_menu_field(&self) -> Option<FieldSlot> {
        self.front_field_slots().into_iter().find(|&slot| self.entry(slot).is_some_and(|e| e.input.menu_open()))
    }

    fn active_field_menu_or_drag(&self) -> Option<FieldSlot> {
        self.front_field_slots()
            .into_iter()
            .find(|&slot| self.entry(slot).is_some_and(|e| e.input.menu_open() || e.input.is_dragging()))
    }

    fn with_all_entries_mut(&mut self, mut f: impl FnMut(&mut TextEntry) -> bool) -> bool {
        let mut changed = false;
        for entry in self.reject_fields.values_mut() {
            changed |= f(entry);
        }
        for draft in self.drafts.values_mut() {
            for field in &mut draft.fields {
                if let Some(entry) = field.text_entry_mut() {
                    changed |= f(entry);
                }
            }
        }
        changed
    }

    fn cancel_all_fields(&mut self) -> bool {
        self.with_all_entries_mut(|e| e.input.cancel())
    }

    fn clear_all_preedits(&mut self) -> bool {
        self.with_all_entries_mut(|e| e.field.set_preedit(None))
    }

    fn with_entry_area(
        &mut self,
        slot: FieldSlot,
        f: impl FnOnce(&mut TextEntry, &mut mdshared_ui::gfx::Gfx, FieldArea) -> FieldOutcome,
    ) -> FieldOutcome {
        let Some(entry) = self.entry_mut(slot) else {
            return FieldOutcome::Unused;
        };
        let area = entry.area.unwrap_or_else(empty_field_area);
        with_gfx(|gfx| f(entry, gfx, area))
    }

    fn route_field_press(
        &mut self,
        slot: FieldSlot,
        at: (f32, f32),
        button: Button,
        mods: Mods,
        now: Instant,
    ) -> FieldOutcome {
        self.with_entry_area(slot, |e, gfx, area| match button {
            Button::Left => e.input.press(&mut e.field, gfx, area, at, mods, now),
            Button::Right => e.input.secondary_press(&mut e.field, gfx, area, at, now),
            _ => e.input.other_press(at),
        })
    }

    fn route_field_move(&mut self, slot: FieldSlot, at: (f32, f32), now: Instant) -> FieldOutcome {
        self.with_entry_area(slot, |e, gfx, area| e.input.pointer_move(&mut e.field, gfx, area, at, now))
    }

    fn route_field_release(&mut self, slot: FieldSlot, at: (f32, f32), now: Instant) -> FieldOutcome {
        self.with_entry_area(slot, |e, gfx, area| e.input.release(&mut e.field, gfx, area, at, now))
    }

    fn route_field_key(&mut self, slot: FieldSlot, name: &KeyName, mods: Mods, typed: Option<&str>) -> FieldOutcome {
        self.with_entry_area(slot, |e, gfx, area| e.input.key(&mut e.field, gfx, area, name, mods, typed))
    }

    fn route_all_fields_press(&mut self, at: (f32, f32), button: Button, mods: Mods, now: Instant) -> Option<AskEvent> {
        let slots = self.front_field_slots();
        let mut taken_by: Option<(FieldSlot, FieldOutcome)> = None;
        for slot in slots {
            let outcome = self.route_field_press(slot, at, button, mods, now);
            if outcome.taken() && taken_by.is_none() {
                taken_by = Some((slot, outcome));
            }
        }
        let (slot, outcome) = taken_by?;
        self.pressed = None;
        let target = slot.focus_target();
        if self.focus != Some(target) {
            self.clear_all_preedits();
            self.focus = Some(target);
        }
        if self.open_menu_field().is_some() {
            self.hover = None;
            self.clear_all_preedits();
        }
        if matches!(outcome, FieldOutcome::Edited | FieldOutcome::Focus) {
            self.prepare_field(slot);
        }
        Some(AskEvent::Redraw)
    }

    fn prepare_field(&mut self, slot: FieldSlot) {
        self.notice = None;
        let FieldSlot::Form(fi) = slot else { return };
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
                if self.painted.card_over > 0.0 || self.painted.well_over > 0.0 {
                    stops.push(FocusTarget::Body);
                }
                if self.painted.hits.iter().any(|(_, h)| *h == Hit::ToggleExpand) {
                    stops.push(FocusTarget::ToggleExpand);
                }
                if self.painted.key.as_ref() == Some(front.key()) && self.painted.permission_scope_complete {
                    stops.push(FocusTarget::AllowOnce);
                    if perm.covers.cache.is_some() {
                        stops.push(FocusTarget::AlwaysWide);
                    }
                    if perm.for_session {
                        stops.push(FocusTarget::AllowForSession);
                    }
                    if !perm.save.is_empty() {
                        stops.push(FocusTarget::AlwaysAllow);
                        if matches!(
                            perm.native_scope,
                            Some(
                                crate::opencode_chat::types::NativeScope::Shell
                                    | crate::opencode_chat::types::NativeScope::Mcp { .. }
                            )
                        ) {
                            stops.push(FocusTarget::AlwaysWide);
                        }
                    }
                }
                stops.push(FocusTarget::Reject);
                stops.push(FocusTarget::RejectField);
            }
            Ask::Form(form) => {
                stops.push(FocusTarget::FormIntro);
                if let Some(fields) = &form.fields {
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
                }
                stops.push(FocusTarget::Dismiss);
                if form.fields.is_some() {
                    stops.push(FocusTarget::SendAnswer);
                }
            }
        }
        stops.retain(|target| self.focus_reachable(*target));
        stops
    }

    fn focus_reachable(&self, target: FocusTarget) -> bool {
        if target == FocusTarget::FormIntro {
            return self.painted.key.as_ref() == self.front_key()
                && self.painted.body_rect.h > 0.0
                && self.painted.form_intro_h > 0.0;
        }
        if target.field().is_none() {
            return if let Some(hit) = target.hit() {
                self.visible_hit(hit)
            } else {
                self.painted.body_rect.h > 0.0 && (self.painted.card_over > 0.0 || self.painted.well_over > 0.0)
            };
        }
        self.painted.key.as_ref() == self.front_key()
            && self.painted.body_rect.h > 0.0
            && self.painted.focus_spans.iter().any(|&(found, top, bottom)| {
                found == target && bottom > 0.0 && top < self.painted.card_over + self.painted.body_rect.h
            })
    }

    fn step_focus(&mut self, forward: bool, exit_at_edge: bool) {
        let stops = self.focus_stops();
        if stops.is_empty() {
            self.focus = None;
            return;
        }
        let prev = self.focus;
        let next = match prev.and_then(|f| stops.iter().position(|&s| s == f)) {
            Some(i) if forward && i + 1 == stops.len() && exit_at_edge => None,
            Some(0) if !forward && exit_at_edge => None,
            Some(i) if forward => Some(stops[(i + 1) % stops.len()]),
            Some(i) => Some(stops[(i + stops.len() - 1) % stops.len()]),
            None if forward => Some(stops[0]),
            None => Some(stops[stops.len() - 1]),
        };
        if prev != next {
            self.clear_all_preedits();
        }
        self.focus = next;
        self.notice = None;
        if let Some(target) = next {
            self.scroll_focus_into_view(target, prev.and_then(FocusTarget::field) != target.field());
        }
    }

    fn visible_hit(&self, hit: Hit) -> bool {
        self.painted.key.as_ref() == self.front_key()
            && (matches!(hit, Hit::Dismiss | Hit::SendAnswer)
                || (self.card_scroll == self.painted.card_scroll && self.well_scroll == self.painted.well_scroll))
            && self.painted.hits.iter().any(|(_, visible)| *visible == hit)
    }

    fn body_scroll_step(&self, delta: f32) -> f32 {
        let mut height = self.painted.body_rect.h;
        if matches!(self.asks.first(), Some(Ask::Permission(_))) {
            // A small clip at the bottom can be resolved by just scrolling
            // away the top padding. Do not skip the only simultaneous view.
            if self.painted.approval_at_top
                && ((self.card_scroll < layout::TOP_PAD && self.card_scroll + delta > layout::TOP_PAD)
                    || (self.card_scroll > layout::TOP_PAD && self.card_scroll + delta < layout::TOP_PAD))
            {
                return layout::TOP_PAD - self.card_scroll;
            }
            // Keep enough overlap to land on a whole approval row, even on Page Down.
            height = (height - layout::CHOICE_MIN_H).max(1.0);
        }
        delta.clamp(-height, height)
    }

    fn record_form_review(&mut self, painted: &PaintedLayout, width: f32, scale: f32, intro_fits: bool) {
        if self.review_geometry != Some((width, scale)) {
            self.review_geometry = Some((width, scale));
            self.reviewed_through.clear();
            self.reviewed_intro = 0.0;
        }
        self.reviewed_through.resize(painted.field_spans.len(), 0.0);
        if painted.body_rect.h <= 0.0 {
            return;
        }
        // Count contiguous coverage from the heading through the controls. A jump to the
        // last part of a field does not count the unpainted space in between.
        let intro = intro_fits.then_some(((0.0, painted.form_intro_h), &mut self.reviewed_intro));
        let fields = painted.field_spans.iter().copied().zip(&mut self.reviewed_through);
        for ((top, bottom), through) in intro.into_iter().chain(fields) {
            if self.card_scroll <= top + *through + 0.25 {
                let visible_through = (self.card_scroll + painted.body_rect.h).min(bottom) - top;
                *through = through.max(visible_through);
            }
        }
    }

    fn field_reviewed(&self, field: usize) -> bool {
        self.painted
            .field_spans
            .get(field)
            .zip(self.reviewed_through.get(field))
            .is_some_and(|(&(top, bottom), &through)| through + 0.25 >= bottom - top)
    }

    fn scroll_focus_into_view(&mut self, target: FocusTarget, entering_field: bool) {
        if target == FocusTarget::FormIntro {
            self.card_scroll = 0.0;
            return;
        }
        let view_h = self.painted.body_rect.h;
        if self.painted.card_over <= 0.0 || view_h <= 0.0 {
            return;
        }
        let Some(&(_, mut top, mut bottom)) = self.painted.focus_spans.iter().find(|(t, _, _)| *t == target) else {
            return;
        };
        if let Some(field) = target.field()
            && let Some(&(heading, end)) = self.painted.field_spans.get(field)
        {
            if end - heading <= view_h {
                (top, bottom) = (heading, end);
            } else if entering_field {
                self.card_scroll = heading.clamp(0.0, self.painted.card_over);
                return;
            } else if !self.field_reviewed(field)
                && !(matches!(target, FocusTarget::FieldOption(..)) && top <= self.card_scroll + view_h + 0.25)
            {
                // Follow adjacent options, never jump across unseen instructions.
                return;
            }
        }
        let bottom = bottom.min(top + view_h);
        if top < self.card_scroll {
            self.card_scroll = top.clamp(0.0, self.painted.card_over);
        } else if bottom > self.card_scroll + view_h {
            self.card_scroll = (bottom - view_h).clamp(0.0, self.painted.card_over);
        }
    }

    fn activate_focus(&mut self, key: AskKey, target: FocusTarget, now: Instant) -> Option<AskEvent> {
        let hit = if target == FocusTarget::RejectField { Hit::RejectSend } else { target.hit()? };
        if !self.visible_hit(hit) {
            self.scroll_focus_into_view(target, false);
            return Some(AskEvent::Redraw);
        }
        self.activate_hit(key, hit, now)
    }

    fn activate_hit(&mut self, key: AskKey, hit: Hit, now: Instant) -> Option<AskEvent> {
        let front = self.asks.first()?.clone();
        if front.key() != &key || !self.visible_hit(hit) {
            return Some(AskEvent::Redraw);
        }
        match (front, hit) {
            (_, Hit::ToggleExpand) => {
                self.well_expanded = !self.well_expanded;
                if !self.well_expanded {
                    self.well_scroll = 0.0;
                }
                self.focus = Some(FocusTarget::ToggleExpand);
                Some(AskEvent::Redraw)
            }
            (Ask::Permission(perm), Hit::AllowOnce | Hit::AllowForSession | Hit::AlwaysAllow | Hit::AlwaysWide)
                if perm.incomplete || !self.painted.permission_scope_complete =>
            {
                self.notice = Some(("Approval is disabled because the full scope could not be shown.".into(), true));
                Some(AskEvent::Redraw)
            }
            (Ask::Permission(_), Hit::AllowOnce) => self.send_permission(key, Decision::Once, None, now),
            (Ask::Permission(perm), Hit::AllowForSession) if perm.for_session => {
                self.send_permission(key, Decision::ForSession, None, now)
            }
            (Ask::Permission(perm), Hit::AlwaysWide)
                if perm.covers.cache.is_some() || (perm.native_scope.is_some() && !perm.save.is_empty()) =>
            {
                self.send_permission(key, Decision::AlwaysWide, None, now)
            }
            (Ask::Permission(perm), Hit::AlwaysAllow) if !perm.save.is_empty() => {
                self.send_permission(key, Decision::Always, None, now)
            }
            (Ask::Permission(_), Hit::Reject | Hit::Close) => self.send_permission(key, Decision::Reject, None, now),
            (Ask::Permission(_), Hit::RejectSend) => self.submit_reject_reason(key, now),
            (Ask::Form(_), Hit::Dismiss | Hit::Close) => {
                self.mark_pending(key.clone(), now);
                Some(AskEvent::Command(Command::FormCancel { key }))
            }
            (Ask::Form(form), Hit::FieldOption(fi, oi)) => {
                let fields = form.fields.as_deref()?;
                let required = fields.get(fi).is_some_and(|f| f.required);
                let draft = self.drafts.get_mut(&(key.session.clone(), key.id.clone()))?;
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
                self.focus = Some(FocusTarget::FieldOption(fi, oi));
                self.notice = None;
                Some(AskEvent::Redraw)
            }
            (Ask::Form(form), Hit::FieldYesNo(fi, yes)) => {
                let fields = form.fields.as_deref()?;
                let required = fields.get(fi).is_some_and(|f| f.required);
                let draft = self.drafts.get_mut(&(key.session.clone(), key.id.clone()))?;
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
                self.focus = Some(FocusTarget::FieldYesNo(fi, yes));
                self.notice = None;
                Some(AskEvent::Redraw)
            }
            (Ask::Form(form), Hit::SendAnswer) => self.submit_form(&form, key, now),
            _ => None,
        }
    }

    fn send_permission(
        &mut self,
        key: AskKey,
        decision: Decision,
        message: Option<String>,
        now: Instant,
    ) -> Option<AskEvent> {
        self.mark_pending(key.clone(), now);
        if message.is_some() {
            self.queue_version(AskKind::Permission, &key);
        }
        Some(AskEvent::Command(Command::Permission { key, decision, message }))
    }

    fn submit_reject_reason(&mut self, key: AskKey, now: Instant) -> Option<AskEvent> {
        if !self.visible_hit(Hit::RejectSend) {
            return Some(AskEvent::Redraw);
        }
        let trimmed = self
            .reject_fields
            .get(&(key.session.clone(), key.id.clone()))
            .map(|e| e.field.text().trim().to_owned())
            .unwrap_or_default();
        if trimmed.is_empty() {
            return None;
        }
        self.send_permission(key, Decision::Reject, Some(trimmed), now)
    }

    fn queue_version(&mut self, kind: AskKind, key: &AskKey) {
        let draft = (key.session.clone(), key.id.clone());
        let version = match kind {
            AskKind::Form => self.drafts.get(&draft).map(FormDraft::version),
            AskKind::Permission => self.reject_fields.get(&draft).map(reason_version),
        };
        if let Some(version) = version {
            self.history
                .pending
                .insert((kind, draft.0, draft.1), Attempt { seq: self.answers.processed, version, settled: None });
        }
    }

    fn mark_pending(&mut self, key: AskKey, now: Instant) {
        self.cancel_all_fields();
        self.clear_all_preedits();
        self.pressed = None;
        self.notice = None;
        let kind = match self.asks.first() {
            Some(Ask::Form(_)) => AskKind::Form,
            Some(Ask::Permission(_)) => AskKind::Permission,
            None => unreachable!("only a visible card submits an answer"),
        };
        self.answers.processed += 1;
        self.answers.in_flight.push((kind, key.session, key.id));
        self.slow_at = Some(now + SLOW_REPLY_DELAY);
    }

    fn submit_form(&mut self, form: &FormAsk, key: AskKey, now: Instant) -> Option<AskEvent> {
        let fields = form.fields.as_deref()?;
        let mut answer = serde_json::Map::new();
        let mut first_missing: Option<usize> = None;
        let mut answered_fields = Vec::new();

        {
            let draft = self
                .drafts
                .entry((key.session.clone(), key.id.clone()))
                .or_insert_with(|| FormDraft::for_fields(&form.title, &form.description, fields));
            draft.sync(&form.title, &form.description, fields);
            for (fi, (field, fdraft)) in fields.iter().zip(&draft.fields).enumerate() {
                let value = extract_field_value(field, fdraft);
                let is_missing = field.required && value.is_none();
                draft.missing[fi] = is_missing;
                if is_missing {
                    first_missing.get_or_insert(fi);
                } else if let Some(v) = value {
                    answer.insert(field.key.clone(), v);
                    answered_fields.push(fi);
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
            self.focus = self.focus_reachable(target).then_some(target);
            if self.focus.is_some() {
                self.scroll_focus_into_view(target, true);
            }
            return Some(AskEvent::Redraw);
        }

        if self.reviewed_intro + 0.25 < self.painted.form_intro_h
            || answered_fields.into_iter().any(|fi| !self.field_reviewed(fi))
        {
            self.notice = Some(("Scroll through the full question before sending its answer.".into(), true));
            return Some(AskEvent::Redraw);
        }

        self.mark_pending(key.clone(), now);
        self.queue_version(AskKind::Form, &key);
        Some(AskEvent::Command(Command::FormReply { key, answer }))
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
