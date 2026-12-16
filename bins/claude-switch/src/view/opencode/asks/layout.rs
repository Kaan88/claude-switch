//! Layout, text measurement and line wrapping for OpenCode permission and question cards.
//!
//! Kept pure from the card's state and width so `Asks::height` and `Asks::draw` agree on every
//! row height, scroll limit and hit target.

use std::cell::RefCell;
use std::rc::Rc;

use mdshared_ui::gfx::{Face, Painter, Rect, Rgb};
use mdshared_ui::theme::Palette;

use crate::opencode_chat::types::{Ask, AskKey, Field, FieldKind, FormAsk, PermissionAsk};
use crate::view::look;
use crate::view::text::TextLayout;

use super::{FormDraft, PendingReply};

pub(super) const INSET: f32 = look::INSET;
pub(super) const TOP_PAD: f32 = 14.0;
pub(super) const BOTTOM_PAD: f32 = 12.0;
pub(super) const HEAD_H: f32 = 24.0;
pub(super) const HEAD_GAP: f32 = 10.0;
pub(super) const SUBAGENT_H: f32 = 22.0;
pub(super) const SUBAGENT_GAP: f32 = 8.0;
pub(super) const WELL_PAD_X: f32 = 12.0;
pub(super) const WELL_PAD_Y: f32 = 9.0;
pub(super) const WELL_LINE: f32 = 18.0;
pub(super) const WELL_BAR_H: f32 = 26.0;
// Exactly 8 whole monospace lines (8 * 18) plus top/bottom padding (2 * 9).
pub(super) const WELL_COLLAPSED_H: f32 = 162.0;
pub(super) const WELL_EXPANDED_H: f32 = 342.0;
pub(super) const WELL_GAP: f32 = 12.0;
pub(super) const CHOICE_MIN_H: f32 = 38.0;
pub(super) const CHOICE_PAD_Y: f32 = 9.0;
pub(super) const CHOICE_NOTE_GAP: f32 = 4.0;
pub(super) const FIELD_H: f32 = 38.0;
pub(super) const FIELD_GAP: f32 = 14.0;
pub(super) const YESNO_H: f32 = 36.0;
pub(super) const BUTTON_H: f32 = 30.0;
pub(super) const BUTTON_GAP: f32 = 8.0;
pub(super) const STATUS_H: f32 = 20.0;
pub(super) const FOOT_H: f32 = 24.0;
pub(super) const MAX_CARD_H: f32 = 480.0;
pub(super) const WHEEL_STEP: f32 = 48.0;

pub(super) const TITLE_SIZE: f32 = 14.5;
pub(super) const ASK_SIZE: f32 = 14.5;
pub(super) const BODY_SIZE: f32 = 13.0;
pub(super) const CHOICE_SIZE: f32 = 13.5;
pub(super) const NOTE_SIZE: f32 = 12.0;
pub(super) const MONO_SIZE: f32 = 12.5;
pub(super) const CHIP_SIZE: f32 = 11.5;

/// Fallback text when `FormAsk::fields` is `None`.
pub(super) const TERMINAL_ONLY_TEXT: &str = "This question can only be answered in OpenCode's terminal.";
/// Warning shown on a permission card when its scope was truncated or had unreadable entries.
pub(super) const INCOMPLETE_SCOPE_TEXT: &str = "The full permission scope could not be shown here. Approval is disabled; reject it or review in OpenCode's terminal.";

/// Returns true for Unicode directional formatting and line/paragraph separator characters that
/// can visually reorder or spoof a command or permission pattern.
fn is_bidi_or_line_format(ch: char) -> bool {
    matches!(
        ch as u32,
        0x061C | 0x200E | 0x200F | 0x2028 | 0x2029 | 0x202A..=0x202E | 0x2066..=0x2069
    )
}

