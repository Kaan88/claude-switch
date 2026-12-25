//! How a question, a permission prompt and a CLI menu are laid out in the card: the composer's
//! box in the composer's place, with a head (what asks, and Esc), the question, the choices as
//! one list with their numbers, a field for another answer, and a foot.
//!
//! A card is first described as a list of [`Part`]s, from the same state the old cards read. The
//! list gives the card's height when Chat is laid out and is what the painter draws, so the two
//! cannot disagree. Nothing here decides what a click does: every target is a [`Hit`] that
//! `press` checks against the screen as before.
use mdshared_ui::focus::draw_ring;
use mdshared_ui::gfx::mix;
use mdshared_ui::glyph;
use unicode_segmentation::UnicodeSegmentation;

use super::*;
use crate::view::look;
use crate::view::text::TextLayout;

/// The card's padding: its text starts where the reading column's does.
pub(super) const INSET: f32 = look::INSET;
/// The head: a chip or a title, and the close button.
pub(super) const HEAD: f32 = 24.0;
const HEAD_GAP: f32 = 10.0;
/// Subagent pill badge right below the card header, matching OpenCode's cards.
pub(super) const SUBAGENT_H: f32 = 22.0;
pub(super) const SUBAGENT_GAP: f32 = 8.0;
/// A choice without and with a description under it.
pub(super) const CHOICE_ROW: f32 = 38.0;
const NOTED_ROW: f32 = 54.0;
/// Where a choice's description starts under its label.
const NOTE_TOP: f32 = 30.0;
const NOTE_SIZE: f32 = 12.5;
/// Kept free right of a choice's text (its tick when picked).
const MARK: f32 = 30.0;
/// A choice when the card must be short.
pub(super) const TIGHT_ROW: f32 = 30.0;
const LIST_GAP: f32 = 10.0;
const FIELD_ROW: f32 = 40.0;
const FIELD_GAP: f32 = 12.0;
/// Gap above a subsequent question inside an all-on-one-card multi-question form.
const QUESTION_DIV_GAP: f32 = 14.0;
const QUESTION_META_H: f32 = 20.0;
const QUESTION_ASK_GAP: f32 = 8.0;
/// The foot: plain buttons and what Esc does; taller when a form's Submit pill sits in it.
pub(super) const FOOT: f32 = 24.0;
pub(super) const FORM_FOOT: f32 = 34.0;
const STATUS_ROW: f32 = 22.0;
/// A row copied from the CLI as text.
const TEXT_ROW: f32 = 20.0;
/// The note under a question cut short.
const CUT_ROW: f32 = 18.0;
const CUT_NOTE: &str = "The rest of the question is in the terminal.";
/// The pinned foot's word while the choices are below what shows.
pub(super) const SCROLL_HINT: &str = "Scroll for the choices ▾";
/// The most lines a question shows, and the fewest it is cut to when the card must be short.
const ASK_LINES: usize = 8;
const ASK_LEAST: usize = 2;
/// The fewest lines the command well and the prompt's rows are cut to.
const WELL_LEAST: usize = 2;
const ROWS_LEAST: usize = 1;
/// How far one wheel notch scrolls a card taller than its room.
pub(super) const WHEEL_STEP: f32 = 48.0;
/// A line of the code well.
pub(super) const WELL_LINE: f32 = 18.0;
pub(super) const WELL_PAD_X: f32 = 12.0;
pub(super) const WELL_PAD_Y: f32 = 9.0;
pub(super) const WELL_BAR_H: f32 = 26.0;
/// 8 whole monospace lines (8 * 18) plus top/bottom padding (2 * 9), matching OpenCode's cards.
pub(super) const WELL_COLLAPSED_H: f32 = 162.0;
pub(super) const WELL_EXPANDED_H: f32 = 342.0;
const WELL_GAP: f32 = 12.0;
pub(super) const MONO_SIZE: f32 = 12.5;
const ASK_GAP: f32 = 12.0;
/// A panel's row: as the CLI drew it, or a usage bar.
const PANEL_ROW: f32 = 16.0;

/// How much of a card's detail is shown: a short window drops the descriptions under the
/// choices, then makes the choices lower, before anything is cut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Density {
    #[default]
    Roomy,
    /// No descriptions under the choices.
    Plain,
    /// Low choices too.
    Tight,
}

/// A form's tab row and the space under it.
const TABS_ROW: f32 = 30.0;
const TABS_GAP: f32 = 10.0;

/// One tab of a form's card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tab {
    pub label: String,
    /// The card holds an answer for it.
    pub answered: bool,
    /// The card shows it.
    pub current: bool,
    /// The terminal's form shows it now (read from the screen as before every key).
    pub terminal: bool,
    pub hit: Option<Hit>,
}

/// Visual control indicator for a list of choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ChoiceKind {
    #[default]
    Plain,
    Radio,
    Check,
}

/// A choice of a card's list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Choice {
    pub label: String,
    /// Permission scopes use all their lines; the layout and painter share this height.
    pub wrapped: Option<f32>,
    /// The description under it.
    pub note: String,
    /// The description's height wrapped to the row's width (`wrap_notes`): read whole, never cut.
    pub note_h: Option<f32>,
    pub hit: Hit,
    /// Picked in a form's card (the card's own pick, never the terminal's highlight).
    pub on: bool,
}

/// What the field's row offers beside the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Send {
    /// A custom answer awaiting its turn or its echo. Read-only until then.
    Pending,
    /// A round arrow: answer with the text.
    Arrow(Hit),
    /// Buttons with their words (a form's Back and Next, a multi-select's Add answer).
    Buttons(Vec<(&'static str, Hit)>),
}

/// Diff highlight tone for a wrapped line inside [`Part::Well`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WellTone {
    Add,
    Del,
}

/// One wrapped monospace line inside [`Part::Well`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WellLine {
    pub text: String,
    pub tone: Option<WellTone>,
}

/// The widest a character of two cells is drawn in a card's wells: an emoji font's advance is up to
/// 1.36 of the size (Segoe UI Emoji), more than the two cells a monospace font gives it.
const WIDE_W: f32 = MONO_SIZE * 1.4;

/// How wide a whole character, with what joined it, is counted in a monospace row.
fn drawn_width(character: &str, char_w: f32) -> f32 {
    match mdshared_term::str_width(character) {
        2 => WIDE_W.max(2.0 * char_w),
        cells => cells as f32 * char_w,
    }
}

/// How many bytes of `text` fit in `width` of a monospace row: whole characters, at least one.
pub(super) fn fitting(text: &str, width: f32, char_w: f32) -> usize {
    let mut used = 0.0;
    for (at, character) in text.grapheme_indices(true) {
        used += drawn_width(character, char_w);
        // A hundredth of a pixel for the sum's rounding.
        if used > width + 0.01 && at > 0 {
            return at;
        }
    }
    text.len()
}

/// Wraps monospace lines to fit `inner_w` without truncating any character.
pub(super) fn wrap_well_lines(raw: &[String], inner_w: f32, mono_char_w: f32) -> Vec<WellLine> {
    let char_w = if mono_char_w > 0.5 { mono_char_w } else { 7.5 };
    let width = (inner_w / char_w).floor().max(12.0) * char_w;
    let mut out = Vec::new();
    for entry in raw {
        for raw_line in entry.split('\n') {
            let clean = raw_line.trim_end_matches('\r');
            let tone = match clean.chars().next() {
                Some('+') if clean.starts_with("+ ") => Some(WellTone::Add),
                Some('−') if clean.starts_with("− ") => Some(WellTone::Del),
                _ => None,
            };
            if clean.is_empty() {
                out.push(WellLine { text: String::new(), tone });
                continue;
            }
            let mut rest = clean;
            while !rest.is_empty() {
                let mut end = fitting(rest, width, char_w);
                if end < rest.len() {
                    // Broken behind a blank or a separator in the row's second half, when it has one.
                    let mut before = 0.0;
                    for (at, character) in rest[..end].grapheme_indices(true) {
                        if before + 0.01 >= width / 2.0 && matches!(character, " " | "/" | "\\" | "&" | "|" | ";") {
                            end = at + 1;
                        }
                        before += drawn_width(character, char_w);
                    }
                }
                let (line, tail) = rest.split_at(end);
                out.push(WellLine { text: line.to_owned(), tone });
                rest = tail;
            }
        }
    }
    out
}
/// Computes the vertical scrollbar thumb rectangle inside `track` for `scroll` in `0..=over`.
pub(super) fn thumb_rect(track: Rect, view_h: f32, over: f32, scroll: f32) -> Option<Rect> {
    if over <= 0.5 || track.h <= 4.0 {
        return None;
    }
    let h = (track.h * view_h / (view_h + over)).clamp(16.0_f32.min(track.h), track.h);
    let frac = (scroll / over).clamp(0.0, 1.0);
    let y = track.y + (track.h - h) * frac;
    Some(Rect::new(track.x, y, track.w, h))
}

/// Builds a bounded scrollable well for commands, diffs or file lists.
fn build_well(raw: &[String], inner_w: f32, mono_char_w: f32, expanded: bool) -> Part {
    let text_w = (inner_w - 2.0 * WELL_PAD_X - 8.0).max(40.0);
    let lines = wrap_well_lines(raw, text_w, mono_char_w);
    let content_h = (lines.len().max(1) as f32) * WELL_LINE + 2.0 * WELL_PAD_Y;
    let max_h = if expanded { WELL_EXPANDED_H } else { WELL_COLLAPSED_H };
    let overflow = content_h > WELL_COLLAPSED_H + 0.5;
    let viewport_h = content_h.min(max_h);
    Part::Well { lines, content_h, viewport_h, overflow }
}