/// Escapes backslashes, control characters, and directional formatting characters visibly so
/// hidden escapes, literal `\n`, or bidi overrides cannot disguise permission resources or patterns.
pub(super) fn escape_visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() || is_bidi_or_line_format(c) => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{{{:04X}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// A cached wrapped text block; ink is part of the key because parley bakes brush colour in.
pub(super) fn text_layout(
    text: &str,
    pal: &Palette,
    ink: Rgb,
    scale: f32,
    width: f32,
    size: f32,
    semibold: bool,
) -> Rc<TextLayout> {
    type Key = (String, [u32; 3], Rgb, bool);
    type Entry = (Key, Rc<TextLayout>);
    thread_local! {
        static CACHE: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    }
    let w = width.max(24.0);
    let dims = [scale.to_bits(), w.to_bits(), size.to_bits()];
    CACHE.with_borrow_mut(|cache| {
        if let Some((_, layout)) =
            cache.iter().find(|((t, d, c, b), _)| t == text && *d == dims && *c == ink && *b == semibold)
        {
            return layout.clone();
        }
        let mut themed = *pal;
        themed.text = ink;
        let layout = Rc::new(if semibold {
            TextLayout::heading(text, &themed, scale, w, size)
        } else {
            TextLayout::new(text, &themed, scale, w, size, None, false)
        });
        if cache.len() >= 128 {
            cache.remove(0);
        }
        cache.push(((text.into(), dims, ink, semibold), layout.clone()));
        layout
    })
}

/// Height of wrapped text at `width` and `scale`; ink does not affect metrics.
pub(super) fn text_height(text: &str, scale: f32, width: f32, size: f32, semibold: bool) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let pal = &mdshared_ui::theme::DARK;
    text_layout(text, pal, pal.text, scale, width, size, semibold).height().ceil()
}

/// Plain-words heading and icon for a permission action.
pub(super) fn permission_heading(perm: &PermissionAsk) -> (String, &'static str) {
    let plural = perm.resources.len() > 1;
    let action = perm.action.trim();
    match action.to_ascii_lowercase().as_str() {
        "shell" | "bash" | "powershell" | "cmd" => ("Run shell command".into(), look::TERMINAL),
        "edit" | "write" | "patch" | "multiedit" => {
            (if plural { "Edit files" } else { "Edit file" }.into(), mdshared_ui::glyph::EDIT)
        }
        "read" => (if plural { "Read files" } else { "Read file" }.into(), mdshared_ui::glyph::DOC),
        "delete" | "remove" => (if plural { "Delete files" } else { "Delete file" }.into(), mdshared_ui::glyph::EDIT),
        "grep" | "glob" | "search" => ("Search files".into(), mdshared_ui::glyph::SEARCH),
        "webfetch" | "websearch" | "web" | "fetch" => ("Fetch from the web".into(), mdshared_ui::glyph::GLOBE),
        "external_directory" => ("Access folder outside project".into(), mdshared_ui::glyph::DOC),
        "" => ("Permission request".into(), mdshared_ui::glyph::SLIDERS),
        _ => (format!("Allow {action}"), mdshared_ui::glyph::SLIDERS),
    }
}

/// Scope lines shown under "Always allow", one visibly escaped pattern per row.
pub(super) fn save_scope_text(save: &[String]) -> String {
    let mut out = String::from("For this project:");
    for pattern in save {
        out.push('\n');
        out.push_str("• ");
        out.push_str(&escape_visible(pattern));
    }
    out
}

/// One wrapped line inside the monospace resource/command well.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WellLine {
    pub text: String,
    /// True when this line begins a new resource after the first, for a subtle row separator.
    pub item_start: bool,
}

/// Wraps every resource into monospace lines fitting `inner_w` without truncating any character.
/// Handles very long unbroken tokens (commands, URLs, paths) and 200+ resource lists quickly.
pub(super) fn wrap_resources(resources: &[String], inner_w: f32, mono_char_w: f32) -> Vec<WellLine> {
    let char_w = if mono_char_w > 0.5 { mono_char_w } else { 7.5 };
    let max_cols = ((inner_w / char_w).floor() as usize).max(12);
    let mut out = Vec::new();
    for (idx, res) in resources.iter().enumerate() {
        let mut first_of_item = idx > 0;
        if res.is_empty() {
            out.push(WellLine { text: String::new(), item_start: first_of_item });
            continue;
        }
        for raw_line in res.split('\n') {
            let stripped = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let clean = escape_visible(stripped);
            if clean.is_empty() {
                out.push(WellLine { text: String::new(), item_start: first_of_item });
                first_of_item = false;
                continue;
            }
            wrap_mono_line(&clean, max_cols, &mut first_of_item, &mut out);
        }
    }
    out
}

fn wrap_mono_line(line: &str, max_cols: usize, item_start: &mut bool, out: &mut Vec<WellLine>) {
    let chars: Vec<char> = line.chars().collect();
    let mut start = 0;
    while start < chars.len() {
        let rem = chars.len() - start;
        if rem <= max_cols {
            out.push(WellLine { text: chars[start..].iter().collect(), item_start: *item_start });
            *item_start = false;
            break;
        }
        // Prefer breaking after a space or path separator in the second half of the line.
        let end = start + max_cols;
        let min_break = start + max_cols / 2;
        let split = (min_break..end)
            .rev()
            .find(|&i| matches!(chars[i], ' ' | '/' | '\\' | '&' | '|' | ';'))
            .map_or(end, |i| i + 1);
        out.push(WellLine { text: chars[start..split].iter().collect(), item_start: *item_start });
        *item_start = false;
        start = split;
    }
}