/// Extracts a subagent's name from Claude Code's prompt header
/// (e.g. `"Bash command · from the general-purpose agent"` -> `("Bash command", Some("general-purpose"))`).
pub(super) fn split_subagent_title(row: &str) -> (&str, Option<&str>) {
    let Some((head, tail)) = row.split_once(" · from ") else {
        return (row, None);
    };
    let rest = tail.trim();
    let name = rest
        .strip_prefix("the ")
        .and_then(|s| s.strip_suffix(" agent"))
        .or_else(|| {
            rest.strip_suffix(" agent").filter(|s| !s.eq_ignore_ascii_case("an") && !s.eq_ignore_ascii_case("a"))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match name {
        Some(n) => (head.trim_end(), Some(n)),
        None => (row, None),
    }
}

/// Draws the accent-tinted `"Subagent: <name>"` pill badge matching OpenCode's ask cards.
pub(super) fn draw_subagent_badge(p: &mut Painter, pal: &Palette, r: Rect, subagent: &str) {
    let ground = look::raised(pal);
    let tint = mix(ground, pal.accent, if pal.dark { 0.16 } else { 0.10 });
    let label = format!("Subagent: {subagent}");
    let tw = p.measure(Face::Semibold, 11.5, &label);
    let pw = (tw + 30.0).min(r.w);
    let pill = Rect::new(r.x, r.y, pw, r.h);
    p.rbox(pill, r.h / 2.0, tint);
    p.icon(look::AGENT, 12.0, pill.x + 12.0, pill.cy(), pal.accent);
    p.text(Face::Semibold, 11.5, pill.x + 22.0, pill.cy(), &label, pal.text, (pw - 30.0).max(0.0));
}

fn selected_fill(pal: &Palette) -> mdshared_ui::gfx::Rgb {
    mix(pal.page, pal.accent, if pal.dark { 0.16 } else { 0.09 })
}

fn control_border(pal: &Palette) -> mdshared_ui::gfx::Rgb {
    mix(look::edge(pal), pal.muted, if pal.dark { 0.45 } else { 0.55 })
}

fn draw_radio(p: &mut Painter, pal: &Palette, cx: f32, cy: f32, on: bool, enabled: bool) {
    let outer = Rect::new(cx - 8.0, cy - 8.0, 16.0, 16.0);
    let edge = if on && enabled { pal.accent } else { control_border(pal) };
    p.frame(outer, 8.0, pal.page, edge);
    if on {
        let dot = Rect::new(cx - 4.0, cy - 4.0, 8.0, 8.0);
        p.rbox(dot, 4.0, if enabled { pal.accent } else { pal.muted });
    }
}

fn draw_checkbox(p: &mut Painter, pal: &Palette, x: f32, y: f32, on: bool, enabled: bool) {
    let r = Rect::new(x, y, 16.0, 16.0);
    if on {
        let fill = if enabled { pal.accent } else { pal.muted };
        p.rbox(r, 4.0, fill);
        p.icon(glyph::CHECK, 11.0, r.cx(), r.cy(), pal.on_accent);
    } else {
        p.frame(r, 4.0, pal.page, control_border(pal));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Part {
    /// What asks: a small chip (a question's own header) or an icon and a title (a prompt's own
    /// first row), a note at the right, and the close button, which is Esc.
    Head {
        chip: String,
        title: String,
        icon: &'static str,
        note: String,
        close: bool,
    },
    /// A `"Subagent: <name>"` badge right below the head when a subagent asks.
    Subagent(String),
    /// The question, wrapped: measured at the window's scale when the card is laid out. `lines`
    /// of its `total` lines show; a question cut short says so under it.
    Ask {
        text: String,
        size: f32,
        /// One line's height.
        line: f32,
        total: usize,
        lines: usize,
    },
    /// Heading for one question inside an all-on-one-card multi-question form.
    QuestionHead {
        index: usize,
        header: String,
        text: String,
        size: f32,
        line: f32,
        total: usize,
        lines: usize,
        multi_select: bool,
        missing: bool,
    },
    /// Rows of the CLI as text, one line each.
    Rows(Vec<String>),
    /// Rows of a warning of the CLI's (where a file tool really writes), in the warning colour.
    Warning(Vec<String>),
    /// Code, command or file list as the transcript has it, in its own bounded scrolling well
    /// with a "Show all" / "Show less" bar when it overflows.
    Well {
        lines: Vec<WellLine>,
        content_h: f32,
        viewport_h: f32,
        overflow: bool,
    },
    /// A read-only panel's rows; `more` of them are only in the terminal.
    Panel {
        rows: Vec<String>,
        more: usize,
    },
    Choices {
        rows: Vec<Choice>,
        enabled: bool,
        /// The preview of the option under the pointer or the keyboard, beside the list.
        side: Option<preview::Size>,
        kind: ChoiceKind,
        missing: bool,
    },
    /// A form's tabs: its questions, then Submit.
    Tabs(Vec<Tab>),
    /// The Submit step's answers: each question, the answer the card holds, and whether it has one.
    Answers(Vec<(String, String, bool)>),
    /// Buttons at the right, the last the primary one (`true`).
    Buttons(Vec<(&'static str, Hit, bool)>),
    /// The preview of the option under the pointer or the keyboard, under the list (a narrow
    /// card). Laid out by `preview::lay`, which turns it into the list's `side` in a wide card.
    Preview(preview::Size),
    Field {
        placeholder: &'static str,
        send: Send,
    },
    /// Per-question "Other" free-text field inside an all-on-one-card form.
    FormField {
        question: usize,
        placeholder: &'static str,
        missing: bool,
    },
    /// A notice: a refusal in the warning colour, or what the card is waiting for.
    Status {
        text: &'static str,
        warn: bool,
    },
    Foot {
        left: Vec<(&'static str, Hit)>,
        text: &'static str,
        right: Vec<(&'static str, Hit)>,
    },
    /// Pinned footer for an all-on-one-card form: utility actions plus the primary Submit button.
    FormFoot {
        submit: bool,
        left: Vec<(&'static str, Hit)>,
        text: &'static str,
        right: Vec<(&'static str, Hit)>,
    },
}

impl Part {
    fn height(&self, density: Density) -> f32 {
        match self {
            Part::Head { .. } => HEAD + HEAD_GAP,
            Part::Subagent(_) => SUBAGENT_H + SUBAGENT_GAP,
            Part::Ask { line, total, lines, .. } => {
                let cut = if lines < total { CUT_ROW } else { 0.0 };
                (*lines as f32 * line).ceil() + 1.0 + cut + ASK_GAP
            }
            Part::QuestionHead { index, header, line, total, lines, multi_select, missing, .. } => {
                let div = if *index > 0 { QUESTION_DIV_GAP } else { 0.0 };
                let meta = if !header.is_empty() || *multi_select || *missing { QUESTION_META_H + 4.0 } else { 0.0 };
                let cut = if lines < total { CUT_ROW } else { 0.0 };
                div + meta + (*lines as f32 * line).ceil() + 1.0 + cut + QUESTION_ASK_GAP
            }
            Part::Rows(rows) | Part::Warning(rows) => rows.len() as f32 * TEXT_ROW + 6.0,
            Part::Well { viewport_h, overflow, .. } => {
                *viewport_h + if *overflow { WELL_BAR_H } else { 0.0 } + WELL_GAP
            }
            Part::Panel { rows, more } => (rows.len() + usize::from(*more > 0)) as f32 * PANEL_ROW + 8.0,
            Part::Choices { rows, side, .. } => {
                let list = rows.iter().map(|row| choice_height(row, density)).sum::<f32>();
                list.max(side.map_or(0.0, |s| s.h())) + LIST_GAP
            }
            Part::Preview(size) => size.h() + LIST_GAP,
            Part::Tabs(_) => TABS_ROW + TABS_GAP,
            Part::Answers(rows) => {
                rows.len() as f32 * 2.0 * TEXT_ROW + rows.len().saturating_sub(1) as f32 * 6.0 + ASK_GAP
            }
            Part::Buttons(_) => FIELD_ROW + FIELD_GAP,
            Part::Field { .. } => FIELD_ROW + FIELD_GAP,
            Part::FormField { .. } => FIELD_ROW + 8.0,
            Part::Status { .. } => STATUS_ROW,
            Part::Foot { .. } => FOOT,
            Part::FormFoot { .. } => FORM_FOOT,
        }
    }
}

pub(super) fn choice_height(choice: &Choice, density: Density) -> f32 {
    let row = match density {
        Density::Roomy if !choice.note.is_empty() => NOTED_ROW.max(NOTE_TOP + choice.note_h.unwrap_or(0.0) + 8.0),
        Density::Roomy | Density::Plain => CHOICE_ROW,
        Density::Tight => TIGHT_ROW,
    };
    row.max(choice.wrapped.map_or(0.0, |h| h + 8.0))
}

impl Choice {
    /// The explanation has its own column in the terminal. On the card it wraps under
    /// the call, at the same width and size as the other choices' descriptions.
    pub(super) fn blocked(i: usize, entry: &str, width: f32, scale: f32) -> Self {
        let (label, reason) = entry.find(" Auto mode:").map_or((entry, ""), |at| (&entry[..at], &entry[at + 1..]));
        let w = (width - text_x(ChoiceKind::Plain) - MARK).max(40.0);
        let note = TextLayout::clamp_lines(reason, &mdshared_ui::theme::DARK, scale, w, NOTE_SIZE, 4);
        let note_h = (!note.is_empty()).then(|| note_height(&note, scale, w));
        Self { label: label.into(), wrapped: None, note, note_h, hit: Hit::Option(i), on: false }
    }

    pub(super) fn permission(i: usize, label: &str, width: f32, scale: f32) -> Self {
        let h = ask_layout(label, &mdshared_ui::theme::DARK, scale, width - 28.0, 13.5).height();
        Self {
            label: label.into(),
            wrapped: Some(h),
            note_h: None,
            note: String::new(),
            hit: Hit::Option(i),
            on: false,
        }
    }
}

/// The card's whole height for these parts.
pub(super) fn height(parts: &[Part], density: Density) -> f32 {
    INSET + parts.iter().map(|part| part.height(density)).sum::<f32>() + INSET - 6.0
}

/// The question's text, set as the card sets it: semibold, wrapped at `width`.
fn ask_layout(text: &str, pal: &Palette, scale: f32, width: f32, size: f32) -> std::rc::Rc<TextLayout> {
    type Key = (String, [u32; 3], mdshared_ui::gfx::Rgb);
    type Entry = (Key, std::rc::Rc<TextLayout>);
    thread_local! { static HEADINGS: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) }; }
    let dims = [scale.to_bits(), width.to_bits(), size.to_bits()];
    HEADINGS.with_borrow_mut(|cache| {
        if let Some((_, layout)) = cache.iter().find(|((t, d, ink), _)| t == text && *d == dims && *ink == pal.text) {
            return layout.clone();
        }
        #[cfg(test)]
        SHAPES.with(|n| n.set(n.get() + 1));
        let layout = std::rc::Rc::new(TextLayout::heading(text, pal, scale, width.max(40.0), size));
        if cache.len() >= 32 {
            cache.remove(0);
        }
        cache.push(((text.into(), dims, pal.text), layout.clone()));
        layout
    })
}

/// A choice's description wrapped at `width`, as the card draws it (plain interface text). The
/// last few are kept: the card is laid out every frame.
fn note_layout(text: &str, pal: &Palette, scale: f32, width: f32) -> std::rc::Rc<TextLayout> {
    type Entry = ((String, [u32; 2], mdshared_ui::gfx::Rgb), std::rc::Rc<TextLayout>);
    thread_local! { static NOTES: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) }; }
    let dims = [scale.to_bits(), width.to_bits()];
    NOTES.with_borrow_mut(|cache| {
        if let Some((_, layout)) = cache.iter().find(|((t, d, ink), _)| t == text && *d == dims && *ink == pal.text) {
            return layout.clone();
        }
        #[cfg(test)]
        NOTE_SHAPES.with(|n| n.set(n.get() + 1));
        let layout = std::rc::Rc::new(TextLayout::new(text, pal, scale, width.max(40.0), NOTE_SIZE, None, false));
        if cache.len() >= NOTES_KEPT {
            cache.remove(0);
        }
        cache.push(((text.into(), dims, pal.text), layout.clone()));
        layout
    })
}

/// How many shaped descriptions are kept: more than a long menu shows at once, so drawing one
/// does not shape again every frame.
const NOTES_KEPT: usize = 128;

#[cfg(test)]
thread_local! { static NOTE_SHAPES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// A description's wrapped height at `width`: the ink does not change it, so layout measures once
/// whatever the theme draws it in.
fn note_height(text: &str, scale: f32, width: f32) -> f32 {
    type Entry = ((String, [u32; 2]), f32);
    thread_local! { static HEIGHTS: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) }; }
    let dims = [scale.to_bits(), width.to_bits()];
    HEIGHTS.with_borrow_mut(|cache| {
        if let Some((_, h)) = cache.iter().find(|((t, d), _)| t == text && *d == dims) {
            return *h;
        }
        let h =
            TextLayout::new(text, &mdshared_ui::theme::DARK, scale, width.max(40.0), NOTE_SIZE, None, false).height();
        if cache.len() >= 2 * NOTES_KEPT {
            cache.remove(0);
        }
        cache.push(((text.into(), dims), h));
        h
    })
}

/// Where a choice's text starts in its row.
fn text_x(kind: ChoiceKind) -> f32 {
    match kind {
        ChoiceKind::Radio | ChoiceKind::Check => 40.0,
        ChoiceKind::Plain => 14.0,
    }
}

/// Measures each choice's description wrapped to the width its list has (beside a preview or
/// not), so the whole of it is shown (owner, 2026-12-04: descriptions ended in "…" and nothing
/// showed the rest).
pub(super) fn wrap_notes(parts: &mut [Part], width: f32, scale: f32) {
    for part in parts {
        if let Part::Choices { rows, side, kind, .. } = part {
            let list_w = side.map_or(width, |size| (width - size.w - preview::GAP).max(1.0));
            for choice in rows.iter_mut().filter(|c| !c.note.is_empty()) {
                let w = (list_w - text_x(*kind) - MARK).max(1.0);
                choice.note_h = Some(note_height(&choice.note, scale, w));
            }
        }
    }
}

#[cfg(test)]
thread_local! { static SHAPES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// The question's height and one line's height, measured as it is drawn at `scale`. The last
/// few are kept: laying out text is the costly part of a card, which is laid out every frame.
fn measure(text: &str, width: f32, size: f32, scale: f32) -> (f32, f32) {
    let pal = &mdshared_ui::theme::DARK;
    (ask_layout(text, pal, scale, width, size).height(), ask_layout("Ag", pal, scale, width, size).height().max(1.0))
}

fn ask(text: &str, width: f32, size: f32, scale: f32) -> Part {
    let (height, line) = measure(text, width, size, scale);
    let total = ((height / line).round() as usize).max(1);
    Part::Ask { text: text.to_owned(), size, line, total, lines: total.min(ASK_LINES) }
}

/// Fits the parts into `room`: the roomiest density that fits; else low choices, with the
/// command well bounded into a scrollable box (unless expanded), the prompt's copied rows and
/// the question shortened step by step, and a panel's rows cut. The choices and the field are
/// never cut: what still does not fit scrolls, with the foot kept in view (`Draw::parts`).
pub(super) fn fit(parts: &mut [Part], room: f32, well_expanded: bool) -> Density {
    if let Some(density) =
        [Density::Roomy, Density::Plain, Density::Tight].into_iter().find(|d| height(parts, *d) <= room)
    {
        return density;
    }
    let density = Density::Tight;
    type Step = fn(&mut Part, usize);
    let well: Step = |part, keep| {
        if let Part::Well { content_h, viewport_h, overflow, .. } = part {
            let cap = keep as f32 * WELL_LINE + 2.0 * WELL_PAD_Y;
            if *viewport_h > cap {
                *viewport_h = cap;
                *overflow = *content_h > *viewport_h + 0.5;
            }
        }
    };
    let noop: Step = |_, _| {};
    let well_step = if well_expanded { noop } else { well };
    let rows: Step = |part, keep| {
        if let Part::Rows(rows) = part
            && rows.len() > keep
        {
            rows.drain(..rows.len() - keep);
        }
    };
    let ask: Step = |part, keep| match part {
        Part::Ask { lines, .. } | Part::QuestionHead { lines, .. } => {
            *lines = (*lines).min(keep);
        }
        _ => {}
    };
    let preview: Step = |part, keep| {
        if let Part::Preview(size) | Part::Choices { side: Some(size), .. } = part {
            size.rows = size.rows.min(keep);
        }
    };
    let steps: [(Step, usize); 9] = [
        (well_step, 4),
        (rows, 2),
        (preview, 10),
        (ask, 4),
        (well_step, WELL_LEAST),
        (rows, ROWS_LEAST),
        (preview, preview::LEAST_ROWS),
        (ask, ASK_LEAST),
        (ask, ASK_LEAST),
    ];
    for (step, keep) in steps {
        parts.iter_mut().for_each(|part| step(part, keep));
        if height(parts, density) <= room {
            return density;
        }
    }
    fit_panel(parts, room, density);
    density
}

fn squash(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// A multi-select row's tick box as the CLI draws it (`[ ]`, `[√]`, `[✔]`, `[×]`, `☐`, `☒`,
/// with or without Unicode): whether it is ticked, and the label after it.
fn tick_box(row: &str) -> (bool, &str) {
    for (mark, ticked) in [
        ("[ ] ", false),
        ("[√] ", true),
        ("[✔] ", true),
        ("[×] ", true),
        ("[x] ", true),
        ("☐ ", false),
        ("☒ ", true),
        ("✔ ", true),
    ] {
        if let Some(label) = row.strip_prefix(mark) {
            return (ticked, label.trim_start());
        }
    }
    (false, row)
}

/// A question's "Chat about this" row: a button of the foot, not a choice of the list.
fn chat_about(label: &str) -> bool {
    label.trim().eq_ignore_ascii_case("Chat about this")
}

fn status(chat: &Chat) -> Option<Part> {
    let quiet = chat.question_notice().or_else(|| chat.question.guard_notice()).or_else(|| chat.question.typed_hint());
    match (chat.question.error, quiet) {
        (Some(text), _) => Some(Part::Status { text, warn: true }),
        (None, Some(text)) => Some(Part::Status { text, warn: false }),
        _ => None,
    }
}

/// Sending is a footer message. Keep the busy state immediate for input guards,
/// but give the terminal a chance to acknowledge short steps before showing it.
fn answer_status(chat: &Chat, parts: &mut Vec<Part>) -> &'static str {
    match status(chat) {
        Some(Part::Status { text: WAITING, warn: false }) if chat.question.step.is_some() => {
            if chat.question.sending_at.is_some() { "" } else { WAITING }
        }
        // Screen questions reserve a fixed body. Another row would be
        // underneath the pinned footer, so all notices share its text slot.
        Some(Part::Status { text, .. }) if chat.question.menu.as_ref().is_some_and(|m| m.question) => text,
        status => {
            parts.extend(status);
            ""
        }
    }
}

/// An icon for the tool a prompt is about.
fn tool_icon(kind: &ItemKind) -> &'static str {
    let ItemKind::Tool { name, .. } = kind else { return glyph::SLIDERS };
    match name.as_str() {
        "Bash" | "PowerShell" => look::TERMINAL,
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => glyph::EDIT,
        "Read" | "NotebookRead" => glyph::DOC,
        "Grep" | "Glob" => glyph::SEARCH,
        "WebFetch" | "WebSearch" | "WebResearch" => glyph::GLOBE,
        "Agent" | "Task" => look::AGENT,
        "ExitPlanMode" => glyph::TASK,
        _ => glyph::SLIDERS,
    }
}

/// The parts of the card for the pending call or the CLI's menu, `width` wide inside its
/// padding; `None` when another card shows (a rewind, a prompt read from the screen alone, the
/// list of blocked calls) or none of these does.
pub(super) fn parts(chat: &Chat, model: &Model, width: f32) -> Option<Vec<Part>> {
    let card = &chat.question;
    if rewind_shown(card, model) || card.prompt.is_some() || card.blocked.is_some() {
        return None;
    }
    let scale = card.scale();
    match card_call(card, model).map(|p| p.kind) {
        Some(Kind::Question(questions)) => Some(question(chat, questions, width, scale)),
        Some(Kind::Tool(kind)) if card.shown.is_some() => Some(permission(chat, kind, width, scale)),
        _ => card.menu.as_ref().map(|menu| self::menu(chat, menu, width, scale)),
    }
}

/// A JSON tab has no terminal behind it: no card there offers to open one.
pub(super) fn no_terminal(parts: &mut [Part]) {
    for part in parts {
        match part {
            Part::Foot { right, .. } | Part::FormFoot { right, .. } => {
                right.retain(|(_, hit)| *hit != Hit::Open);
            }
            _ => {}
        }
    }
}

/// Claude's question, from the transcript: one single-choice question, or every question of an
/// `AskUserQuestion` form on one card with radio buttons for single-choice and tick boxes for
/// multi-select, plus per-question "Other" fields and a pinned Submit footer.
fn question(chat: &Chat, questions: Option<&[Question]>, width: f32, scale: f32) -> Vec<Part> {
    let card = &chat.question;
    let open = ("Open terminal", Hit::Open);
    let Some(questions) = questions.filter(|q| !q.is_empty()) else {
        return vec![
            Part::Head {
                chip: "Claude asks".into(),
                title: String::new(),
                icon: "",
                note: String::new(),
                close: false,
            },
            ask("Claude is asking a question", width, 15.5, scale),
            Part::Foot { left: Vec::new(), text: TERMINAL_ONLY, right: vec![open] },
        ];
    };
    let can_answer = card.answerable.is_some() || card.failed && answerable(questions);
    let is_form = form(questions);
    // Esc declines what the card shows, under the same checks as a choice.
    let close = card.answerable.is_some() && card.step.is_none();
    let chat_about = !card.no_chat_about && !card.menu.as_ref().is_some_and(super::MenuShown::without_chat_about);
    let mut right = vec![open];
    if close {
        right.push(("Esc to skip", Hit::Escape));
    }
    let left = if can_answer && chat_about { vec![("Chat about this", Hit::ChatAbout)] } else { Vec::new() };

    if !is_form {
        let question = &questions[0];
        let more = questions.len() - 1;
        let note = match more {
            0 => String::new(),
            n => format!("{n} more in the terminal"),
        };
        let chip = if question.header.is_empty() { "Claude asks" } else { question.header.as_str() };
        let mut parts = vec![
            Part::Head { chip: chip.into(), title: String::new(), icon: "", note, close },
            ask(&question.question, width, 15.5, scale),
        ];
        let rows = question
            .options
            .iter()
            .enumerate()
            .map(|(i, option)| Choice {
                label: option.label.clone(),
                wrapped: None,
                note_h: None,
                note: collapse(&option.description),
                hit: Hit::Option(i),
                on: false,
            })
            .collect();
        parts.push(Part::Choices { rows, enabled: can_answer, side: None, kind: ChoiceKind::Radio, missing: false });
        let previews = question.options.iter().any(|o| !o.preview.is_empty());
        if previews {
            // Sized and placed (beside the list or under it) by `preview::lay_all`.
            parts.push(Part::Preview(preview::Size { question: 0, w: width, rows: 0, cell: 0.0 }));
        } else if can_answer {
            parts.push(Part::Field { placeholder: "Something else…", send: Send::Arrow(Hit::Answer) });
        }
        let text = answer_status(chat, &mut parts);
        parts.push(if can_answer {
            Part::Foot { left, text, right }
        } else {
            Part::Foot { left: Vec::new(), text: TERMINAL_ONLY, right }
        });
        return parts;
    }

    // All questions of one AskUserQuestion form on a single card.
    let multi_q = questions.len() > 1;
    let (chip, note) = if multi_q {
        ("Claude asks", format!("{} questions", questions.len()))
    } else {
        let q = &questions[0];
        let chip = if q.header.is_empty() { "Claude asks" } else { q.header.as_str() };
        (chip, if q.multi_select { "Select one or more".into() } else { String::new() })
    };
    let mut parts = vec![Part::Head { chip: chip.into(), title: String::new(), icon: "", note, close }];
    for (qi, q) in questions.iter().enumerate() {
        let missing = card.form.missing.get(qi).copied().unwrap_or(false);
        if multi_q {
            let (height, line) = measure(&q.question, width, 14.5, scale);
            let total = ((height / line).round() as usize).max(1);
            parts.push(Part::QuestionHead {
                index: qi,
                header: q.header.clone(),
                text: q.question.clone(),
                size: 14.5,
                line,
                total,
                lines: total.min(ASK_LINES),
                multi_select: q.multi_select,
                missing,
            });
        } else {
            parts.push(ask(&q.question, width, 15.5, scale));
        }
        let chosen = card.form.chosen.get(qi).map(Vec::as_slice).unwrap_or(&[]);
        let rows = q
            .options
            .iter()
            .enumerate()
            .map(|(oi, option)| Choice {
                label: option.label.clone(),
                wrapped: None,
                note_h: None,
                note: collapse(&option.description),
                hit: Hit::FormOption(qi, oi),
                on: chosen.get(oi).copied().unwrap_or(false),
            })
            .collect();
        let kind = if q.multi_select { ChoiceKind::Check } else { ChoiceKind::Radio };
        parts.push(Part::Choices { rows, enabled: can_answer, side: None, kind, missing });
        let q_has_preview = q.options.iter().any(|o| !o.preview.is_empty());
        if q_has_preview {
            parts.push(Part::Preview(preview::Size { question: qi, w: width, rows: 0, cell: 0.0 }));
        }
        if can_answer && !q_has_preview {
            let placeholder = if q.multi_select { "Add your own answer…" } else { "Or type your own answer…" };
            parts.push(Part::FormField { question: qi, placeholder, missing });
        }
    }
    let text = answer_status(chat, &mut parts);
    parts.push(Part::FormFoot {
        submit: can_answer,
        left: if can_answer { left } else { Vec::new() },
        text: if can_answer { text } else { TERMINAL_ONLY },
        right,
    });
    parts
}

/// A permission prompt for the pending call: what the prompt itself says it is, the command or
/// the edit once (from the transcript), the question in the CLI's words and its choices.
fn permission(chat: &Chat, kind: &ItemKind, width: f32, scale: f32) -> Vec<Part> {
    let card = &chat.question;
    let Some(shown) = card.shown.as_ref() else { return Vec::new() };
    let can_answer = shown.matched && (card.answerable.is_some() || card.failed);
    let close = card.answerable.is_some() && card.step.is_none();
    let (detail, _more) = detail(kind);
    // The prompt's own first row says what is asked for ("Bash command", or with " · from the <name> agent").
    let raw_title = shown.body.first().cloned().unwrap_or_else(|| tool_title(kind));
    let (clean_title, subagent) = split_subagent_title(&raw_title);
    let mut parts = vec![Part::Head {
        chip: String::new(),
        title: clean_title.to_owned(),
        icon: tool_icon(kind),
        note: String::new(),
        close,
    }];
    if let Some(sub) = subagent {
        parts.push(Part::Subagent(sub.to_owned()));
    }
    // Its other rows, in the terminal's own words (warnings such as a countdown among them),
    // without the ones that only repeat the command the well shows.
    let whole = squash(&detail.concat());
    let repeats = |row: &String| {
        let row = squash(row);
        detail.iter().any(|line| squash(line) == row) || row.len() >= 12 && whole.contains(&row)
    };
    // Claude Code's warning about where the tool really writes is always shown, in its own colour.
    let warning = screens::warning(&shown.body).unwrap_or_default();
    if !warning.is_empty() {
        parts.push(Part::Warning(shown.body[warning.clone()].to_vec()));
    }
    let kept: Vec<&String> = shown
        .body
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(i, row)| !warning.contains(i) && !repeats(row))
        .map(|(_, row)| row)
        .collect();
    let rows: Vec<String> = kept.iter().rev().take(BODY_LINES).rev().map(|row| (*row).clone()).collect();
    if !rows.is_empty() {
        parts.push(Part::Rows(rows));
    }
    if is_plan(kind) && detail.len() <= 1 {
        parts.push(Part::Rows(detail));
    } else if !detail.is_empty() {
        parts.push(build_well(&detail, width, card.well_mono, card.well_expanded));
    }
    parts.push(ask(&shown.question, width, 14.0, scale));
    let rows =
        shown.choices.iter().enumerate().map(|(i, choice)| Choice::permission(i, choice, width, scale)).collect();
    parts.push(Part::Choices { rows, enabled: can_answer, side: None, kind: ChoiceKind::Plain, missing: false });
    if can_answer && shown.deny.is_some() {
        parts
            .push(Part::Field {
                placeholder: "No, and tell Claude what to do instead…", send: Send::Arrow(Hit::Deny)
            });
    }
    parts.extend(status(chat));
    let mut right = vec![("Open terminal", Hit::Open)];
    if close {
        right.push(("Esc to cancel", Hit::Escape));
    }
    parts.push(Part::Foot { left: Vec::new(), text: if can_answer { "" } else { TERMINAL_ONLY }, right });
    parts
}

/// A CLI menu, picker or dialog read from the screen: a question of Claude's, any other menu
/// with choices, or a panel that only shows rows.
fn menu(chat: &Chat, menu: &MenuShown, width: f32, scale: f32) -> Vec<Part> {
    let card = &chat.question;
    let head = |chip: &str, close| Part::Head {
        chip: chip.into(),
        title: String::new(),
        icon: "",
        note: String::new(),
        close,
    };
    if menu.choices.is_empty() {
        // A panel has no title row of its own: its rows say what it is.
        let mut parts = vec![head("Claude Code panel", false)];
        if !menu.title.is_empty() {
            parts.push(ask(&menu.title, width, 14.0, scale));
        }
        parts.push(Part::Panel { rows: menu.rows.clone(), more: 0 });
        parts.extend(status(chat));
        let action = if menu.esc { ("Close (Esc)", Hit::Escape) } else { ("Open terminal", Hit::Open) };
        parts.push(Part::Foot { left: Vec::new(), text: "", right: vec![action] });
        return parts;
    }
    // Esc leaves a menu, under the same checks as a choice.
    let close = menu.esc && (card.step.is_none() || card.can_skip_pending());
    let chip = match () {
        _ if !menu.question => "Claude Code menu",
        _ if menu.header.is_empty() => "Claude asks",
        _ => menu.header.as_str(),
    };
    let title = if menu.title.is_empty() { "Choose in the terminal's menu" } else { menu.title.as_str() };
    let mut parts = vec![head(chip, close)];
    if let Some(form) = &menu.form {
        // Only the current page is on screen. These tabs show progress without sending
        // speculative navigation keys or promising that Chat knows the other questions.
        let tabs = form
            .questions
            .iter()
            .map(|(label, answered)| (label.as_str(), *answered))
            .chain(std::iter::once(("Submit", false)))
            .enumerate()
            .map(|(i, (label, answered))| Tab {
                label: label.to_owned(),
                answered,
                current: form.current == Some(i),
                terminal: form.current == Some(i),
                hit: None,
            })
            .collect();
        parts.push(Part::Tabs(tabs));
        if !form.answers.is_empty() {
            parts.push(ask("Review your answers", width, 15.5, scale));
            parts.push(Part::Answers(form.answers.iter().map(|(q, a)| (q.clone(), a.clone(), true)).collect()));
            let text = answer_status(chat, &mut parts);
            parts.push(Part::Buttons(vec![
                ("Cancel", Hit::ScreenCancel, false),
                ("Submit answers", Hit::ScreenSubmit, true),
            ]));
            parts.push(Part::Foot { left: Vec::new(), text, right: vec![("Open terminal", Hit::Open)] });
            return parts;
        }
    }
    parts.push(ask(title, width, 15.5, scale));
    // The row for the user's own answer is the field, and "Chat about this" a button of the
    // foot: neither is listed again as a choice.
    let other = menu.other.map(|(at, _)| at);
    let about = menu.choices.iter().position(|choice| menu.question && chat_about(choice));
    let rows = menu
        .choices
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != other && Some(*i) != about && Some(*i) != menu.advance)
        .map(|(i, choice)| {
            let (ticked, label) = tick_box(choice);
            let note = menu.notes.get(i).cloned().unwrap_or_default();
            Choice {
                note: if note.trim() == label { String::new() } else { note },
                label: label.to_owned(),
                wrapped: None,
                note_h: None,
                hit: Hit::Option(i),
                on: card.checked(menu, i, ticked),
            }
        })
        .collect();
    let has_boxes =
        menu.choices.iter().any(|c| screens::checkbox(c).is_some()) || menu.other.is_some_and(|(_, boxed)| boxed);
    let choice_kind = if has_boxes {
        ChoiceKind::Check
    } else if menu.question {
        ChoiceKind::Radio
    } else {
        ChoiceKind::Plain
    };
    parts.push(Part::Choices { rows, enabled: true, side: None, kind: choice_kind, missing: false });
    if let Some((_, boxed)) = menu.other {
        // A multi-select question adds the text to its answers; any other answers with it.
        let send = if card.answer_pending() {
            Send::Pending
        } else if boxed {
            Send::Buttons(vec![("Add answer", Hit::Answer)])
        } else {
            Send::Arrow(Hit::Answer)
        };
        parts.push(Part::Field { placeholder: "Something else…", send });
    }
    if let Some(at) = menu.advance {
        let label = if menu.choices[at] == "Next" { "Next" } else { "Submit" };
        parts.push(Part::Buttons(vec![(label, Hit::Option(at), true)]));
    }
    let text = if menu.question {
        answer_status(chat, &mut parts)
    } else {
        parts.extend(status(chat));
        ""
    };
    let mut right = vec![("Open terminal", Hit::Open)];
    if close {
        right.push((if menu.question { "Esc to skip" } else { "Esc to close" }, Hit::Escape));
    }
    let left = about.map(|at| ("Chat about this", Hit::Option(at))).into_iter().collect();
    parts.push(Part::Foot { left, text, right });
    parts
}

impl Draw<'_> {
    fn target(hit: Hit) -> Target {
        Target::Chat(Control::Question(hit))
    }

    /// A plain button of a card: words that fill only under the pointer.
    #[allow(clippy::too_many_arguments)] // drawing call: a place plus what to draw there
    pub(super) fn plain(
        &self,
        p: &mut Painter,
        hits: &mut Vec<(Rect, Target)>,
        right: f32,
        cy: f32,
        label: &str,
        hit: Hit,
        strong: bool,
    ) -> f32 {
        self.plain_focused(p, hits, right, cy, label, hit, strong, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn plain_focused(
        &self,
        p: &mut Painter,
        hits: &mut Vec<(Rect, Target)>,
        right: f32,
        cy: f32,
        label: &str,
        hit: Hit,
        strong: bool,
        focus_target: Option<Hit>,
    ) -> f32 {
        let pal = self.pal;
        let (face, ink) = if strong { (Face::Semibold, pal.text) } else { (Face::Ui, pal.muted) };
        let w = p.measure(face, 12.5, label);
        let r = Rect::new(right - w - 16.0, cy - 12.0, w + 16.0, 24.0);
        let target = Self::target(hit);
        if self.hover == Some(target) {
            p.rbox(r, 6.0, pal.hover);
        }
        p.text(face, 12.5, r.x + 8.0, cy, label, if self.hover == Some(target) { pal.text } else { ink }, w + 2.0);
        if focus_target == Some(hit) {
            draw_ring(p, pal, r, 6.0);
        }
        hits.push((r, target));
        r.w
    }

    /// The head of a card: what asks, a note, and the close button (Esc).
    #[allow(clippy::too_many_arguments)] // drawing call: a place plus what to draw there
    pub(super) fn head(
        &self,
        p: &mut Painter,
        hits: &mut Vec<(Rect, Target)>,
        r: Rect,
        chip: &str,
        (title, icon): (&str, &str),
        note: &str,
        close: bool,
    ) {
        let pal = self.pal;
        let ground = look::raised(pal);
        let tint = mix(ground, pal.text, 0.09);
        let mut right = r.right();
        if close {
            let b = Rect::new(r.right() - HEAD, r.y, HEAD, HEAD);
            let target = Self::target(Hit::Escape);
            if self.hover == Some(target) {
                p.rbox(b, 6.0, pal.hover);
            }
            p.icon(glyph::CLOSE, 13.0, b.cx(), b.cy(), if self.hover == Some(target) { pal.text } else { pal.muted });
            hits.push((b, target));
            right = b.x - 8.0;
        }
        let mut x = r.x;
        if !chip.is_empty() {
            let w = (p.measure(Face::Semibold, 11.5, chip) + 18.0).min((right - x).max(0.0));
            let pill = Rect::new(x, r.y + 1.0, w, 22.0);
            p.rbox(pill, 11.0, tint);
            p.text(Face::Semibold, 11.5, pill.x + 9.0, pill.cy(), chip, pal.muted, (w - 16.0).max(0.0));
            x += w + 10.0;
        }
        if !title.is_empty() {
            if !icon.is_empty() {
                let tile = Rect::new(x, r.y, 26.0, HEAD);
                p.rbox(tile, 7.0, tint);
                p.icon(icon, 14.0, tile.cx(), tile.cy(), pal.text);
                x += 36.0;
            }
            let note_w = if note.is_empty() { 0.0 } else { p.measure(Face::Ui, 11.5, note) + 12.0 };
            x += p.text(Face::Semibold, 14.5, x, r.cy(), title, pal.text, (right - x - note_w).max(0.0)) + 10.0;
        }
        if !note.is_empty() && right - x > 40.0 {
            p.text(Face::Ui, 11.5, x, r.cy() + 0.5, note, pal.muted, right - x);
        }
    }

    /// The choices as one list with hairlines between them: optional radio/checkbox indicator,
    /// label, and description when there is room for one. Returns the list's height.
    #[allow(clippy::too_many_arguments)] // drawing call: a place plus what to draw there
    pub(super) fn choices(
        &self,
        p: &mut Painter,
        hits: &mut Vec<(Rect, Target)>,
        x: f32,
        y: f32,
        w: f32,
        rows: &[Choice],
        enabled: bool,
        density: Density,
        kind: ChoiceKind,
        missing: bool,
        focus_target: Option<Hit>,
    ) -> f32 {
        let pal = self.pal;
        let edge = look::edge(pal);
        let border = if missing { pal.warn } else { edge };
        let total: f32 = rows.iter().map(|row| choice_height(row, density)).sum();
        if rows.is_empty() {
            return 0.0;
        }
        p.frame(Rect::new(x, y, w, total), 10.0, pal.page, border);
        let mut top = y;
        for (i, choice) in rows.iter().enumerate() {
            let h = choice_height(choice, density);
            let row = Rect::new(x, top, w, h);
            let target = Self::target(choice.hit);
            // Nothing is pre-selected: the terminal's highlight is never shown as a choice. A
            // form's own picks are.
            let hot = enabled && self.hover == Some(target);
            if hot || choice.on {
                p.rbox(row.inset(2.0), 8.0, if hot { pal.hover } else { selected_fill(pal) });
            }
            if i > 0 {
                p.fill(Rect::new(x + 1.0, top, w - 2.0, p.px()), edge);
            }
            let noted = density == Density::Roomy && !choice.note.is_empty();
            let note_w = (row.right() - x - text_x(kind) - MARK).max(1.0);
            let cy = if noted { top + 18.0 } else { row.cy() };
            let tx = match kind {
                ChoiceKind::Radio => {
                    draw_radio(p, pal, x + 20.0, cy, choice.on, enabled);
                    x + 40.0
                }
                ChoiceKind::Check => {
                    draw_checkbox(p, pal, x + 12.0, cy - 8.0, choice.on, enabled);
                    x + 40.0
                }
                ChoiceKind::Plain => x + 14.0,
            };
            let show_trailing_tick = choice.on && kind == ChoiceKind::Plain;
            let mark = if show_trailing_tick { 30.0 } else { 14.0 };
            let ink = if enabled { pal.text } else { pal.muted };
            let label_w = (row.right() - tx - mark).max(0.0);
            if let Some(height) = choice.wrapped {
                let mut colours = *pal;
                colours.text = ink;
                ask_layout(&choice.label, &colours, p.scale, label_w, 13.5).draw(
                    p,
                    tx,
                    cy - height / 2.0,
                    None,
                    &colours,
                );
            } else {
                p.text(Face::Semibold, 13.5, tx, cy, &choice.label, ink, label_w);
            }
            if noted {
                if choice.note_h.is_some() {
                    let mut colours = *pal;
                    colours.text = pal.muted;
                    note_layout(&choice.note, &colours, p.scale, note_w).draw(p, tx, top + NOTE_TOP, None, &colours);
                } else {
                    p.text(Face::Ui, NOTE_SIZE, tx, top + 38.0, &choice.note, pal.muted, note_w);
                }
            }
            if show_trailing_tick {
                p.icon(glyph::CHECK, 13.0, row.right() - 18.0, cy, pal.accent);
            }
            if enabled && focus_target == Some(choice.hit) {
                draw_ring(p, pal, row.inset(2.0), 8.0);
            }
            if enabled {
                hits.push((row, target));
            }
            top += h;
        }
        total
    }

    /// A form's tabs in one row: each as wide as its label, all narrowed alike when the row is
    /// too narrow. A tick before an answered one, a dot after the one the terminal shows.
    fn tabs(&self, p: &mut Painter, hits: &mut Vec<(Rect, Target)>, r: Rect, tabs: &[Tab]) {
        let pal = self.pal;
        let edge = look::edge(pal);
        const PAD: f32 = 12.0;
        const TICK: f32 = 16.0;
        const DOT: f32 = 10.0;
        const GAP: f32 = 6.0;
        let natural: Vec<f32> = tabs
            .iter()
            .map(|t| {
                let extra = if t.answered { TICK } else { 0.0 } + if t.terminal { DOT } else { 0.0 };
                p.measure(Face::Semibold, 12.5, &t.label).ceil() + 4.0 + 2.0 * PAD + extra
            })
            .collect();
        let total: f32 = natural.iter().sum::<f32>() + GAP * tabs.len().saturating_sub(1) as f32;
        let shrink = if total > r.w {
            (r.w - GAP * tabs.len().saturating_sub(1) as f32).max(0.0)
                / (total - GAP * tabs.len().saturating_sub(1) as f32)
        } else {
            1.0
        };
        let mut x = r.x;
        for (tab, w) in tabs.iter().zip(natural) {
            let w = (w * shrink).floor();
            let b = Rect::new(x, r.y, w, r.h);
            let target = tab.hit.map(Self::target);
            let hot = target.is_some() && self.hover == target;
            let fill = match (tab.current, hot) {
                (true, _) => pal.selection,
                (false, true) => pal.hover,
                _ => pal.page,
            };
            p.frame(b, r.h / 2.0, fill, if tab.current { mix(edge, pal.text, 0.35) } else { edge });
            let mut tx = b.x + PAD;
            let mut room = (b.w - 2.0 * PAD).max(0.0);
            if tab.answered && room > TICK {
                p.icon(glyph::CHECK, 11.0, tx + 5.0, b.cy(), pal.accent);
                tx += TICK;
                room -= TICK;
            }
            if tab.terminal && room > DOT {
                p.rbox(Rect::new(b.right() - PAD - 5.0, b.cy() - 2.5, 5.0, 5.0), 2.5, pal.accent);
                room -= DOT;
            }
            let ink = if tab.current { pal.text } else { pal.muted };
            p.text(Face::Semibold, 12.5, tx, b.cy(), &tab.label, ink, room);
            if let Some(target) = target {
                hits.push((b, target));
            }
            x += w + GAP;
        }
    }

    /// The card's own text field, with what sends it.
    fn field(
        &self,
        p: &mut Painter,
        chat: &mut Chat,
        hits: &mut Vec<(Rect, Target)>,
        r: Rect,
        placeholder: &str,
        send: &Send,
    ) {
        let pal = self.pal;
        let edge = look::edge(pal);
        let focus = chat.question.focus && self.focused;
        let focus_target = chat.question.focus_target;
        p.frame(r, 10.0, pal.page, if focus { mix(edge, pal.text, 0.45) } else { edge });
        let mut right = r.right() - 6.0;
        match send {
            Send::Pending => {
                let label = "Pending";
                let w = p.measure(Face::Semibold, 12.0, label);
                let x = right - w - 10.0;
                p.icon(glyph::LOCK, 14.0, x - 13.0, r.cy(), pal.muted);
                p.text(Face::Semibold, 12.0, x, r.cy(), label, pal.muted, w + 2.0);
                p.text(
                    Face::Ui,
                    13.5,
                    r.x + 14.0,
                    r.cy(),
                    chat.question.field.text(),
                    pal.muted,
                    (x - r.x - 44.0).max(0.0),
                );
                return;
            }
            Send::Arrow(hit) => {
                let b = Rect::new(right - 28.0, r.cy() - 14.0, 28.0, 28.0);
                let target = Self::target(*hit);
                let typed = !chat.question.field.text().trim().is_empty();
                let hot = self.hover == Some(target);
                let (fill, ink) = match (typed, hot) {
                    (true, _) => (pal.accent, pal.on_accent),
                    (false, true) => (pal.hover, pal.text),
                    _ => (look::quiet_fill(pal, pal.page), pal.muted),
                };
                look::round_icon(p, b, fill, look::ARROW_UP, 14.0, ink);
                if focus_target == Some(*hit) {
                    draw_ring(p, pal, b, 14.0);
                }
                hits.push((b, target));
                right = b.x - 6.0;
            }
            Send::Buttons(buttons) => {
                for (label, hit) in buttons.iter().rev() {
                    let w = p.measure(Face::Semibold, 12.0, label) + 22.0;
                    let b = Rect::new(right - w, r.cy() - 14.0, w, 28.0);
                    let target = Self::target(*hit);
                    let hot = self.hover == Some(target);
                    p.rbox(b, 14.0, if hot { pal.hover } else { look::quiet_fill(pal, pal.page) });
                    p.text_center(Face::Semibold, 12.0, b, label, pal.text);
                    if focus_target == Some(*hit) {
                        draw_ring(p, pal, b, 14.0);
                    }
                    hits.push((b, target));
                    right = b.x - 6.0;
                }
            }
        }
        let text = Rect::new(r.x + 14.0, r.y + 8.0, (right - r.x - 14.0).max(0.0), r.h - 16.0);
        let colors = FieldColors { text: pal.text, placeholder: pal.faint, selection: pal.selection, caret: pal.text };
        chat.question.field.draw(p, text, Face::Ui, 13.5, &colors, placeholder, focus, focus);
        chat.question.hit = crate::fieldmouse::hit(p, text, 13.5);
        if focus_target == Some(Hit::Field) {
            draw_ring(p, pal, r, 10.0);
        }
        hits.push((Rect::new(r.x, r.y, (right - r.x).max(0.0), r.h), Self::target(Hit::Field)));
    }

    /// One question's "Other" free-text box inside an all-on-one-card form.
    #[allow(clippy::too_many_arguments)]
    fn form_field(
        &self,
        p: &mut Painter,
        chat: &mut Chat,
        hits: &mut Vec<(Rect, Target)>,
        r: Rect,
        qi: usize,
        placeholder: &str,
        missing: bool,
    ) {
        let pal = self.pal;
        let edge = look::edge(pal);
        let focus = chat.question.focus && chat.question.form.active_field == Some(qi) && self.focused;
        let border = if focus {
            mix(edge, pal.text, 0.45)
        } else if missing {
            pal.warn
        } else {
            edge
        };
        p.frame(r, 10.0, pal.page, border);
        let text = Rect::new(r.x + 14.0, r.y + 8.0, (r.w - 28.0).max(0.0), r.h - 16.0);
        let colors = FieldColors { text: pal.text, placeholder: pal.faint, selection: pal.selection, caret: pal.text };
        if let Some(field) = chat.question.form.fields.get_mut(qi) {
            field.draw(p, text, Face::Ui, 13.5, &colors, placeholder, focus, focus);
            let hit = crate::fieldmouse::hit(p, text, 13.5);
            if let Some(slot) = chat.question.form.hits.get_mut(qi) {
                *slot = hit;
            }
        }
        if chat.question.focus_target == Some(Hit::FormField(qi)) {
            draw_ring(p, pal, r, 10.0);
        }
        hits.push((r, Self::target(Hit::FormField(qi))));
    }

    /// Pinned footer for an all-on-one-card form: utility actions + primary "Submit answers" pill.
    #[allow(clippy::too_many_arguments)]
    fn form_foot(
        &self,
        p: &mut Painter,
        hits: &mut Vec<(Rect, Target)>,
        r: Rect,
        submit: bool,
        left: &[(&str, Hit)],
        text: &str,
        right: &[(&str, Hit)],
        focus_target: Option<Hit>,
    ) {
        let pal = self.pal;
        let cy = r.cy();
        let mut end = r.right();
        if submit {
            let label = "Submit answers";
            let bw = p.measure(Face::Semibold, 12.5, label) + 28.0;
            let b = Rect::new(end - bw, cy - 15.0, bw, 30.0);
            let target = Self::target(Hit::Submit);
            let hot = self.hover == Some(target);
            let fill = if hot { mix(pal.accent, pal.text, 0.12) } else { pal.accent };
            p.rbox(b, 15.0, fill);
            p.text_center(Face::Semibold, 12.5, b, label, pal.on_accent);
            if focus_target == Some(Hit::Submit) {
                draw_ring(p, pal, b, 15.0);
            }
            hits.push((b, target));
            end = b.x - 8.0;
        } else {
            end += 8.0;
        }
        for (label, hit) in right.iter().rev() {
            end -= self.plain_focused(p, hits, end, cy, label, *hit, false, focus_target) + 2.0;
        }
        let mut x = r.x - 8.0;
        for (label, hit) in left {
            let w = p.measure(Face::Semibold, 12.5, label) + 16.0;
            if x + w > end {
                break;
            }
            self.plain_focused(p, hits, x + w, cy, label, *hit, true, focus_target);
            x += w + 2.0;
        }
        if !text.is_empty() {
            let tx = x + 8.0;
            let room = (end - tx - 8.0).max(0.0);
            if room >= p.measure(Face::Ui, 12.0, text) {
                p.text(Face::Ui, 12.0, tx, cy, text, pal.muted, room);
            } else if text == SCROLL_HINT && room >= p.measure(Face::Ui, 12.0, "Scroll ▾") {
                p.text(Face::Ui, 12.0, tx, cy, "Scroll ▾", pal.muted, room);
            }
        }
    }

    /// The foot: plain buttons at the left, a word of the card's own, and "Open terminal" and
    /// what Esc does at the right.
    #[allow(clippy::too_many_arguments)] // drawing call: a place plus what to draw there
    pub(super) fn foot(
        &self,
        p: &mut Painter,
        hits: &mut Vec<(Rect, Target)>,
        r: Rect,
        left: &[(&str, Hit)],
        text: &str,
        right: &[(&str, Hit)],
    ) {
        self.foot_focused(p, hits, r, left, (text, false), right, None);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn foot_focused(
        &self,
        p: &mut Painter,
        hits: &mut Vec<(Rect, Target)>,
        r: Rect,
        left: &[(&str, Hit)],
        (text, warn): (&str, bool),
        right: &[(&str, Hit)],
        focus_target: Option<Hit>,
    ) {
        let cy = r.cy();
        let mut end = r.right() + 8.0;
        for (label, hit) in right.iter().rev() {
            end -= self.plain_focused(p, hits, end, cy, label, *hit, false, focus_target) + 2.0;
        }
        let mut x = r.x - 8.0;
        for (label, hit) in left {
            let w = p.measure(Face::Semibold, 12.5, label) + 16.0;
            if x + w > end {
                break;
            }
            self.plain_focused(p, hits, x + w, cy, label, *hit, true, focus_target);
            x += w + 2.0;
        }
        if !text.is_empty() {
            let x = x + 8.0;
            let ink = if warn { self.pal.warn } else { self.pal.muted };
            p.text(Face::Ui, 12.0, x, cy, text, ink, (end - x - 8.0).max(0.0));
        }
    }

    /// Bounded scrolling well for commands, diffs or file lists, with a scrollbar and "Show all"
    /// / "Show less" bar when the content overflows.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn well(
        &self,
        p: &mut Painter,
        chat: &mut Chat,
        hits: &mut Vec<(Rect, Target)>,
        r: Rect,
        lines: &[WellLine],
        content_h: f32,
        viewport_h: f32,
        overflow: bool,
        colours: look::Diff,
    ) {
        let pal = self.pal;
        let ground = if pal.dark { pal.field } else { pal.bar };
        let edge = look::edge(pal);
        let measured = p.measure(Face::Mono, MONO_SIZE, "MMMMMMMMMM") / 10.0;
        if (measured - chat.question.well_mono).abs() > 0.05 {
            chat.question.well_mono = measured;
            chat.question.relayout = true;
        }
        let well_over = (content_h - viewport_h).max(0.0).floor();
        chat.question.well_scroll = chat.question.well_scroll.clamp(0.0, well_over);
        chat.question.well_rect = Some(r);
        chat.question.well_over = well_over;
        let scroll = chat.question.well_scroll;

        p.frame(r, 8.0, ground, edge);
        let ink = colours.on(ground);
        let text_view =
            Rect::new(r.x + 1.0, r.y + WELL_PAD_Y, (r.w - 2.0).max(0.0), (viewport_h - 2.0 * WELL_PAD_Y).max(0.0));
        let clip = p.clip(text_view);
        let text_x = r.x + WELL_PAD_X;
        let text_w = (r.w - 2.0 * WELL_PAD_X - if well_over > 0.5 { 8.0 } else { 0.0 }).max(24.0);
        let first_line = (scroll / WELL_LINE).floor().max(0.0) as usize;
        let visible_lines = (text_view.h / WELL_LINE).ceil() as usize + 2;
        let end_line = (first_line + visible_lines).min(lines.len());
        for (i, line) in lines[first_line..end_line].iter().enumerate() {
            let idx = first_line + i;
            let top = r.y + WELL_PAD_Y + idx as f32 * WELL_LINE - scroll;
            let cy = top + WELL_LINE / 2.0;
            let tone = match line.tone {
                Some(WellTone::Add) => Some(ink.add),
                Some(WellTone::Del) => Some(ink.del),
                None => None,
            };
            if let Some(tone) = tone {
                let row = Rect::new(r.x + 1.0, top, (r.w - 2.0).max(0.0), WELL_LINE);
                p.fill(row, mix(ground, tone, if pal.dark { 0.17 } else { 0.13 }));
            }
            p.text(Face::Mono, MONO_SIZE, text_x, cy, &line.text, pal.text, text_w);
        }
        p.restore(clip);

        if well_over > 0.5 {
            let track = Rect::new(r.right() - 6.0, r.y + 6.0, 3.0, (viewport_h - 12.0).max(0.0));
            if let Some(thumb) = thumb_rect(track, viewport_h, well_over, scroll) {
                p.rbox(thumb, 1.5, pal.thumb);
            }
        }

        if overflow {
            let bar_y = r.y + viewport_h;
            p.fill(Rect::new(r.x + 1.0, bar_y, (r.w - 2.0).max(0.0), p.px()), edge);
            let bar = Rect::new(r.x + WELL_PAD_X, bar_y, (r.w - 2.0 * WELL_PAD_X).max(20.0), WELL_BAR_H);
            let toggle_label = if chat.question.well_expanded { "Show less" } else { "Show all" };
            let btn_w = (p.measure(Face::Semibold, 11.5, toggle_label) + 14.0).min(bar.w);
            let btn = Rect::new(bar.right() - btn_w, bar.y + 3.0, btn_w, WELL_BAR_H - 6.0);
            let target = Self::target(Hit::ToggleWell);
            let hot = self.hover == Some(target);
            if hot {
                p.rbox(btn, 5.0, pal.hover);
            }
            p.text_center(Face::Semibold, 11.5, btn, toggle_label, if hot { pal.text } else { pal.accent });
            if chat.question.focus_target == Some(Hit::ToggleWell) {
                draw_ring(p, pal, btn, 5.0);
            }
            hits.push((btn, target));

            let info_w = (btn.x - bar.x - 8.0).max(0.0);
            if info_w > 40.0 {
                let info = if well_over > 0.5 {
                    format!("{} lines · scroll to read all", lines.len())
                } else {
                    format!("{} lines", lines.len())
                };
                p.text(Face::Ui, 11.5, bar.x, bar.cy(), &info, pal.muted, info_w);
            }
        }
    }

    /// Draws a card from its parts, inside the card's box. A card taller than its box scrolls
    /// (the wheel over it), with its foot kept at the bottom; nothing outside what shows takes a
    /// click.
    pub(super) fn parts(
        &self,
        p: &mut Painter,
        chat: &mut Chat,
        r: Rect,
        parts: &[Part],
        hits: &mut Vec<(Rect, Target)>,
    ) {
        let pal = self.pal;
        let density = chat.question.density;
        // The preview follows the pointer over the options (and stays when it leaves them).
        match self.hover {
            Some(Target::Chat(Control::Question(Hit::Option(at)))) => {
                chat.question.previews.hover(at);
            }
            Some(Target::Chat(Control::Question(Hit::FormOption(qi, at)))) => {
                chat.question.previews.hover_for(qi, at);
            }
            _ => {}
        }
        let colours = chat.question.colours.unwrap_or_else(|| look::Diff::fallback(pal));
        let (x, w) = (r.x + INSET, (r.w - 2.0 * INSET).max(1.0));
        let over = (height(parts, density) - r.h).max(0.0).floor();
        let scroll = chat.question.scroll_parts(over);
        // A card kept as tall as its tallest part (`place`) keeps its foot at the bottom too.
        let spare = r.h - height(parts, density) > 0.5;
        let last_foot_h = match parts.last() {
            Some(Part::Foot { .. }) => Some(FOOT),
            Some(Part::FormFoot { .. }) => Some(FORM_FOOT),
            _ => None,
        };
        let pinned = (over > 0.0 || spare) && last_foot_h.is_some();
        let foot_h = last_foot_h.unwrap_or(FOOT);
        let foot_y = r.bottom() - (INSET - 6.0) - foot_h;
        let body = if pinned { Rect::new(r.x, r.y, r.w, (foot_y - 6.0 - r.y).max(0.0)) } else { r };
        chat.question.body_h = body.h;
        chat.question.form.spans.fill((0.0, 0.0));
        chat.question.previews.clear_hits();
        let clip = p.clip(body);
        let first = hits.len();
        let body_start = r.y + INSET;
        let mut y = body_start - scroll;
        let shown = if pinned { &parts[..parts.len() - 1] } else { parts };
        let mut below = false;
        let mut active_q: Option<usize> = None;
        for part in shown {
            let h = part.height(density);
            let span_top = y - body_start + scroll;
            match part {
                Part::Well { overflow: true, .. } => {
                    chat.question.push_focus_stop(Hit::ToggleWell, Some((span_top, span_top + h)));
                }
                Part::Choices { rows, enabled: true, .. } => {
                    let mut ry = span_top;
                    for choice in rows {
                        let ch = choice_height(choice, density);
                        chat.question.push_focus_stop(choice.hit, Some((ry, ry + ch)));
                        ry += ch;
                    }
                }
                Part::Field { send, .. } => {
                    if !matches!(send, Send::Pending) {
                        chat.question.push_focus_stop(Hit::Field, Some((span_top, span_top + FIELD_ROW)));
                    }
                    match send {
                        Send::Pending => {}
                        Send::Arrow(hit) => {
                            chat.question.push_focus_stop(*hit, Some((span_top, span_top + FIELD_ROW)));
                        }
                        Send::Buttons(buttons) => {
                            for (_, hit) in buttons {
                                chat.question.push_focus_stop(*hit, Some((span_top, span_top + FIELD_ROW)));
                            }
                        }
                    }
                }
                Part::FormField { question, .. } => {
                    chat.question.push_focus_stop(Hit::FormField(*question), Some((span_top, span_top + FIELD_ROW)));
                }
                Part::Buttons(buttons) => {
                    for (_, hit, _) in buttons {
                        chat.question.push_focus_stop(*hit, Some((span_top, span_top + FIELD_ROW)));
                    }
                }
                Part::Foot { left, right, .. } => {
                    for (_, hit) in left.iter().chain(right.iter()) {
                        chat.question.push_focus_stop(*hit, Some((span_top, span_top + FOOT)));
                    }
                }
                Part::FormFoot { submit, left, right, .. } => {
                    for (_, hit) in left.iter().chain(right.iter()) {
                        chat.question.push_focus_stop(*hit, Some((span_top, span_top + FORM_FOOT)));
                    }
                    if *submit {
                        chat.question.push_focus_stop(Hit::Submit, Some((span_top, span_top + FORM_FOOT)));
                    }
                }
                _ => {}
            }
            if let Part::QuestionHead { index, .. } = part {
                active_q = Some(*index);
                if let Some(span) = chat.question.form.spans.get_mut(*index) {
                    *span = (span_top, span_top + h);
                }
            } else if let Some(qi) = active_q
                && matches!(part, Part::Choices { .. } | Part::Preview(_) | Part::FormField { .. })
                && let Some(span) = chat.question.form.spans.get_mut(qi)
            {
                span.1 = span_top + h;
            }
            if matches!(part, Part::Choices { .. }) && y + h > body.bottom() + 0.5 {
                below = true;
            }
            if y < body.bottom() && y + h > body.y {
                self.part(p, chat, hits, Rect::new(x, y, w, h), part, density, colours);
            }
            y += h;
        }
        p.restore(clip);
        clip_hits(hits, first, body);
        chat.question.previews.clip_hits(body);
        chat.question.well_rect = chat.question.well_rect.and_then(|w| clip_rect(w, body));
        if pinned {
            // The foot stays in view over the scrolled parts, with a hairline and the scroll's
            // place along the card's right edge.
            if over > 0.0 {
                let edge = look::edge(pal);
                p.fill(Rect::new(r.x + INSET, foot_y - 6.0, w, p.px()), edge);
                let track = Rect::new(r.right() - 7.0, body.y + 10.0, 3.0, (body.h - 20.0).max(0.0));
                let thumb_h = (track.h * body.h / (body.h + over)).clamp(16.0_f32.min(track.h), track.h);
                let thumb_y = track.y + (track.h - thumb_h) * (scroll / over);
                p.rbox(Rect::new(track.x, thumb_y, track.w, thumb_h), 1.5, pal.thumb);
            }
            if let Some(part) = parts.last() {
                match part {
                    Part::Foot { left, right, .. } => {
                        for (_, hit) in left.iter().chain(right.iter()) {
                            chat.question.push_focus_stop(*hit, None);
                        }
                    }
                    Part::FormFoot { submit, left, right, .. } => {
                        for (_, hit) in left.iter().chain(right.iter()) {
                            chat.question.push_focus_stop(*hit, None);
                        }
                        if *submit {
                            chat.question.push_focus_stop(Hit::Submit, None);
                        }
                    }
                    _ => {}
                }
                let foot = Rect::new(x, foot_y, w, foot_h);
                let hint;
                let part = match part {
                    Part::Foot { left, text, right } if below && text.is_empty() => {
                        hint = Part::Foot { left: left.clone(), text: SCROLL_HINT, right: right.clone() };
                        &hint
                    }
                    Part::FormFoot { submit, left, text, right } if below && text.is_empty() => {
                        hint = Part::FormFoot {
                            submit: *submit,
                            left: left.clone(),
                            text: SCROLL_HINT,
                            right: right.clone(),
                        };
                        &hint
                    }
                    part => part,
                };
                self.part(p, chat, hits, foot, part, density, colours);
            }
        }
    }

    /// One part of a card in its place.
    #[allow(clippy::too_many_arguments)] // drawing call: a place plus what to draw there
    fn part(
        &self,
        p: &mut Painter,
        chat: &mut Chat,
        hits: &mut Vec<(Rect, Target)>,
        at: Rect,
        part: &Part,
        density: Density,
        colours: look::Diff,
    ) {
        let pal = self.pal;
        let (x, y, w, h) = (at.x, at.y, at.w, at.h);
        match part {
            Part::Head { chip, title, icon, note, close } => {
                self.head(p, hits, Rect::new(x, y, w, HEAD), chip, (title, icon), note, *close);
            }
            Part::Subagent(name) => {
                draw_subagent_badge(p, pal, Rect::new(x, y, w, SUBAGENT_H), name);
            }
            Part::Ask { text, size, line, total, lines } => {
                let shown = (*lines as f32 * line).ceil() + 1.0;
                let clip = p.clip(Rect::new(x, y, w, shown));
                if crate::view::working::spinner_row(text) {
                    // A row the CLI animates keeps its glyph in a fixed slot.
                    crate::view::working::draw_line(p, *size, x, y + shown / 2.0, text, pal.text, w);
                } else {
                    ask_layout(text, pal, p.scale, w, *size).draw(p, x, y, None, pal);
                }
                p.restore(clip);
                if lines < total {
                    p.text(Face::Ui, 12.0, x, y + shown + CUT_ROW / 2.0, CUT_NOTE, pal.muted, w);
                }
            }
            Part::QuestionHead { index, header, text, size, line, total, lines, multi_select, missing } => {
                let mut top = y;
                if *index > 0 {
                    p.fill(Rect::new(x, top + 4.0, w, p.px()), look::edge(pal));
                    top += QUESTION_DIV_GAP;
                }
                if !header.is_empty() || *multi_select || *missing {
                    let mut mx = x;
                    let cy = top + QUESTION_META_H / 2.0;
                    if !header.is_empty() {
                        let ground = look::raised(pal);
                        let tint = mix(ground, pal.text, 0.09);
                        let cw = (p.measure(Face::Semibold, 11.0, header) + 14.0).min(w);
                        let pill = Rect::new(mx, top + 1.0, cw, QUESTION_META_H - 2.0);
                        p.rbox(pill, pill.h / 2.0, tint);
                        p.text(Face::Semibold, 11.0, pill.x + 7.0, pill.cy(), header, pal.muted, (cw - 12.0).max(0.0));
                        mx += cw + 8.0;
                    }
                    if *multi_select {
                        let note = "Select one or more";
                        let nw = p.measure(Face::Ui, 11.5, note);
                        p.text(Face::Ui, 11.5, mx, cy, note, pal.muted, (x + w - mx).max(0.0));
                        mx += nw + 8.0;
                    }
                    if *missing {
                        let req = "Required";
                        let rw = p.measure(Face::Semibold, 11.0, req);
                        if x + w - rw >= mx {
                            p.text(Face::Semibold, 11.0, x + w - rw, cy, req, pal.warn, rw + 2.0);
                        }
                    }
                    top += QUESTION_META_H + 4.0;
                }
                let shown = (*lines as f32 * line).ceil() + 1.0;
                let clip = p.clip(Rect::new(x, top, w, shown));
                ask_layout(text, pal, p.scale, w, *size).draw(p, x, top, None, pal);
                p.restore(clip);
                if lines < total {
                    p.text(Face::Ui, 12.0, x, top + shown + CUT_ROW / 2.0, CUT_NOTE, pal.muted, w);
                }
            }
            Part::Rows(rows) => {
                for (i, row) in rows.iter().enumerate() {
                    let cy = y + TEXT_ROW * (i as f32 + 0.5);
                    copied_row(p, Face::Ui, 13.5, x, cy, row, look::soft(pal), w);
                }
            }
            Part::Warning(rows) => {
                for (i, row) in rows.iter().enumerate() {
                    let cy = y + TEXT_ROW * (i as f32 + 0.5);
                    copied_row(p, Face::Semibold, 13.5, x, cy, row, pal.warn, w);
                }
            }
            Part::Well { lines, content_h, viewport_h, overflow } => {
                self.well(
                    p,
                    chat,
                    hits,
                    Rect::new(x, y, w, h - WELL_GAP),
                    lines,
                    *content_h,
                    *viewport_h,
                    *overflow,
                    colours,
                );
            }
            Part::Panel { rows, more } => {
                for (i, row) in rows.iter().enumerate() {
                    let cy = y + PANEL_ROW * (i as f32 + 0.5);
                    match screens::usage_bar(row) {
                        Some((percent, label)) => {
                            let label_w = p.measure(Face::Ui, 11.0, label);
                            let track_w = (w - label_w - 10.0).clamp(0.0, BAR_W);
                            let track = Rect::new(x, cy - 3.0, track_w, 6.0);
                            p.rbox(track, 3.0, pal.bar);
                            let filled = (track_w * f32::from(percent) / 100.0).round();
                            if filled > 0.0 {
                                p.rbox(Rect::new(track.x, track.y, filled.max(6.0), track.h), 3.0, pal.accent);
                            }
                            p.text(Face::Ui, 11.0, track.right() + 10.0, cy, label, pal.text, label_w + 2.0);
                        }
                        None => copied_row(p, Face::Mono, 11.0, x, cy, row, pal.muted, w),
                    }
                }
                if *more > 0 {
                    let cy = y + PANEL_ROW * (rows.len() as f32 + 0.5);
                    p.text(Face::Ui, 11.0, x, cy, &format!("{more} more rows in the terminal"), pal.muted, w);
                }
            }
            Part::Choices { rows, enabled, side: None, kind, missing } => {
                self.choices(p, hits, x, y, w, rows, *enabled, density, *kind, *missing, chat.question.focus_target);
            }
            Part::Choices { rows, enabled, side: Some(size), kind, missing } => {
                let list_w = (w - size.w - preview::GAP).max(1.0);
                self.choices(
                    p,
                    hits,
                    x,
                    y,
                    list_w,
                    rows,
                    *enabled,
                    density,
                    *kind,
                    *missing,
                    chat.question.focus_target,
                );
                self.preview(p, chat, hits, Rect::new(x + list_w + preview::GAP, y, size.w, size.h()), size);
            }
            Part::Preview(size) => self.preview(p, chat, hits, Rect::new(x, y, w, size.h()), size),
            Part::Tabs(tabs) => self.tabs(p, hits, Rect::new(x, y, w, TABS_ROW), tabs),
            Part::Answers(rows) => {
                let mut top = y;
                for (question, answer, given) in rows {
                    p.text(Face::Ui, 12.5, x, top + TEXT_ROW / 2.0, question, pal.muted, w);
                    let ink = if *given { pal.text } else { pal.warn };
                    let arrow = "→ ";
                    let aw = p.measure(Face::Ui, 13.5, arrow);
                    p.text(Face::Ui, 13.5, x, top + TEXT_ROW * 1.5, arrow, pal.muted, aw + 1.0);
                    p.text(Face::Semibold, 13.5, x + aw, top + TEXT_ROW * 1.5, answer, ink, (w - aw).max(0.0));
                    top += 2.0 * TEXT_ROW + 6.0;
                }
            }
            Part::Buttons(buttons) => {
                let mut right = x + w;
                let cy = y + FIELD_ROW / 2.0;
                for (label, hit, primary) in buttons.iter().rev() {
                    let bw = p.measure(Face::Semibold, 12.5, label) + 28.0;
                    let b = Rect::new(right - bw, cy - 15.0, bw, 30.0);
                    let target = Self::target(*hit);
                    let hot = self.hover == Some(target);
                    let (fill, ink) = match (primary, hot) {
                        (true, false) => (pal.accent, pal.on_accent),
                        (true, true) => (mix(pal.accent, pal.text, 0.12), pal.on_accent),
                        (false, true) => (pal.hover, pal.text),
                        (false, false) => (look::quiet_fill(pal, pal.page), pal.text),
                    };
                    p.rbox(b, 15.0, fill);
                    p.text_center(Face::Semibold, 12.5, b, label, ink);
                    if chat.question.focus_target == Some(*hit) {
                        draw_ring(p, pal, b, 15.0);
                    }
                    hits.push((b, target));
                    right = b.x - 8.0;
                }
            }
            Part::Field { placeholder, send } => {
                self.field(p, chat, hits, Rect::new(x, y, w, FIELD_ROW), placeholder, send);
            }
            Part::FormField { question, placeholder, missing } => {
                self.form_field(p, chat, hits, Rect::new(x, y, w, FIELD_ROW), *question, placeholder, *missing);
            }
            Part::Status { text, warn } => {
                let ink = if *warn { pal.warn } else { pal.muted };
                p.text(Face::Ui, 12.0, x, y + STATUS_ROW / 2.0 - 2.0, text, ink, w);
            }
            Part::Foot { left, text, right } => {
                let warn = chat.question.error == Some(*text);
                self.foot_focused(
                    p,
                    hits,
                    Rect::new(x, y, w, FOOT),
                    left,
                    (text, warn),
                    right,
                    chat.question.focus_target,
                );
            }
            Part::FormFoot { submit, left, text, right } => {
                self.form_foot(
                    p,
                    hits,
                    Rect::new(x, y, w, FORM_FOOT),
                    *submit,
                    left,
                    text,
                    right,
                    chat.question.focus_target,
                );
            }
        }
    }
}

/// Intersects `r` with `shown`, returning `None` when wholly outside.
pub(super) fn clip_rect(r: Rect, shown: Rect) -> Option<Rect> {
    let (x0, y0) = (r.x.max(shown.x), r.y.max(shown.y));
    let (x1, y1) = (r.right().min(shown.right()), r.bottom().min(shown.bottom()));
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// Every hit pushed since `first` takes clicks only where it shows inside `shown`: one wholly
/// outside goes.
pub(super) fn clip_hits(hits: &mut Vec<(Rect, Target)>, first: usize, shown: Rect) {
    let mut at = first;
    while at < hits.len() {
        if let Some(clipped) = clip_rect(hits[at].0, shown) {
            hits[at].0 = clipped;
            at += 1;
        } else {
            hits.remove(at);
        }
    }
}

/// Fits a panel's rows to the room its card got: the rows from its top, and how many are left
/// to the terminal.
pub(super) fn fit_panel(parts: &mut [Part], room: f32, density: Density) {
    let over = height(parts, density) - room;
    if over <= 0.0 {
        return;
    }
    for part in parts {
        if let Part::Panel { rows, more } = part {
            let cut = ((over / PANEL_ROW).ceil() as usize + 1).min(rows.len().saturating_sub(1));
            *more = cut;
            rows.truncate(rows.len() - cut);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::demo::Transcript;
    use crate::view::chat::readme_shots::{self as shots, Size};

    const WINDOW: Size = Size { w: 1100.0, h: 820.0, scale: 1.0 };

    #[test]
    fn a_wells_lines_break_by_their_cells_and_between_whole_characters() {
        use unicode_segmentation::UnicodeSegmentation;
        let lines = |text: &str| -> Vec<String> {
            wrap_well_lines(&[text.to_owned()], 200.0, 10.0).into_iter().map(|l| l.text).collect()
        };
        for piece in
            ["漢", "e\u{301}", "\u{1f44d}\u{1f3fd}", "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}", "\u{2764}\u{fe0f}"]
        {
            let text = format!("x{}", piece.repeat(50));
            let lines = lines(&text);
            assert_eq!(lines.concat(), text);
            for line in &lines {
                assert!(mdshared_term::str_width(line) <= 20, "{}", line.escape_unicode());
                assert!(line.graphemes(true).all(|g| g == piece || g == "x"), "{}", line.escape_unicode());
            }
        }
        // Narrow text breaks where it did: at a blank or a slash in the row's second half.
        assert_eq!(lines("cargo test --locked -p app/one"), ["cargo test --locked ", "-p app/one"]);
        assert_eq!(lines("abcdefghijklmno/pqrstuvwx"), ["abcdefghijklmno/", "pqrstuvwx"]);
        assert_eq!(lines("abc defghijklmnopqrstuvwx"), ["abc defghijklmnopqrs", "tuvwx"]);
        assert_eq!(lines("漢漢漢漢漢漢 漢漢漢漢漢漢"), ["漢漢漢漢漢漢 ", "漢漢漢漢漢漢"]);
    }

    #[test]
    fn fast_clicks_and_validation_share_a_fixed_screen_card() {
        use screens::recorded::{CC346_MOVED, CC346_MULTI, CC346_TICKED, recorded};
        let demo = Transcript::new_showcase(None).unwrap();
        for scale in [1.0, 1.5] {
            let size = Size { scale, ..WINDOW };
            let (mut st, id) = shots::chat_window(true, &demo);
            shots::running(&mut st, id, "Waiting for your answer");
            let t = shots::show(&mut st, id, CC346_MULTI, Instant::now() + Duration::from_secs(1));
            let mut anim = mdshared_ui::anim::Animator::new();
            // The first paint reports the window's DPI to the next layout.
            let mut bmp = shots::frame_at(&mut st, &mut anim, t, size);
            let mut gfx = mdshared_ui::gfx::Gfx::new();
            shots::frame_onto(&mut st, &mut anim, t, size, &mut gfx, &mut bmp);
            let rect = chat(&mut st, id).question.rect;
            let plum = CC346_TICKED.replace("> 2.", "  2.").replace("  3.", "> 3.");
            let both = plum.replace("[ ] Plum", "[√] Plum");
            for (ms, screen) in [
                (0, None),
                (20, None),
                (45, None),
                (60, Some(CC346_MOVED)),
                (85, Some(CC346_TICKED)),
                (110, Some(plum.as_str())),
                (150, Some(both.as_str())),
                (180, None),
                (500, None),
            ] {
                let now = t + ARM_DELAY + Duration::from_millis(ms);
                let tab = shots::tab(&mut st, id);
                if ms == 20 || ms == 45 {
                    assert!(press(tab, now, Hit::Option(if ms == 20 { 1 } else { 2 })));
                }
                if let Some(screen) = screen {
                    tab.term.screen = recorded(screen);
                    tab.pane.as_mut().unwrap().chat.output(now, true, false);
                }
                if ms == 180 {
                    tab.pane.as_mut().unwrap().chat.question.field.set_text("123 Pear");
                    assert!(press(tab, now, Hit::Answer));
                }
                if ms == 500 {
                    assert!(press(tab, now - SENDING_DELAY, Hit::Option(0)));
                    assert!(press(tab, now, Hit::Answer));
                }
                advance(tab, now, true);
                shots::frame_onto(&mut st, &mut anim, now, size, &mut gfx, &mut bmp);
                let card = &chat(&mut st, id).question;
                assert_eq!(card.rect, rect, "{ms} ms");
                let parts = card.laid.as_ref().unwrap();
                assert!(!parts.iter().any(|p| matches!(p, Part::Status { .. })));
                let expected = if ms >= 180 { DIGIT_FIRST } else { "" };
                assert!(matches!(parts.last(), Some(Part::Foot { text, .. }) if *text == expected), "{ms} ms");
                assert!(
                    parts.iter().any(|p| matches!(p, Part::Choices { rows, .. }
                    if rows[1].on == (ms >= 20) && rows[2].on == (ms >= 45))),
                    "{ms} ms"
                );
            }
        }
    }

    #[test]
    fn a_screen_toggle_stays_checked_and_still_through_navigation_and_acknowledgement() {
        use mdshared_ui::gfx::Gfx;
        use screens::recorded::{CC346_MOVED, CC346_MULTI, CC346_TICKED, recorded};
        let demo = Transcript::new_showcase(None).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting for your answer");
        let t = shots::show(&mut st, id, CC346_MULTI, Instant::now() + Duration::from_secs(1));
        let mut anim = mdshared_ui::anim::Animator::new();
        let mut bmp = shots::frame_at(&mut st, &mut anim, t, WINDOW);
        let mut gfx = Gfx::new();
        let area = st.session_view.area;
        let pal = *st.pal();
        let start = t + ARM_DELAY;
        let rect = chat(&mut st, id).question.rect;
        let generation = chat(&mut st, id).question.card_gen;
        for (ms, screen, checked, waiting) in [
            (0, None, false, false),
            (1, None, true, false),
            (17, Some(CC346_MOVED), true, false),
            (34, Some(CC346_TICKED), true, false),
            (50, None, false, false),
            (349, None, false, false),
            (350, None, false, true),
            (400, Some(CC346_MOVED), false, false),
        ] {
            let now = start + Duration::from_millis(ms);
            let tab = shots::tab(&mut st, id);
            if ms == 1 || ms == 50 {
                assert!(press(tab, now, Hit::Option(1)));
                assert_eq!(tab.pane.as_ref().unwrap().chat.question.deadline(), Some(now + SENDING_DELAY));
            }
            if let Some(screen) = screen {
                tab.term.screen = recorded(screen);
                tab.pane.as_mut().unwrap().chat.output(now, true, false);
            }
            advance(tab, now, true);
            st.hits.clear();
            st.layout_chat(area);
            st.draw_chat_with(&mut Painter::new(&mut bmp, &mut gfx, WINDOW.scale), area, &pal, now, true, true);
            let pane = shots::tab(&mut st, id).pane.as_ref().unwrap();
            let card = &pane.chat.question;
            assert_eq!((card.card_gen, card.rect), (generation, rect), "{ms} ms");
            assert!(!pane.ui.motion.card_entering(), "{ms} ms");
            let parts = card.laid.as_ref().unwrap();
            assert_eq!(labels(parts).len(), 3);
            assert!(parts.iter().any(|p| matches!(p, Part::Choices { rows, .. } if rows[1].on == checked)), "{ms} ms");
            assert_eq!(matches!(parts.last(), Some(Part::Foot { text, .. }) if *text == WAITING), waiting, "{ms} ms");
        }
        let tab = shots::tab(&mut st, id);
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [moves(0, 1, &tab.term.screen), vec![13], vec![13]]);
        tab.term.screen = recorded(&CC346_MULTI.replace("Which fruits", "Which other fruits"));
        let now = start + Duration::from_secs(1);
        advance(tab, now, true);
        st.layout_chat(area);
        st.draw_chat_with(&mut Painter::new(&mut bmp, &mut gfx, WINDOW.scale), area, &pal, now, true, true);
        assert!(shots::tab(&mut st, id).pane.as_ref().unwrap().ui.motion.card_entering());
    }

    #[test]
    fn a_queued_answer_locks_the_painted_field_and_unlocks_on_expiry() {
        let demo = Transcript::new_showcase(None).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting for your answer");
        let t = shots::show(&mut st, id, screens::recorded::CC346_MOVED, Instant::now() + Duration::from_secs(1));
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, t, WINDOW);
        let now = t + ARM_DELAY;
        let rect = chat(&mut st, id).question.rect;
        assert!(st.question_field_parts().is_some());
        assert!(press(shots::tab(&mut st, id), now, Hit::Option(1)));
        chat(&mut st, id).question.field.set_text("Kiwi");
        assert!(press(shots::tab(&mut st, id), now, Hit::Answer));
        assert!(st.question_field_parts().is_none(), "old pointer hit expires before repaint");
        for (time, editable) in [(now, false), (now + QUEUE_WAIT, true)] {
            advance(shots::tab(&mut st, id), time, true);
            shots::frame_at(&mut st, &mut anim, time, WINDOW);
            assert_eq!(st.question_field_parts().is_some(), editable);
            for hit in [Hit::Field, Hit::Answer] {
                assert_eq!(card_hits(&st).iter().any(|(_, h)| *h == hit), editable);
            }
            let card = &chat(&mut st, id).question;
            assert_eq!(card.rect, rect);
            assert_eq!(card.field.text(), "Kiwi");
        }
    }

    #[test]
    fn screen_actions_are_buttons_at_their_original_terminal_indices() {
        use screens::recorded::*;
        for (fixture, label) in
            [(ASK_MULTI, "Submit"), (MULTI_SUBMIT, "Submit"), (FORM_MULTI, "Next"), (ASK340_FORM, "Next")]
        {
            let menu = menu_shown(&recorded(fixture)).unwrap();
            let parts = super::menu(&Chat::default(), &menu, 700., 1.);
            assert_eq!(labels(&parts).len(), 3);
            assert!(parts.iter().any(|p| matches!(p, Part::Buttons(b) if b == &[(label, Hit::Option(4), true)])));
        }
        let demo = Transcript::new_showcase(None).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting for your answer");
        let t = shots::show(&mut st, id, CC346_TICKED, Instant::now() + Duration::from_secs(1));
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, t, WINDOW);
        let now = t + ARM_DELAY;
        let (button, hit) = card_hits(&st).into_iter().find(|(_, h)| *h == Hit::Option(4)).unwrap();
        assert!(button.w < 120. && inside(button, chat(&mut st, id).question.rect));
        let tab = shots::tab(&mut st, id);
        assert!(press(tab, now, hit));
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [moves(1, 4, &tab.term.screen)]);
        tab.term.screen = recorded(CC346_SUBMIT);
        tab.pane.as_mut().unwrap().chat.output(now, true, false);
        advance(tab, now, true);
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes.last().unwrap(), b"\r");
    }

    #[test]
    fn arrow_focus_and_enter_can_submit_even_an_empty_selection() {
        use screens::recorded::{CC346_MULTI, CC346_SUBMIT, recorded};
        let demo = Transcript::new_showcase(None).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting for your answer");
        let empty = CC346_SUBMIT.replace("[√] Pear", "[ ] Pear");
        let t = shots::show(&mut st, id, &empty, Instant::now() + Duration::from_secs(1));
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, t, WINDOW);
        let now = t + ARM_DELAY;
        let tab = shots::tab(&mut st, id);
        for _ in 0..4 {
            assert!(key(tab, now, &KeyName::Down, Mods::default(), None));
        }
        let card = &tab.pane.as_ref().unwrap().chat.question;
        assert_eq!(card.focus_target, Some(Hit::Option(4)));
        let appearance = card.appearance_gen;
        let rect = card.rect;
        assert!(key(tab, now, &KeyName::Enter, Mods::default(), None));
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes, [vec![13]]);
        let review = format!(
            "{}\n  Fruits:  Not answered\n\n  > 1. Submit answers\n    2. Cancel\n\n  ↑/↓ to navigate · ← to go back · enter to select · esc to cancel",
            CC346_MULTI.split("  Which fruits").next().unwrap()
        );
        tab.term.screen = recorded(&review);
        tab.pane.as_mut().unwrap().chat.output(now, true, false);
        advance(tab, now, true);
        shots::frame_at(&mut st, &mut anim, now, WINDOW);
        assert!(card_hits(&st).iter().any(|(_, h)| *h == Hit::ScreenSubmit));
        let card = &chat(&mut st, id).question;
        assert_eq!((card.appearance_gen, card.rect), (appearance, rect));
        assert!(card.is_cooling(now));
    }

    const BENCH: (&str, &str, &str) = (
        "Measure eviction before and after the change.",
        "I’ll run the eviction benchmark on this version, then on the one before it.",
        "cargo bench -p tiles --bench eviction",
    );

    fn window(then: (&str, &str, &str), screen: &str) -> (Transcript, crate::state::AppState, u64, Instant) {
        let demo = Transcript::new_showcase(Some(then)).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting");
        let later = shots::show(&mut st, id, screen, Instant::now() + Duration::from_secs(1));
        (demo, st, id, later)
    }

    fn chat(st: &mut crate::state::AppState, id: u64) -> &mut Chat {
        &mut shots::tab(st, id).pane.as_mut().unwrap().chat
    }

    fn labels(parts: &[Part]) -> Vec<(String, String)> {
        parts
            .iter()
            .find_map(|part| match part {
                Part::Choices { rows, .. } => Some(rows.iter().map(|c| (c.label.clone(), c.note.clone())).collect()),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_drag_on_the_painted_answer_ends_when_a_fieldless_card_replaces_it() {
        let (_demo, mut st, id, now) = window(("A question", "One choice first.", ""), shots::QUESTION);
        let mut anim = mdshared_ui::anim::Animator::new();
        chat(&mut st, id).question.field.set_text("one two three");
        shots::frame_at(&mut st, &mut anim, now, WINDOW);
        let armed = now + ARM_DELAY;
        let field = card_hits(&st).into_iter().find(|(_, h)| *h == Hit::Field).unwrap().0;
        assert!(st.field_press(field.x + 1.0, field.cy(), Default::default(), armed));
        assert_eq!(st.field_drag(field.right() - 1.0, field.cy(), armed), Some(true));
        assert_eq!(chat(&mut st, id).question.field.selected_text(), "one two three");
        let next = shots::show(&mut st, id, crate::view::chat::question::screens::recorded::BLOCKED_ONE, armed);
        shots::frame_at(&mut st, &mut anim, next, WINDOW);
        assert!(chat(&mut st, id).question.visible());
        assert!(!card_hits(&st).iter().any(|(_, hit)| *hit == Hit::Field));
        st.field_drag(field.x, field.cy(), next);
        assert_eq!(st.field_drag(field.right(), field.cy(), next), None, "the vanished field no longer owns the mouse");
    }

    /// The CLI's menu for a question has rows for "Type something." and "Chat about this"; the
    /// card showed them as choices and again as a field and a button. Each is there once.
    #[test]
    fn a_question_lists_its_options_once_with_the_field_and_chat_about_this_apart() {
        let then = ("Now add elevation tiles to the same cache.", "One choice first.", "");
        let (_demo, mut st, id, _) = window(then, shots::QUESTION);
        let pane = shots::tab(&mut st, id).pane.as_ref().unwrap();
        let parts = parts(&pane.chat, &pane.model, 700.0).expect("the question's card");
        // The CLI's own header, as the card's chip; Esc is the close button.
        assert!(matches!(&parts[0], Part::Head { chip, close: true, .. } if chip == "Elevation"), "{:?}", parts[0]);
        assert!(matches!(&parts[1], Part::Ask { text, .. } if text == "Where should the elevation tiles be cached?"));
        let choices = labels(&parts);
        assert_eq!(
            choices.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>(),
            ["Beside the map tiles (Recommended)", "In a folder of their own", "Only in memory"]
        );
        assert_eq!(choices[0].1, "One cache folder and one size limit for both kinds of tile.");
        // "Type something." is the field; "Chat about this" a button that presses its own row.
        assert!(parts.contains(&Part::Field { placeholder: "Something else…", send: Send::Arrow(Hit::Answer) }));
        let foot = parts.last().unwrap();
        assert_eq!(
            foot,
            &Part::Foot {
                left: vec![("Chat about this", Hit::Option(4))],
                text: "",
                right: vec![("Open terminal", Hit::Open), ("Esc to skip", Hit::Escape)],
            }
        );
    }

    /// The permission card showed the command from the transcript and again among the screen's
    /// rows, under two titles. Its title is the prompt's own first row, and the command is there
    /// once.
    #[test]
    fn a_permission_prompt_shows_the_command_once_under_the_prompts_own_title() {
        let (_demo, mut st, id, _) = window(BENCH, shots::PERMISSION);
        let pane = shots::tab(&mut st, id).pane.as_ref().unwrap();
        let parts = parts(&pane.chat, &pane.model, 700.0).expect("the permission card");
        assert!(matches!(&parts[0], Part::Head { title, chip, .. } if title == "Bash command" && chip.is_empty()));
        assert_eq!(parts[1], Part::Rows(vec!["Run the eviction benchmark".into()]));
        assert!(
            matches!(
                &parts[2],
                Part::Well { lines, overflow: false, .. }
                    if lines.len() == 1 && lines[0].text == "cargo bench -p tiles --bench eviction"
            ),
            "{:?}",
            parts[2]
        );
        let command = parts
            .iter()
            .map(|part| match part {
                Part::Rows(rows) => rows.iter().filter(|r| r.contains("cargo bench")).count(),
                Part::Well { lines, .. } => lines.iter().filter(|r| r.text.contains("cargo bench")).count(),
                Part::Head { title, .. } => usize::from(title.contains("cargo bench")),
                _ => 0,
            })
            .sum::<usize>();
        assert_eq!(command, 1, "the command is shown once");
        assert!(matches!(&parts[3], Part::Ask { text, .. } if text == "Do you want to proceed?"));
        // The choices in the CLI's exact words (without unused 1/2/3 keycaps).
        let choices = labels(&parts);
        assert_eq!(choices.len(), 4);
        assert_eq!(choices[0].0.as_str(), "Yes");
        assert_eq!(choices[3].0.as_str(), "No");
        assert!(choices[1].0.starts_with("Yes, and don't ask again for cargo bench commands in "));
    }

    /// A card that waits for an answer stands where the composer is, as wide as its box. The
    /// composer is not drawn and takes no click; its draft is kept and comes back with it.
    #[test]
    fn a_card_takes_the_composers_place_and_the_draft_comes_back_with_the_composer() {
        use crate::state::Target;
        let (_demo, mut st, id, later) = window(BENCH, shots::PERMISSION);
        chat(&mut st, id).editor.set("a draft to keep".into());
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        let composer = |st: &crate::state::AppState| {
            st.hits
                .iter()
                .filter(|(_, t)| matches!(t, Target::Chat(Control::Editor | Control::Send | Control::Attach)))
                .count()
        };
        let layout = chat(&mut st, id).layout;
        let card = chat(&mut st, id).question.rect;
        assert!(chat(&mut st, id).question.docked());
        assert_eq!(
            (card.x, card.w, card.bottom()),
            (layout.box_frame.x, layout.box_frame.w, layout.box_frame.bottom())
        );
        assert!(layout.conversation.bottom() <= card.y, "the conversation ends over the card");
        assert_eq!(composer(&st), 0, "the composer is not drawn under a card");
        let yes = Target::Chat(Control::Question(Hit::Option(0)));
        assert!(st.hits.iter().any(|(r, t)| *t == yes && card.contains(r.cx(), r.cy())));
        assert_eq!(chat(&mut st, id).editor.text, "a draft to keep");
        // The prompt is gone: the composer is back, with the draft.
        let idle = shots::show(&mut st, id, shots::IDLE, later + Duration::from_secs(1));
        shots::frame_at(&mut st, &mut anim, idle, WINDOW);
        assert!(!chat(&mut st, id).question.docked());
        assert_eq!(composer(&st), 3);
        assert_eq!(chat(&mut st, id).editor.text, "a draft to keep");
    }

    #[test]
    fn permission_rows_give_the_full_scope_of_a_grant_room_to_wrap() {
        for screen in [shots::PERMISSION, super::super::screens::recorded::PERM_AGENT_BASH] {
            let (_demo, mut st, id, later) = window(BENCH, screen);
            let size = Size { w: 500.0, h: 990.0, scale: 1.0 };
            let mut anim = mdshared_ui::anim::Animator::new();
            shots::frame_at(&mut st, &mut anim, later, size);
            shots::frame_at(&mut st, &mut anim, later + Duration::from_secs(1), size);
            let row = |i| st.hits.iter().find(|(_, t)| *t == Draw::target(Hit::Option(i))).unwrap().0;
            let (once, grant) = (row(0), row(1));
            let labels = labels_or_prompt(chat(&mut st, id));
            let full = ask_layout(&labels[1], &mdshared_ui::theme::DARK, 1.0, grant.w - 28.0, 13.5).height();
            assert!(
                full > ask_layout("Yes", &mdshared_ui::theme::DARK, 1.0, grant.w - 28.0, 13.5).height() * 1.5,
                "fixture should need a second line"
            );
            // Not "taller than Yes": with a compact font two lines can fit the one-line row.
            assert!(
                grant.h >= once.h && grant.h >= full + 8.0 - 0.01,
                "{}: {} px of text in {:?}",
                labels[1],
                full,
                grant
            );
        }
        fn labels_or_prompt(chat: &Chat) -> Vec<String> {
            chat.question
                .prompt
                .as_ref()
                .map(|p| p.choices.clone())
                .unwrap_or_else(|| chat.question.shown.as_ref().unwrap().choices.clone())
        }
    }

    #[test]
    fn an_unchanged_question_is_not_shaped_again_on_repaint() {
        let (_demo, mut st, _, later) = window(BENCH, shots::PERMISSION);
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        let before = SHAPES.with(|n| n.get());
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        assert_eq!(SHAPES.with(|n| n.get()), before);
    }

    /// A short window drops the descriptions, then lowers the choices, before the card is cut.
    #[test]
    fn a_short_window_makes_a_card_denser_before_it_cuts_it() {
        let choice = |n: usize| Choice {
            label: format!("Choice {n}"),
            wrapped: None,
            note_h: None,
            note: "What it means.".into(),
            hit: Hit::Option(n - 1),
            on: false,
        };
        let parts = vec![
            Part::Head { chip: "Size".into(), title: String::new(), icon: "", note: String::new(), close: true },
            ask("Which size?", 600.0, 15.5, 1.0),
            Part::Choices {
                rows: (1..=4).map(choice).collect(),
                enabled: true,
                side: None,
                kind: ChoiceKind::Plain,
                missing: false,
            },
            Part::Foot { left: Vec::new(), text: "", right: vec![("Open terminal", Hit::Open)] },
        ];
        let roomy = height(&parts, Density::Roomy);
        let plain = height(&parts, Density::Plain);
        let tight = height(&parts, Density::Tight);
        assert!(roomy > plain && plain > tight);
        let fitted = |room: f32| fit(&mut parts.clone(), room, false);
        assert_eq!(fitted(roomy), Density::Roomy);
        assert_eq!(fitted(roomy - 1.0), Density::Plain);
        assert_eq!(fitted(plain - 1.0), Density::Tight);
        assert_eq!(fitted(10.0), Density::Tight);
    }

    /// A long description is wrapped whole under its choice, at the width its list has, and the
    /// row grows to hold it (owner, 2026-12-04: descriptions ended in "…" with nothing showing
    /// the rest).
    #[test]
    fn a_choices_whole_description_is_shown_wrapped() {
        let choice = |note: &str| Choice {
            label: "Merge".into(),
            wrapped: None,
            note_h: None,
            note: note.into(),
            hit: Hit::Option(0),
            on: false,
        };
        let long = "Merge into 4 sections: Appearance · Uninstall & leftovers · Accounts · About, each with                     its own heading and the rows it holds today, in the order they are used.";
        let mut parts = vec![Part::Choices {
            rows: vec![choice("Short."), choice(long)],
            enabled: true,
            side: None,
            kind: ChoiceKind::Plain,
            missing: false,
        }];
        wrap_notes(&mut parts, 420.0, 1.0);
        let Part::Choices { rows, .. } = &parts[0] else { unreachable!() };
        let (short, long_h) = (rows[0].note_h.unwrap(), rows[1].note_h.unwrap());
        assert!(long_h >= 2.0 * short, "wrapped over lines: {short} {long_h}");
        // One line keeps the standard row, unless the font's line is taller than Segoe UI's
        // (Noto Sans on Linux): then the row holds that line.
        assert_eq!(choice_height(&rows[0], Density::Roomy), NOTED_ROW.max(NOTE_TOP + short + 8.0));
        assert!(choice_height(&rows[0], Density::Roomy) <= NOTED_ROW + 2.0, "one line: {short}");
        assert!(choice_height(&rows[1], Density::Roomy) > choice_height(&rows[0], Density::Roomy));
        assert_eq!(choice_height(&rows[1], Density::Plain), CHOICE_ROW, "a short window still drops it");
        // Beside a preview the list is narrower: more lines.
        let side = preview::Size { question: 0, w: 200.0, rows: 3, cell: 16.0 };
        let mut parts = vec![Part::Choices {
            rows: vec![choice(long)],
            enabled: true,
            side: Some(side),
            kind: ChoiceKind::Plain,
            missing: false,
        }];
        wrap_notes(&mut parts, 420.0, 1.0);
        let Part::Choices { rows, .. } = &parts[0] else { unreachable!() };
        assert!(rows[0].note_h.unwrap() > long_h);
    }

    /// A long menu's descriptions are shaped once, not again on every frame (review of `s-chat`).
    #[test]
    fn a_long_menus_descriptions_are_not_shaped_again_on_repaint() {
        let mut pal = mdshared_ui::theme::DARK;
        pal.text = pal.muted;
        let notes: Vec<String> = (0..40).map(|i| format!("Description {i} of a long menu.")).collect();
        let shape = || {
            for note in &notes {
                note_layout(note, &pal, 1.0, 300.0);
                note_height(note, 1.0, 300.0);
            }
        };
        shape();
        let before = NOTE_SHAPES.with(|n| n.get());
        shape();
        assert_eq!(NOTE_SHAPES.with(|n| n.get()), before);
    }

    fn card_hits(st: &crate::state::AppState) -> Vec<(Rect, Hit)> {
        st.hits
            .iter()
            .filter_map(|(r, t)| match t {
                crate::state::Target::Chat(Control::Question(hit)) => Some((*r, *hit)),
                _ => None,
            })
            .collect()
    }

    fn inside(r: Rect, card: Rect) -> bool {
        r.x >= card.x - 0.01
            && r.right() <= card.right() + 0.01
            && r.y >= card.y - 0.01
            && r.bottom() <= card.bottom() + 0.01
    }

    /// The review's case: a permission card with a six-line command needs more than the room a
    /// short window leaves. The well is cut first (and says so), the choices get lower, and what
    /// still does not fit scrolls under a foot that stays in view. Every choice can be reached,
    /// and no target of the card lies outside it.
    #[test]
    fn a_tall_card_in_a_short_window_keeps_every_choice_reachable_and_no_click_outside_it() {
        use crate::view::chat::shots::{LONG_COMMAND, long_permission};
        let short = Size { w: 1100.0, h: 560.0, scale: 1.5 };
        let demo = Transcript::new_showcase(Some((BENCH.0, BENCH.1, LONG_COMMAND))).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting");
        let later = shots::show(&mut st, id, &long_permission(), Instant::now() + Duration::from_secs(1));
        let mut anim = mdshared_ui::anim::Animator::new();
        // The second frame is laid out at the window's scale.
        shots::frame_at(&mut st, &mut anim, later, short);
        shots::frame_at(&mut st, &mut anim, later, short);
        let layout = chat(&mut st, id).layout;
        let card = chat(&mut st, id).question.rect;
        let room = ((layout.box_frame.bottom() - layout.conversation.y - 40.0) * CARD_SHARE).floor();
        assert!(card.h > 0.0 && card.h <= room + 0.5 && chat(&mut st, id).question.docked());
        let laid = chat(&mut st, id).question.laid.clone().expect("the parts");
        assert!(
            laid.iter().any(|part| matches!(
                part,
                Part::Well { lines, content_h, viewport_h, overflow: true }
                    if lines.len() >= 6 && *content_h > *viewport_h
            )),
            "the well keeps every line inside a bounded scrolling box with Show all: {laid:?}"
        );
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..30 {
            let hits = card_hits(&st);
            for (r, hit) in &hits {
                assert!(inside(*r, card), "{hit:?} at {r:?} outside the card {card:?}");
            }
            // The foot stays: Open terminal and Esc whatever the scroll.
            assert!(hits.iter().any(|(_, h)| *h == Hit::Open) && hits.iter().any(|(_, h)| *h == Hit::Escape));
            seen.extend(hits.iter().filter_map(|(_, h)| match h {
                Hit::Option(i) => Some(*i),
                _ => None,
            }));
            let _ = chat(&mut st, id).question_wheel(card.cx(), card.cy(), -1.0);
            shots::frame_at(&mut st, &mut anim, later, short);
        }
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), [0, 1, 2, 3], "every choice, No included, is reachable");
    }

    /// A long command or file list stays in its own bounded scrolling well with a "Show all" /
    /// "Show less" toggle, and scrolling the wheel over the well moves the well rather than the
    /// whole card.
    #[test]
    fn a_long_command_uses_its_own_bounded_scrolling_well_with_show_all() {
        // 12 lines (> 8-line collapsed well, within terminal BODY_ROWS=16) so the transcript-paired
        // permission card renders the command in its own bounded scrolling well.
        let long_cmd =
            (1..=12).map(|n| format!("echo step_{n} --file src/module_{n}.rs")).collect::<Vec<_>>().join("\n");
        let screen =
            shots::PERMISSION.replace("● Bash(cargo bench -p tiles --bench eviction)", "● Bash(echo step_1…)").replace(
                " cargo bench -p tiles --bench eviction\n",
                &long_cmd.lines().map(|l| format!(" {l}\n")).collect::<String>(),
            );
        let (_demo, mut st, id, later) = window((BENCH.0, BENCH.1, &long_cmd), &screen);
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        let well_rect = chat(&mut st, id).question.well_rect.expect("the well painted");
        let well_over = chat(&mut st, id).question.well_over;
        assert!(well_over > 0.5, "12 lines overflow the 8-line collapsed well");
        assert_eq!(chat(&mut st, id).question.scroll, 0.0, "the whole card did not need to scroll");
        assert!(card_hits(&st).iter().any(|(_, h)| *h == Hit::ToggleWell), "Show all toggle is shown");
        // Wheel over the well scrolls only the well.
        assert!(chat(&mut st, id).question_wheel(well_rect.cx(), well_rect.cy(), -1.0));
        assert!(chat(&mut st, id).question.well_scroll > 0.0);
        assert_eq!(chat(&mut st, id).question.scroll, 0.0);
        // Clicking Show all expands the well to hold all 12 lines (once the 500 ms cooldown elapses).
        let armed = later + ARM_DELAY;
        let collapsed_h = well_rect.h;
        assert!(press(shots::tab(&mut st, id), armed, Hit::ToggleWell));
        shots::frame_at(&mut st, &mut anim, armed, WINDOW);
        let expanded_rect = chat(&mut st, id).question.well_rect.expect("expanded well");
        assert!(expanded_rect.h > collapsed_h, "Show all expanded the well: {collapsed_h} -> {}", expanded_rect.h);
        assert_eq!(chat(&mut st, id).question.well_over, 0.0, "all 12 lines fit in expanded well");
        // Clicking Show less collapses it again and resets scroll.
        assert!(press(shots::tab(&mut st, id), armed, Hit::ToggleWell));
        shots::frame_at(&mut st, &mut anim, armed, WINDOW);
        assert_eq!(chat(&mut st, id).question.well_scroll, 0.0);
        assert!(chat(&mut st, id).question.well_over > 0.5);

        // Long unbroken file paths or 30-line lists wrap cleanly without truncating any character.
        let files: Vec<String> =
            (1..=30).map(|n| format!("crates/core/src/very/long/subpath/file_{n:02}.rs")).collect();
        let Part::Well { lines, content_h, viewport_h, overflow } = build_well(&files, 320.0, 7.5, false) else {
            panic!("well");
        };
        assert!(overflow && content_h > viewport_h);
        assert_eq!(viewport_h, WELL_COLLAPSED_H);
        assert!(lines.len() >= 30 && lines.iter().map(|l| l.text.as_str()).collect::<String>().contains("file_30.rs"));
    }

    #[test]
    fn subagent_title_extracts_named_agent_and_leaves_generic_titles_alone() {
        assert_eq!(
            split_subagent_title("Bash command · from the general-purpose agent"),
            ("Bash command", Some("general-purpose"))
        );
        assert_eq!(split_subagent_title("Fetch · from the web-fetch agent"), ("Fetch", Some("web-fetch")));
        assert_eq!(split_subagent_title("Create file · from the Explore agent"), ("Create file", Some("Explore")));
        assert_eq!(split_subagent_title("Bash command"), ("Bash command", None));
        assert_eq!(split_subagent_title("Read file · from an agent"), ("Read file · from an agent", None));
    }

    /// A question on a new session was laid out where the greeting stands, in the middle of the
    /// window: the card belongs at the window's foot, where the composer is.
    #[test]
    fn a_card_on_a_new_session_stands_at_the_windows_foot_not_in_the_greetings_place() {
        let demo = Transcript::new_empty().unwrap();
        let mut st = shots::window(true);
        let id = shots::claude_tab(&mut st, "Move the map tiles to a worker thread");
        let mut pane = st.new_session_pane(crate::view::model::Source::File(demo.path().into()), demo.cwd().into());
        pane.chat.scripted = true;
        pane.chat.enabled = true;
        pane.chat.identity_unverified = false;
        pane.chat.awaiting_transcript = true;
        pane.ui.set_chat(true);
        shots::tab(&mut st, id).pane = Some(pane);
        let now = Instant::now() + Duration::from_secs(1);
        let later = shots::show(&mut st, id, shots::IDLE, now);
        shots::frame_at(&mut st, &mut mdshared_ui::anim::Animator::new(), later, WINDOW);
        assert!(chat(&mut st, id).layout.greeting.h > 0.0, "the greeting while nothing asks");
        let later = shots::show(&mut st, id, shots::QUESTION, later);
        shots::frame_at(&mut st, &mut mdshared_ui::anim::Animator::new(), later, WINDOW);
        let pane = shots::tab(&mut st, id).pane.as_ref().unwrap();
        assert!(pane.chat.question.menu.is_some() && !pane.chat.welcome(&pane.model));
        let (layout, card) = (pane.chat.layout, pane.chat.question.rect);
        assert_eq!(layout.greeting.h, 0.0);
        assert!(pane.chat.question.docked() && card.bottom() == layout.box_frame.bottom());
        assert!(layout.composer.bottom() >= WINDOW.h - 0.5, "at the window's foot");
    }

    /// "Run in background" stands on the command's line in the conversation; scrolled out of
    /// view, it had no place at all. The card offers it then. A new offer was laid out as a card
    /// in the frame before its line drew it, and that card, left with nothing to show, read "✗ 0
    /// permissions denied" for a frame, for each command that ran a few seconds (owner,
    /// 2026-12-03). No frame draws such a card now, nor the card whose offer went back to its line.
    #[test]
    fn run_in_background_falls_back_to_the_card_when_its_line_is_out_of_view() {
        use crate::view::chat::shots::{WORKING, WORKING_LINE};
        let (_demo, mut st, id, later) = window(BENCH, WORKING);
        shots::running(&mut st, id, WORKING_LINE);
        let mut anim = mdshared_ui::anim::Animator::new();
        let background = |st: &crate::state::AppState| card_hits(st).into_iter().any(|(_, h)| h == Hit::Background);
        let denials =
            |st: &crate::state::AppState| card_hits(st).into_iter().any(|(_, h)| matches!(h, Hit::Denials(_)));
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        assert!(!chat(&mut st, id).question.visible(), "no card in the offer's first frame");
        assert!(background(&st) && !denials(&st));
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        assert!(!chat(&mut st, id).question.offer_off_line, "on the command's line");
        assert!(!chat(&mut st, id).question.visible(), "no card for it");
        assert!(background(&st) && !denials(&st));
        // Scrolled back to the top: the line is out of view, and the card offers it.
        let area = chat(&mut st, id).layout.conversation;
        shots::tab(&mut st, id).pane.as_mut().unwrap().ui.wheel(area.cx(), area.cy(), 5000.0);
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        let card = chat(&mut st, id).question.rect;
        assert!(chat(&mut st, id).question.offer_off_line && card.h > 0.0);
        assert!(card_hits(&st).iter().any(|(r, h)| *h == Hit::Background && inside(*r, card)));
        // Down again: the frame laid out with the card finds the offer back on its line and draws
        // no card at all, then the card goes.
        let area = chat(&mut st, id).layout.conversation;
        shots::tab(&mut st, id).pane.as_mut().unwrap().ui.wheel(area.cx(), area.cy(), -5000.0);
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        let card = chat(&mut st, id).question.rect;
        assert!(!denials(&st), "no count of nothing");
        assert!(!card_hits(&st).iter().any(|(r, _)| card.h > 0.0 && inside(*r, card)), "nothing drawn in the card");
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        assert!(!chat(&mut st, id).question.visible() && background(&st));
    }

    /// A long question was cut at four lines without a word, measured at scale 1. It is
    /// measured at the window's scale, shows up to eight lines, says when it is cut, and gets
    /// shorter when the card must.
    #[test]
    fn a_long_question_says_when_it_is_cut_and_takes_part_in_the_fitting() {
        let long = "Which of these caches should the elevation tiles share, given that ".repeat(12);
        for scale in [1.0, 1.5, 2.0] {
            let Part::Ask { total, lines, line, .. } = ask(&long, 420.0, 15.5, scale) else { panic!() };
            assert!(total > ASK_LINES && lines == ASK_LINES, "{scale}: {total} {lines}");
            let part = ask(&long, 420.0, 15.5, scale);
            let cut = (lines as f32 * line).ceil() + 1.0 + ASK_GAP;
            assert_eq!(part.height(Density::Roomy), cut + CUT_ROW, "room for the note under it");
        }
        let short = ask("Which size?", 420.0, 15.5, 1.5);
        assert!(matches!(short, Part::Ask { total: 1, lines: 1, .. }));
        assert_eq!(short.height(Density::Roomy), short.height(Density::Tight));
        // A short card: the question gives up lines before anything else is cut.
        let mut parts = vec![
            Part::Head { chip: "Size".into(), title: String::new(), icon: "", note: String::new(), close: true },
            ask(&long, 420.0, 15.5, 1.0),
            Part::Choices {
                rows: vec![Choice {
                    label: "One".into(),
                    wrapped: None,
                    note_h: None,
                    note: String::new(),
                    hit: Hit::Option(0),
                    on: false,
                }],
                enabled: true,
                side: None,
                kind: ChoiceKind::Plain,
                missing: false,
            },
            Part::Foot { left: Vec::new(), text: "", right: vec![("Open terminal", Hit::Open)] },
        ];
        let full = height(&parts, Density::Tight);
        fit(&mut parts, full - 60.0, false);
        assert!(matches!(parts[1], Part::Ask { lines, .. } if lines < ASK_LINES));
    }

    /// The blocked-calls card used the old 12 px padding and pill buttons inside the raised box:
    /// it has the cards' padding, its calls as the cards' list and plain buttons now.
    #[test]
    fn the_blocked_calls_card_is_laid_out_as_the_other_cards() {
        use crate::view::chat::question::screens::recorded::BLOCKED_ONE;
        let (_demo, mut st, id, later) = window(BENCH, BLOCKED_ONE);
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        let card = chat(&mut st, id).question.rect;
        assert!(card.h > 0.0 && chat(&mut st, id).question.blocked.is_some());
        let hits = card_hits(&st);
        assert!(!hits.is_empty());
        for (r, hit) in &hits {
            assert!(
                r.x >= card.x + INSET - 8.0 - 0.01 && r.right() <= card.right() - INSET + 8.0 + 0.01,
                "{hit:?} {r:?}"
            );
            if matches!(hit, Hit::Open | Hit::Escape | Hit::Approve | Hit::Retry) {
                assert_eq!(r.h, 24.0, "{hit:?}: a plain button, not the old pill");
            }
        }
    }

    /// Typing while a card stands in the composer's place goes nowhere, as before, but the card
    /// says so once, until it is gone.
    #[test]
    fn a_key_that_goes_nowhere_under_a_card_says_where_typing_goes() {
        let (_demo, mut st, id, later) = window(BENCH, shots::PERMISSION);
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        chat(&mut st, id).question.note_typed_away();
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        let laid = chat(&mut st, id).question.laid.clone().unwrap();
        assert!(laid.contains(&Part::Status { text: TYPED_AWAY, warn: false }), "{laid:?}");
        let idle = shots::show(&mut st, id, shots::IDLE, later + Duration::from_secs(1));
        shots::frame_at(&mut st, &mut anim, idle, WINDOW);
        assert!(chat(&mut st, id).question.typed_hint().is_none());
    }

    /// A form's multi-select read from the screen: the terminal's tick boxes are the card's own
    /// ticks, not text of the label, and a description that only repeats the label is left out.
    #[test]
    fn a_forms_tick_boxes_are_the_cards_ticks_and_repeated_descriptions_go() {
        assert_eq!(tick_box("[√] Apple"), (true, "Apple"));
        assert_eq!(tick_box("[ ] Pear"), (false, "Pear"));
        assert_eq!(tick_box("☒ Plum"), (true, "Plum"));
        assert_eq!(tick_box("Default (recommended)"), (false, "Default (recommended)"));
        use crate::view::chat::question::screens::recorded::PLAIN_FORM;
        let (_demo, mut st, id, _) = window(BENCH, PLAIN_FORM);
        let pane = shots::tab(&mut st, id).pane.as_ref().unwrap();
        let parts = parts(&pane.chat, &pane.model, 700.0).expect("the form's card");
        let rows = parts
            .iter()
            .find_map(|part| match part {
                Part::Choices { rows, .. } => Some(rows.clone()),
                _ => None,
            })
            .unwrap();
        let shown: Vec<_> = rows.iter().take(3).map(|c| (c.label.as_str(), c.on, c.note.as_str())).collect();
        assert_eq!(shown, [("Apple", true, ""), ("Pear", false, ""), ("Plum", false, "")]);
    }

    #[test]
    fn a_multi_question_form_paints_every_question_on_one_card_with_working_other_fields() {
        let input = serde_json::json!({
            "questions": [
                {
                    "header": "Extras",
                    "question": "Which extras should the cache keep?",
                    "multiSelect": true,
                    "options": [
                        {"label": "Logs", "description": "Who fetched it."},
                        {"label": "Metrics", "description": "Hit rate."}
                    ]
                },
                {
                    "header": "Names",
                    "question": "How should tile files be named?",
                    "multiSelect": false,
                    "options": [
                        {"label": "Short", "description": "z/x/y.png"},
                        {"label": "Long", "description": "kind_z_x_y.png"}
                    ]
                }
            ]
        });
        let demo = Transcript::new_asking("Configure cache.", "Two choices first.", input).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting for your answer");
        let now = shots::show(&mut st, id, shots::IDLE, Instant::now() + Duration::from_secs(1));
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, now, WINDOW);
        let hits = card_hits(&st);
        assert!(hits.iter().any(|(_, h)| *h == Hit::FormOption(0, 0)), "question 0 option painted");
        assert!(hits.iter().any(|(_, h)| *h == Hit::FormOption(1, 0)), "question 1 option painted");
        assert!(hits.iter().any(|(_, h)| *h == Hit::FormField(0)), "question 0 Other field painted");
        let field1 = hits.iter().find(|(_, h)| *h == Hit::FormField(1)).expect("question 1 Other field painted").0;
        assert!(hits.iter().any(|(_, h)| *h == Hit::Submit), "Submit button painted");
        // Per-question Other field supports full pointer selection and edit menu through FieldMouse.
        let armed = now + ARM_DELAY;
        chat(&mut st, id).question.form.fields[1].set_text("custom name");
        shots::frame_at(&mut st, &mut anim, armed, WINDOW);
        assert!(st.field_press(field1.x + 1.0, field1.cy(), Default::default(), armed));
        assert_eq!(st.field_drag(field1.right() - 1.0, field1.cy(), armed), Some(true));
        assert_eq!(chat(&mut st, id).question.form.fields[1].selected_text(), "custom name");
        assert!(st.field_menu(field1.cx(), field1.cy(), armed));
        assert!(st.menu.is_some());
    }

    #[test]
    fn a_new_card_ignores_clicks_and_keys_for_half_a_second_and_enter_requires_focus() {
        let (_demo, mut st, id, shown_at) = window(BENCH, shots::PERMISSION);
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, shown_at, WINDOW);
        assert!(chat(&mut st, id).question.is_cooling(shown_at));
        assert_eq!(chat(&mut st, id).question.deadline(), Some(shown_at + ARM_DELAY));
        assert_eq!(chat(&mut st, id).question.focus_target, None);

        // During the first 500 ms, clicks and keys are ignored and nothing goes to the terminal.
        let too_soon = shown_at + Duration::from_millis(250);
        assert!(press(shots::tab(&mut st, id), too_soon, Hit::Option(0)));
        assert!(chat(&mut st, id).writes.is_empty(), "click during cooldown sends nothing");
        assert_eq!(chat(&mut st, id).question.guard_notice(), Some(COOLING_NOTICE));

        assert!(key(shots::tab(&mut st, id), too_soon, &KeyName::Tab, Mods::default(), None));
        assert_eq!(chat(&mut st, id).question.focus_target, None, "Tab ignored during cooldown");
        assert!(key(shots::tab(&mut st, id), too_soon, &KeyName::Enter, Mods::default(), None));
        assert!(chat(&mut st, id).writes.is_empty(), "Enter ignored during cooldown");

        // At 500 ms, the cooldown expires, but Enter still does not approve before focusing a control.
        let armed = shown_at + ARM_DELAY;
        assert!(chat(&mut st, id).question.expire_cooldown(armed));
        assert!(!chat(&mut st, id).question.is_cooling(armed));
        assert!(key(shots::tab(&mut st, id), armed, &KeyName::Enter, Mods::default(), None));
        assert!(chat(&mut st, id).writes.is_empty(), "Enter without focus never approves");
        assert_eq!(chat(&mut st, id).question.guard_notice(), Some(ENTER_GUARD_NOTICE));

        // Focusing a button with Tab or Down arrow allows Enter to activate that choice.
        assert!(key(shots::tab(&mut st, id), armed, &KeyName::Tab, Mods::default(), None));
        assert_eq!(chat(&mut st, id).question.focus_target, Some(Hit::Option(0)));
        assert!(key(shots::tab(&mut st, id), armed, &KeyName::Down, Mods::default(), None));
        assert_eq!(chat(&mut st, id).question.focus_target, Some(Hit::Option(1)));
        assert!(key(shots::tab(&mut st, id), armed, &KeyName::Up, Mods::default(), None));
        assert_eq!(chat(&mut st, id).question.focus_target, Some(Hit::Option(0)));
        assert!(key(shots::tab(&mut st, id), armed, &KeyName::Enter, Mods::default(), None));
        assert_eq!(chat(&mut st, id).writes, [b"\r".to_vec()], "Enter approves once choice 0 was focused");
    }

    /// Finding #2: a second permission prompt with the same header, question and choices but a
    /// different command never inherits the previous prompt's keyboard focus or skips cooldown.
    #[test]
    fn a_different_command_with_the_same_header_and_choices_never_inherits_approval_focus_or_skips_cooldown() {
        let first_screen = super::super::screens::recorded::PERM_AGENT_BASH;
        let second_screen = first_screen.replace("mkdir sub_probe_five", "rm -rf /tmp/different_cmd");
        assert_ne!(first_screen, second_screen);
        let demo = Transcript::new_showcase(None).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        let mut anim = mdshared_ui::anim::Animator::new();
        let t0 = shots::show(&mut st, id, first_screen, Instant::now() + Duration::from_secs(1));
        shots::frame_at(&mut st, &mut anim, t0, WINDOW);
        let armed1 = t0 + ARM_DELAY;
        assert!(key(shots::tab(&mut st, id), armed1, &KeyName::Tab, Mods::default(), None));
        assert_eq!(chat(&mut st, id).question.focus_target, Some(Hit::Option(0)), "Yes focused on first request");

        // Second Bash request from the same subagent replaces the first directly.
        let t1 = shots::show(&mut st, id, &second_screen, armed1);
        assert_eq!(chat(&mut st, id).question.focus_target, None, "focus cleared for different command");
        shots::frame_at(&mut st, &mut anim, t1, WINDOW);
        assert!(chat(&mut st, id).question.is_cooling(t1), "fresh cooldown started for second command");
        assert_eq!(chat(&mut st, id).question.focus_target, None);

        // Enter during cooldown and even after cooldown does nothing without fresh Tab/arrows.
        assert!(key(shots::tab(&mut st, id), t1 + Duration::from_millis(200), &KeyName::Enter, Mods::default(), None));
        assert!(chat(&mut st, id).writes.is_empty());
        let armed2 = t1 + ARM_DELAY;
        assert!(key(shots::tab(&mut st, id), armed2, &KeyName::Enter, Mods::default(), None));
        assert!(chat(&mut st, id).writes.is_empty(), "Enter must not approve second command without fresh focus");
        assert_eq!(chat(&mut st, id).question.guard_notice(), Some(ENTER_GUARD_NOTICE));
    }

    /// Finding #3: a mouse-down that started during the 500 ms cooldown must not arm a click that
    /// acts on release after cooldown expires.
    #[test]
    fn a_click_started_during_cooldown_never_acts_on_release_after_cooldown() {
        let (_demo, mut st, id, shown_at) = window(BENCH, shots::PERMISSION);
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, shown_at, WINDOW);
        let yes_target = Draw::target(Hit::Option(0));
        let yes_rect = st.hits.iter().find(|(_, t)| *t == yes_target).expect("Yes choice painted").0;

        // Press Yes at 300 ms (during cooldown): must NOT record `self.pressed` or `chat_press_subject`.
        let during = shown_at + Duration::from_millis(300);
        assert!(st.chat_press_at(Some(yes_target), yes_rect.cx(), yes_rect.cy(), 1, Mods::default(), during));
        assert_eq!(st.pressed, None, "mouse-down during cooldown is not recorded");
        assert!(!st.same_chat_press(yes_target), "release at 600 ms cannot match a blocked press");
        assert_eq!(chat(&mut st, id).question.guard_notice(), Some(COOLING_NOTICE));
        assert!(chat(&mut st, id).writes.is_empty());

        // Press Yes at 600 ms (after cooldown): recorded normally.
        let after = shown_at + Duration::from_millis(600);
        assert!(st.chat_press_at(Some(yes_target), yes_rect.cx(), yes_rect.cy(), 1, Mods::default(), after));
        assert_eq!(st.pressed, Some(yes_target));
        assert!(st.same_chat_press(yes_target));
    }

    #[test]
    fn a_press_on_a_choice_does_not_act_after_a_tab_switch_there_and_back() {
        use mdshared_ui::host::{Button, Event};
        let (_demo, mut st, id, shown_at) = window(BENCH, shots::PERMISSION);
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, shown_at, WINDOW);
        let yes = Draw::target(Hit::Option(0));
        let at = st.hits.iter().find(|(_, t)| *t == yes).expect("Yes choice painted").0;
        assert!(st.chat_press_at(Some(yes), at.cx(), at.cy(), 1, Mods::default(), shown_at + ARM_DELAY));
        st.mouse_presses.push((Button::Left, crate::app::PressOwner::Chat(Some(id))));
        assert!(st.same_chat_press(yes));

        st.show_tab(crate::tabs::SESSIONS);
        st.show_tab(id);
        assert_eq!(st.pressed, None);
        assert!(!st.same_chat_press(yes));
        // An action would come back from this as one to run, which it refuses.
        st.offscreen_mouse((WINDOW.w, WINDOW.h), Event::Release { x: at.cx(), y: at.cy(), button: Button::Left });
        assert!(chat(&mut st, id).writes.is_empty(), "nothing was approved");
    }

    /// Finding #4: after a docked card closes and leaves a non-docked denial strip visible over
    /// the composer, typing and Enter must reach the composer instead of being swallowed.
    #[test]
    fn a_denial_strip_over_the_composer_never_swallows_composer_keys_after_a_card_closes() {
        use claude_switch_core::transcript::{Denial, DenialKind, Item, ItemId};
        let (_demo, mut st, id, shown_at) = window(BENCH, shots::PERMISSION);
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, shown_at, WINDOW);
        assert!(chat(&mut st, id).question.docked());

        // Add a denied tool call in the current turn and return the terminal to idle so only the
        // non-docked denial strip shows over the composer.
        {
            let pane = shots::tab(&mut st, id).pane.as_mut().unwrap();
            let at = pane.model.chat.prompt.unwrap() + 1;
            pane.model.chat.pending = None;
            let denial =
                Denial { kind: DenialKind::AutoMode, before_run: None, reason: "Blocked".into(), rule_source: None };
            let kind = ItemKind::Tool {
                id: "toolu_denied".into(),
                name: "Bash".into(),
                summary: "rm -rf old".into(),
                file_path: None,
                state: ToolState::Failed,
                duration_ms: None,
                pictures: vec![],
                subagent: None,
                denial: Some(Box::new(denial)),
                card: Some(ToolCard::Shell { command: "rm -rf old".into(), result: vec![] }),
            };
            pane.model.items.insert(ItemId { offset: at, block: 0 }, Item { kind, timestamp: None });
        }
        let later = shots::show(&mut st, id, shots::IDLE, shown_at + Duration::from_secs(1));
        shots::frame_at(&mut st, &mut anim, later, WINDOW);
        assert!(chat(&mut st, id).question.visible(), "denial strip is visible");
        assert!(!chat(&mut st, id).question.docked(), "denial strip is not a docked card");
        assert!(!chat(&mut st, id).question.is_cooling(later), "denial strip is never cooling");

        // Neither key() nor text() may swallow composer input.
        assert!(!key(shots::tab(&mut st, id), later, &KeyName::Char('a'), Mods::default(), Some("a")));
        assert!(!key(shots::tab(&mut st, id), later, &KeyName::Enter, Mods::default(), None));
        let pane = shots::tab(&mut st, id).pane.as_mut().unwrap();
        assert!(!text(&mut pane.chat, &pane.model, later, "hello"));
    }

    /// Finding #8: every question with visual previews in a multi-question form gets its own
    /// preview pane (side-by-side when wide, stacked when narrow) with independent hover and copy.
    #[test]
    fn every_question_with_previews_in_a_form_gets_its_own_preview_pane() {
        let input = serde_json::json!({
            "questions": [
                {
                    "header": "Layout",
                    "question": "Which folder layout?",
                    "multiSelect": false,
                    "options": [
                        {"label": "Flat", "description": "One dir", "preview": "cache/\n  tile.png"},
                        {"label": "Nested", "description": "By zoom", "preview": "cache/\n  12/tile.png"}
                    ]
                },
                {
                    "header": "Theme",
                    "question": "Which colour theme?",
                    "multiSelect": false,
                    "options": [
                        {"label": "Light", "description": "Bright", "preview": "[LIGHT PREVIEW]"},
                        {"label": "Dark", "description": "Dim", "preview": "[DARK PREVIEW]"}
                    ]
                }
            ]
        });
        let demo = Transcript::new_asking("Pick both.", "Two visual choices.", input).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting for your answer");
        let now = shots::show(&mut st, id, shots::IDLE, Instant::now() + Duration::from_secs(1));

        // Wide layout: both questions' Choices carry their own side preview.
        let (wide_sides, narrow_previews) = {
            let pane = shots::tab(&mut st, id).pane.as_mut().unwrap();
            let qs = match super::super::card_call(&pane.chat.question, &pane.model).map(|p| p.kind) {
                Some(Kind::Question(Some(qs))) => qs.to_vec(),
                _ => panic!("expected questions"),
            };
            let mut wide = parts(&pane.chat, &pane.model, 900.0).unwrap();
            preview::lay_all(&mut pane.chat.question, &mut wide, 900.0, 1.0, &qs);
            let sides: Vec<usize> = wide
                .iter()
                .filter_map(|p| match p {
                    Part::Choices { side: Some(s), .. } => Some(s.question),
                    _ => None,
                })
                .collect();
            let mut narrow = parts(&pane.chat, &pane.model, 420.0).unwrap();
            preview::lay_all(&mut pane.chat.question, &mut narrow, 420.0, 1.0, &qs);
            let stacked: Vec<usize> = narrow
                .iter()
                .filter_map(|p| match p {
                    Part::Preview(s) => Some(s.question),
                    _ => None,
                })
                .collect();
            (sides, stacked)
        };
        assert_eq!(wide_sides, [0, 1], "wide form gives both questions a side preview");
        assert_eq!(narrow_previews, [0, 1], "narrow form gives both questions a stacked preview");

        // Full window paint: both Preview and CopyPreview hits are painted, and hovering question 1
        // updates question 1's preview without changing question 0's.
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, now, WINDOW);
        let hits = card_hits(&st);
        assert!(hits.iter().any(|(_, h)| *h == Hit::Preview(0)));
        assert!(hits.iter().any(|(_, h)| *h == Hit::Preview(1)));
        assert!(hits.iter().any(|(_, h)| *h == Hit::CopyPreview(0)));
        assert!(hits.iter().any(|(_, h)| *h == Hit::CopyPreview(1)));
        assert_eq!(chat(&mut st, id).question.previews.copy_text_for(0, false).as_deref(), Some("cache/\n  tile.png"));
        assert_eq!(chat(&mut st, id).question.previews.copy_text_for(1, false).as_deref(), Some("[LIGHT PREVIEW]"));
        // A preview selection must get Ctrl+C before a retained transcript selection.
        st.session_view.text_focus = true;
        st.tabs.get_mut(id).unwrap().pane.as_mut().unwrap().ui.focused = true;
        let ctrl = Mods { ctrl: true, ..Default::default() };
        assert!(st.session_key(900., &KeyName::Char('a'), ctrl));
        assert!(st.tabs.get_mut(id).unwrap().pane.as_ref().unwrap().ui.selected_text().is_some());
        let r = hits.iter().find(|(_, hit)| *hit == Hit::Preview(0)).unwrap().0;
        assert!(st.chat_press_at(
            Some(Target::Chat(Control::Question(Hit::Preview(0)))),
            r.x + 1.,
            r.y + 1.,
            1,
            Mods::default(),
            now
        ));
        let previews = &mut chat(&mut st, id).question.previews;
        assert!(previews.drag_to(r.right() - 1., r.bottom() - 1.));
        assert!(previews.release(None));
        assert!(previews.copy_text(true).is_some_and(|text| text.contains("cache")));
        assert!(!st.session_view.text_focus);
        assert!(!st.session_key(900., &KeyName::Char('c'), ctrl));
        chat(&mut st, id).question.previews.hover_for(1, 1);
        assert_eq!(chat(&mut st, id).question.previews.copy_text_for(0, false).as_deref(), Some("cache/\n  tile.png"));
        assert_eq!(chat(&mut st, id).question.previews.copy_text_for(1, false).as_deref(), Some("[DARK PREVIEW]"));
    }

    /// Follow-up #3 (P2): ticking a checkbox on a terminal-read multi-select form updates the
    /// choice mark (`[ ]` -> `[✔]`) and tab answered mark without restarting the 500 ms cooldown,
    /// while moving to another form page DOES restart cooldown.
    #[test]
    fn toggling_a_terminal_checkbox_never_restarts_card_cooldown() {
        use super::super::screens::recorded::{FORM_MULTI, FORM_MULTI_APPLE, FORM_SECOND};

        let demo = Transcript::new_showcase(None).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting for your answer");
        let t0 = shots::show(&mut st, id, FORM_MULTI, Instant::now() + Duration::from_secs(1));
        let mut anim = mdshared_ui::anim::Animator::new();
        shots::frame_at(&mut st, &mut anim, t0, WINDOW);
        let gen0 = chat(&mut st, id).question.card_gen;
        let appearance = chat(&mut st, id).question.appearance_gen;
        let rect = chat(&mut st, id).question.rect;
        assert!(chat(&mut st, id).question.menu.is_some(), "screen-read multi-select form");

        // Advance past initial cooldown so the form is armed.
        let t1 = t0 + ARM_DELAY;
        shots::frame_at(&mut st, &mut anim, t1, WINDOW);
        assert!(!chat(&mut st, id).question.is_cooling(t1));

        // Terminal updates after Apple is ticked (`[✔] Apple` and answered checkmark on tab 0).
        let t2 = shots::show(&mut st, id, FORM_MULTI_APPLE, t1 + Duration::from_millis(50));
        shots::frame_at(&mut st, &mut anim, t2, WINDOW);
        assert_eq!(chat(&mut st, id).question.card_gen, gen0, "checkbox tick must not bump card_gen");
        assert!(chat(&mut st, id).question.armed_at.is_none(), "checkbox tick must not restart cooldown");
        let quick = t2 + Duration::from_millis(100);
        assert!(!chat(&mut st, id).question.is_cooling(quick));

        // Clicking Pear (Option 2) 100 ms later works immediately instead of being discarded.
        let pear_rect = card_hits(&st).into_iter().find(|(_, h)| *h == Hit::Option(2)).expect("Pear hit").0;
        assert!(st.chat_press_at(
            Some(Target::Chat(Control::Question(Hit::Option(2)))),
            pear_rect.cx(),
            pear_rect.cy(),
            1,
            Mods::default(),
            quick,
        ));
        assert_eq!(st.pressed, Some(Target::Chat(Control::Question(Hit::Option(2)))));
        chat(&mut st, id).writes.clear();
        assert!(press(shots::tab(&mut st, id), quick, Hit::Option(2)));
        assert!(!chat(&mut st, id).writes.is_empty(), "Pear click within 500 ms navigates immediately");

        // Switching to the next form page (Size) DOES bump card_gen and restart cooldown.
        let t3 = shots::show(&mut st, id, FORM_SECOND, quick + Duration::from_millis(50));
        shots::frame_at(&mut st, &mut anim, t3, WINDOW);
        assert_ne!(chat(&mut st, id).question.card_gen, gen0, "a different form page starts fresh");
        let page = &chat(&mut st, id).question;
        assert_eq!((page.appearance_gen, page.rect), (appearance, rect), "one form keeps its place");
        assert!(chat(&mut st, id).question.is_cooling(t3 + Duration::from_millis(100)));
    }

    /// Follow-up #4 (P2): once a preview pane scrolls offscreen in a short form, its stale hit
    /// rectangle is cleared/clipped so wheel events go to the visible preview or form instead.
    #[test]
    fn an_offscreen_preview_pane_never_steals_wheel_input_from_visible_previews_or_the_form() {
        let long_preview = |tag: &str| (1..=25).map(|i| format!("{tag} line {i:02}")).collect::<Vec<_>>().join("\n");
        let input = serde_json::json!({
            "questions": [
                {
                    "header": "First",
                    "question": "First visual question?",
                    "multiSelect": false,
                    "options": [
                        {"label": "Alpha", "description": "First A", "preview": long_preview("Q0-A")},
                        {"label": "Beta", "description": "First B", "preview": long_preview("Q0-B")}
                    ]
                },
                {
                    "header": "Second",
                    "question": "Second visual question?",
                    "multiSelect": false,
                    "options": [
                        {"label": "Gamma", "description": "Second G", "preview": long_preview("Q1-G")},
                        {"label": "Delta", "description": "Second D", "preview": long_preview("Q1-D")}
                    ]
                },
                {
                    "header": "Third",
                    "question": "Third question to give the form room to scroll past Q0?",
                    "multiSelect": false,
                    "options": [
                        {"label": "One", "description": "First choice"},
                        {"label": "Two", "description": "Second choice"},
                        {"label": "Three", "description": "Third choice"}
                    ]
                }
            ]
        });
        let demo = Transcript::new_asking("Pick both.", "Two long previews.", input).unwrap();
        let (mut st, id) = shots::chat_window(true, &demo);
        shots::running(&mut st, id, "Waiting for your answer");
        let now = shots::show(&mut st, id, shots::IDLE, Instant::now() + Duration::from_secs(1));
        let mut anim = mdshared_ui::anim::Animator::new();
        // Short window so Q0's preview shows first and Q1's preview scrolls into view below it.
        let short = Size { w: 1100.0, h: 520.0, scale: 1.0 };
        shots::frame_at(&mut st, &mut anim, now, short);
        let q0_hit = chat(&mut st, id).question.previews.pane_hit(0);
        assert!(q0_hit.w > 0.0 && q0_hit.h > 0.0, "Q0 preview is visible initially: {q0_hit:?}");

        // Scroll the form card down (outside Q0's preview) until Q0's preview is completely offscreen
        // and Q1's preview is visible on screen.
        let card_rect = chat(&mut st, id).question.rect;
        for _ in 0..30 {
            if chat(&mut st, id).question.previews.pane_hit(0).h == 0.0
                && chat(&mut st, id).question.previews.pane_hit(1).h > 0.0
            {
                break;
            }
            let _ = chat(&mut st, id).question_wheel(card_rect.x + 20.0, card_rect.cy(), -1.0);
            shots::frame_at(&mut st, &mut anim, now, short);
        }
        let q0_after = chat(&mut st, id).question.previews.pane_hit(0);
        let q1_after = chat(&mut st, id).question.previews.pane_hit(1);
        assert_eq!(q0_after.h, 0.0, "offscreen Q0 preview must clear its hit rect: {q0_after:?}");
        assert!(q1_after.w > 0.0 && q1_after.h > 0.0, "Q1 preview is visible: {q1_after:?}");

        // Wheeling at Q0's former screen coordinates (which now lie over Q1 / the form) never
        // scrolls the hidden Q0 pane.
        let q0_scroll_before = chat(&mut st, id).question.previews.pane_scroll(0);
        let _ = chat(&mut st, id).question_wheel(q0_hit.cx(), q0_hit.cy(), -1.0);
        assert_eq!(chat(&mut st, id).question.previews.pane_scroll(0), q0_scroll_before, "offscreen Q0 ignores wheel");

        // Wheeling over Q1's visible preview scrolls Q1, and once Q1 hits its bottom limit it
        // stops consuming wheel events so the parent form can scroll.
        assert!(chat(&mut st, id).question.previews.wheel(q1_after.cx(), q1_after.cy(), -1.0));
        assert!(chat(&mut st, id).question.previews.pane_scroll(1) > 0, "visible Q1 preview scrolled");
        for _ in 0..20 {
            if !chat(&mut st, id).question.previews.wheel(q1_after.cx(), q1_after.cy(), -1.0) {
                break;
            }
        }
        assert!(
            !chat(&mut st, id).question.previews.wheel(q1_after.cx(), q1_after.cy(), -1.0),
            "a preview at its scroll limit releases wheel input to the card"
        );
    }

    /// Recheck #2 (P2): two terminal-read form pages with identical question text and choices
    /// (e.g. `Client` and `Server` both asking "Enable?" with `Yes` / `No`) have distinct card keys
    /// via their active tab/page identity, so keyboard focus never carries from one page to the
    /// next and a fresh cooldown runs on the new page (both styled ANSI tabs and colourless tabs).
    #[test]
    fn identical_terminal_form_pages_never_carry_focus_or_skip_cooldown_across_tabs() {
        let make_screen = |tab_row: &str| {
            format!(
                "cursor 10 0\n\n{}\n{tab_row}\n\nEnable?\n\n❯ 1. Yes\n  2. No\n{}\n  3. Chat about this\n\nEnter to select · Tab/Arrow keys to navigate · Esc to cancel",
                "─".repeat(100),
                "─".repeat(100),
            )
        };
        let cases = [
            (
                "ANSI highlighted active tab",
                make_screen("←  \x1b[7m☐ Client\x1b[0m  ☐ Server  ✔ Submit  →"),
                make_screen("←  ☒ Client  \x1b[7m☐ Server\x1b[0m  ✔ Submit  →"),
            ),
            (
                "colourless screen tabs",
                make_screen("←  ☐ Client  ☐ Server  ✔ Submit  →"),
                make_screen("←  ☒ Client  ☐ Server  ✔ Submit  →"),
            ),
        ];

        for (label, client_screen, server_screen) in cases {
            let demo = Transcript::new_showcase(None).unwrap();
            let (mut st, id) = shots::chat_window(true, &demo);
            shots::running(&mut st, id, "Waiting for your answer");
            let t0 = shots::show(&mut st, id, &client_screen, Instant::now() + Duration::from_secs(1));
            let mut anim = mdshared_ui::anim::Animator::new();
            shots::frame_at(&mut st, &mut anim, t0, WINDOW);
            let gen_client = chat(&mut st, id).question.card_gen;

            // Arm Client and focus Yes via Tab while the terminal still shows Client.
            let t1 = t0 + ARM_DELAY;
            shots::frame_at(&mut st, &mut anim, t1, WINDOW);
            assert!(key(shots::tab(&mut st, id), t1, &KeyName::Tab, Mods::default(), None));
            assert_eq!(chat(&mut st, id).question.focus_target, Some(Hit::Option(0)), "{label}: Yes focused on Client");

            // Terminal switches to Server (identical "Enable?" / Yes / No, different active tab).
            let t2 = shots::show(&mut st, id, &server_screen, t1 + Duration::from_millis(50));
            shots::frame_at(&mut st, &mut anim, t2, WINDOW);
            assert_ne!(chat(&mut st, id).question.card_gen, gen_client, "{label}: Server must bump card_gen");
            assert_eq!(chat(&mut st, id).question.focus_target, None, "{label}: Yes focus must not carry to Server");
            assert!(chat(&mut st, id).question.is_cooling(t2 + Duration::from_millis(100)), "{label}: Server cools");

            // Enter during cooldown sends nothing.
            chat(&mut st, id).writes.clear();
            assert!(key(
                shots::tab(&mut st, id),
                t2 + Duration::from_millis(100),
                &KeyName::Enter,
                Mods::default(),
                None
            ));
            assert!(chat(&mut st, id).writes.is_empty(), "{label}: Enter during cooldown ignored");

            // Enter after cooldown without fresh Tab/arrows still sends nothing (focus guard).
            let armed_server = t2 + ARM_DELAY;
            shots::frame_at(&mut st, &mut anim, armed_server, WINDOW);
            assert!(key(shots::tab(&mut st, id), armed_server, &KeyName::Enter, Mods::default(), None));
            assert!(chat(&mut st, id).writes.is_empty(), "{label}: Enter without fresh focus on Server refused");
            assert_eq!(chat(&mut st, id).question.guard_notice(), Some(ENTER_GUARD_NOTICE));

            // Fresh Tab + Enter on Server now answers Server.
            assert!(key(shots::tab(&mut st, id), armed_server, &KeyName::Tab, Mods::default(), None));
            assert_eq!(chat(&mut st, id).question.focus_target, Some(Hit::Option(0)));
            assert!(key(shots::tab(&mut st, id), armed_server, &KeyName::Enter, Mods::default(), None));
            assert!(!chat(&mut st, id).writes.is_empty(), "{label}: fresh Tab+Enter answers Server");
        }
    }
}