/// Summary of the measured well geometry for a permission card.
#[derive(Clone, Debug)]
pub(super) struct WellMetrics {
    pub lines: Vec<WellLine>,
    pub content_h: f32,
    pub viewport_h: f32,
    pub total_h: f32,
    pub overflow: bool,
    pub resource_count: usize,
}

pub(super) fn measure_well(perm: &PermissionAsk, inner_w: f32, expanded: bool, p: &mut Painter) -> WellMetrics {
    let mono_w = p.measure(Face::Mono, MONO_SIZE, "MMMMMMMMMM") / 10.0;
    let text_w = (inner_w - 2.0 * WELL_PAD_X - 8.0).max(40.0);
    let lines = wrap_resources(&perm.resources, text_w, mono_w);
    let content_h = (lines.len().max(1) as f32) * WELL_LINE + 2.0 * WELL_PAD_Y;
    let max_h = if expanded { WELL_EXPANDED_H } else { WELL_COLLAPSED_H };
    let overflow = content_h > WELL_COLLAPSED_H + 0.5;
    let viewport_h = content_h.min(max_h);
    let total_h = viewport_h + if overflow { WELL_BAR_H } else { 0.0 };
    WellMetrics { lines, content_h, viewport_h, total_h, overflow, resource_count: perm.resources.len() }
}

/// Measured heights for a single choice row (label + optional wrapped description).
#[derive(Clone, Copy, Debug)]
pub(super) struct ChoiceMetrics {
    pub label_h: f32,
    pub row_h: f32,
}

pub(super) fn measure_choice(label: &str, desc: &str, text_w: f32, scale: f32) -> ChoiceMetrics {
    let label_h = text_height(label, scale, text_w, CHOICE_SIZE, true).max(18.0);
    let desc_h = if desc.is_empty() { 0.0 } else { text_height(desc, scale, text_w, NOTE_SIZE, false) };
    let content = label_h + if desc_h > 0.0 { CHOICE_NOTE_GAP + desc_h } else { 0.0 };
    let row_h = (content + 2.0 * CHOICE_PAD_Y).max(CHOICE_MIN_H);
    ChoiceMetrics { label_h, row_h }
}

/// Measured heights for one permission choice row.
pub(super) fn permission_choice_rows(
    perm: &PermissionAsk,
    inner_w: f32,
    scale: f32,
) -> Vec<(String, String, ChoiceMetrics)> {
    let text_w = (inner_w - 28.0).max(40.0);
    let mut rows = Vec::with_capacity(3);
    rows.push(("Allow once".into(), String::new(), measure_choice("Allow once", "", text_w, scale)));
    if !perm.save.is_empty() {
        let scope = save_scope_text(&perm.save);
        rows.push(("Always allow".into(), scope.clone(), measure_choice("Always allow", &scope, text_w, scale)));
    }
    rows.push(("Reject".into(), String::new(), measure_choice("Reject", "", text_w, scale)));
    rows
}

/// Measured layout for one field inside a form card.
#[derive(Clone, Debug)]
pub(super) struct FieldMetrics {
    pub title_h: f32,
    pub desc_h: f32,
    pub choices: Vec<ChoiceMetrics>,
    pub error_h: f32,
    pub total_h: f32,
}

pub(super) fn measure_field(field: &Field, missing: bool, inner_w: f32, scale: f32) -> FieldMetrics {
    let title = field_heading(field);
    let title_text = if field.required { format!("{title} *") } else { title };
    let title_w = if field.required { (inner_w - 64.0).max(40.0) } else { inner_w };
    let title_h = text_height(&title_text, scale, title_w, CHOICE_SIZE, true).max(18.0);
    let desc_h = if field.description.is_empty() {
        0.0
    } else {
        text_height(&field.description, scale, inner_w, NOTE_SIZE, false)
    };
    let mut h = title_h + 6.0;
    if desc_h > 0.0 {
        h += desc_h + 6.0;
    }
    let mut choices = Vec::new();
    match &field.kind {
        FieldKind::Text => {
            h += FIELD_H;
        }
        FieldKind::One { options, custom } | FieldKind::Many { options, custom } => {
            // Left radio/checkbox + padding = 40px, right padding = 14px.
            let text_w = (inner_w - 54.0).max(40.0);
            for opt in options {
                let m = measure_choice(&opt.label, &opt.description, text_w, scale);
                h += m.row_h;
                choices.push(m);
            }
            if *custom {
                if !options.is_empty() {
                    h += 6.0;
                }
                h += FIELD_H;
            }
        }
        FieldKind::YesNo => {
            h += YESNO_H;
        }
    }
    let error_h = if missing {
        let eh = text_height("This field is required.", scale, inner_w, NOTE_SIZE, false).max(16.0);
        h += 4.0 + eh;
        eh
    } else {
        0.0
    };
    FieldMetrics { title_h, desc_h, choices, error_h, total_h: h }
}

pub(super) fn field_heading(field: &Field) -> String {
    if field.title.trim().is_empty() { field.key.clone() } else { field.title.clone() }
}

/// Height of the action button row (stacks onto two lines when very narrow).
pub(super) fn action_buttons_height(primary: &str, secondary: &str, inner_w: f32, p: &mut Painter) -> f32 {
    let pw = p.measure(Face::Semibold, 12.5, primary) + 28.0;
    let sw = p.measure(Face::Semibold, 12.5, secondary) + 28.0;
    if pw + sw + BUTTON_GAP <= inner_w { BUTTON_H } else { BUTTON_H * 2.0 + BUTTON_GAP }
}

/// Status line text (warning or muted) if anything should be shown in the card's footer.
pub(super) fn status_line(
    pending: Option<&PendingReply>,
    ask_key: &AskKey,
    notice: Option<(&str, bool)>,
) -> Option<(String, bool)> {
    if pending.is_some_and(|p| &p.key == ask_key) {
        return Some(("Sending…".into(), false));
    }
    notice.map(|(text, warn)| (text.to_owned(), warn))
}

/// Computes the natural (uncapped) height and the capped height for `ask`.
pub(super) fn measure_card_height(
    ask: &Ask,
    draft: Option<&FormDraft>,
    expanded: bool,
    status: Option<&(String, bool)>,
    width: f32,
    p: &mut Painter,
) -> (f32, f32) {
    let inner_w = (width - 2.0 * INSET).max(40.0);
    let scale = p.scale;
    let mut h = TOP_PAD + HEAD_H + HEAD_GAP;
    let subagent = match ask {
        Ask::Permission(perm) => perm.subagent.as_deref(),
        Ask::Form(form) => form.subagent.as_deref(),
    };
    if subagent.is_some_and(|s| !s.is_empty()) {
        h += SUBAGENT_H + SUBAGENT_GAP;
    }
    match ask {
        Ask::Permission(perm) => {
            if let Some(msg) = perm.message.as_deref().filter(|m| !m.trim().is_empty()) {
                h += text_height(msg, scale, inner_w, BODY_SIZE, false) + 8.0;
            }
            if !perm.resources.is_empty() {
                let well = measure_well(perm, inner_w, expanded, p);
                h += well.total_h + WELL_GAP;
            }
            if perm.incomplete {
                h += text_height(INCOMPLETE_SCOPE_TEXT, scale, inner_w, NOTE_SIZE, false) + 8.0;
            }
            h += text_height("Do you want to allow this?", scale, inner_w, CHOICE_SIZE, true) + 8.0;
            let choices = permission_choice_rows(perm, inner_w, scale);
            h += choices.iter().map(|(_, _, m)| m.row_h).sum::<f32>() + 10.0;
            h += FIELD_H + 10.0;
            if let Some((text, _)) = status {
                h += text_height(text, scale, inner_w, NOTE_SIZE, false).max(STATUS_H) + 4.0;
            }
            h += FOOT_H + BOTTOM_PAD;
        }
        Ask::Form(form) => {
            h += measure_form_body_height(form, draft, inner_w, scale);
            h += measure_form_footer_height(form, status, inner_w, p);
            h += BOTTOM_PAD;
        }
    }
    let natural = h.ceil();
    (natural, natural.min(MAX_CARD_H))
}

pub(super) fn measure_form_body_height(form: &FormAsk, draft: Option<&FormDraft>, inner_w: f32, scale: f32) -> f32 {
    let mut h = 0.0;
    if !form.title.trim().is_empty() {
        h += text_height(&form.title, scale, inner_w, ASK_SIZE, true) + 10.0;
    }
    match &form.fields {
        None => {
            h += text_height(TERMINAL_ONLY_TEXT, scale, inner_w, BODY_SIZE, false) + 12.0;
        }
        Some(fields) => {
            for (i, field) in fields.iter().enumerate() {
                let missing = draft.is_some_and(|d| d.missing.get(i).copied().unwrap_or(false));
                let m = measure_field(field, missing, inner_w, scale);
                h += m.total_h;
                if i + 1 < fields.len() {
                    h += FIELD_GAP;
                }
            }
            if !fields.is_empty() {
                h += 12.0;
            }
        }
    }
    h
}

pub(super) fn measure_form_footer_height(
    form: &FormAsk,
    status: Option<&(String, bool)>,
    inner_w: f32,
    p: &mut Painter,
) -> f32 {
    let mut h = 0.0;
    if let Some((text, _)) = status {
        h += text_height(text, p.scale, inner_w, NOTE_SIZE, false).max(STATUS_H) + 6.0;
    }
    let primary = if form.fields.is_some() { "Send answer" } else { "Open in terminal" };
    h += action_buttons_height(primary, "Dismiss", inner_w, p);
    h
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
