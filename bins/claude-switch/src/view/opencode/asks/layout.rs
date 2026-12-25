//! Layout, text measurement and line wrapping for native permission and question cards.
//!
//! Kept pure from the card's state and width so `Asks::height` and `Asks::draw` agree on every
//! row height, scroll limit and hit target.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::LazyLock;

use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, Wrap};
use mdshared_ui::theme::Palette;
use regex_automata::meta::Regex;
use unicode_normalization::{char::is_combining_mark, is_nfc, is_nfkc};
use unicode_security::skeleton;
use unicode_segmentation::UnicodeSegmentation;

use crate::opencode_chat::types::{Ask, Field, FieldKind, FormAsk, PermissionAsk};
use crate::view::look;
use crate::view::text::TextLayout;

use super::FormDraft;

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
pub(super) const UNAVAILABLE_TEXT: &str = "This question cannot be answered here.";
/// Warning shown on a permission card when its scope was truncated or had unreadable entries.
pub(super) const INCOMPLETE_SCOPE_TEXT: &str =
    "The full permission scope could not be shown here. Approval is disabled; reject it.";

static LATIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Latin}").expect("Latin script"));
static NONPRINTING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Cc}\p{Cf}\p{Cn}\p{Default_Ignorable_Code_Point}\p{Z}\u{2420}\u{2800}]")
        .expect("scope escape character class")
});

/// Preserve readable scope text while marking characters whose appearance could hide a change.
pub(super) fn escape_visible(text: &str) -> String {
    escape_text(text, false)
}

fn escape_text(text: &str, code: bool) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(text.len());
    // A value may mix scripts across punctuation, for example in a filename and its extension.
    let contains_latin = !text.is_ascii() && LATIN.is_match(text);
    let mut before = None;
    let mut following = text.chars().skip(1);
    let non_space = |ch: char| !ch.is_whitespace();

    for cluster in text.graphemes(true) {
        // Keep canonically equivalent spellings distinct without normalizing any resource.
        let non_canonical = !is_nfc(cluster);
        let mut has_visible_base = false;
        for ch in cluster.chars() {
            let after = following.next();
            match ch {
                '\\' if !code => out.push_str("\\\\"),
                '"' if !code => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                ' ' if !code && !(before.is_some_and(non_space) && after.is_some_and(non_space)) => out.push('␠'),
                ' '..='~' => {
                    has_visible_base = non_space(ch);
                    out.push(ch);
                }
                _ => {
                    let mut utf8 = [0; 4];
                    let scalar: &str = ch.encode_utf8(&mut utf8);
                    let mark = is_combining_mark(ch);
                    if non_canonical
                        || (mark && !has_visible_base)
                        || NONPRINTING.is_match(scalar)
                        || (contains_latin && looks_like_ascii(scalar))
                    {
                        let _ = write!(out, "\\u{{{:04X}}}", ch as u32);
                    } else {
                        has_visible_base |= !mark;
                        out.push(ch);
                    }
                }
            }
            before = Some(ch);
        }
    }
    out
}

fn looks_like_ascii(scalar: &str) -> bool {
    // Ordinary Latin letters are expected in the same scope as ASCII. Check compatibility
    // forms too, such as fullwidth Latin, along with letters from other scripts.
    if LATIN.is_match(scalar) && is_nfkc(scalar) {
        return false;
    }
    let mut ascii = skeleton(scalar);
    ascii.next().is_some_and(|ch| ch.is_ascii_graphic()) && ascii.all(|ch| ch.is_ascii_graphic())
}

/// Delimit every resource and pattern, including empty values.
pub(super) fn scope_literal(text: &str) -> String {
    format!("\"{}\"", escape_visible(text))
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
        _ => (format!("Allow {}", escape_visible(action)), mdshared_ui::glyph::SLIDERS),
    }
}

/// Mark an ordinary space when the layout places it at a visual line edge. The literal
/// encoder reserves ␠ for spaces, including these markers added after shaping.
fn scope_lines(
    literal: &str,
    width: f32,
    marker_w: f32,
    mark_edges: bool,
    mut wrap: impl FnMut(f32) -> Vec<Range<usize>>,
) -> (Vec<String>, bool) {
    let mut ranges = wrap(width);
    if mark_edges
        && ranges.len() > 1
        && ranges.iter().any(|r| {
            let line = &literal[r.clone()];
            line.starts_with(' ') || line.ends_with(' ')
        })
    {
        // Leave room for a marker on both edges. Recheck the ranges from this second
        // layout, since reserving space may move a break.
        ranges = wrap(width - 2.0 * marker_w);
    }

    let mut next = 0;
    let mut complete = width > 0.0;
    let lines = ranges
        .into_iter()
        .map(|range| {
            complete &= range.start == next;
            next = range.end;
            let line = &literal[range];
            line.char_indices()
                .map(|(i, c)| if mark_edges && c == ' ' && (i == 0 || i + 1 == line.len()) { '␠' } else { c })
                .collect()
        })
        .collect();
    (lines, complete && next == literal.len())
}

/// Scope lines shown under "Yes, and don't ask again", one quoted pattern at a time.
pub(super) fn save_scope_text(save: &[String], width: f32, scale: f32) -> (String, bool) {
    scope_text("For this project:", save, &[], width, scale)
}

/// [`save_scope_text`] under another heading, marking the entries that cover only themselves.
fn scope_text(header: &str, save: &[String], exact: &[bool], width: f32, scale: f32) -> (String, bool) {
    let pal = &mdshared_ui::theme::DARK;
    let marker_w = text_layout("␠", pal, pal.text, scale, width, NOTE_SIZE, false).width();
    let mut out = String::from(header);
    let mut complete = true;
    for (i, pattern) in save.iter().enumerate() {
        let mut entry = format!("•\u{00A0}{}", scope_literal(pattern));
        if exact.get(i) == Some(&true) {
            entry.push_str(" (this exact command only)");
        }
        let (lines, fitted) = scope_lines(&entry, width, marker_w, true, |wrap_w| {
            text_layout(&entry, pal, pal.text, scale, wrap_w, NOTE_SIZE, false).line_ranges().collect()
        });
        complete &= fitted;
        for line in lines {
            out.push('\n');
            out.push_str(&line);
        }
    }
    // The marked lines are now explicitly broken. A further break in the painted
    // layout would have unmarked edges and cannot be used to grant permission.
    let layout = text_layout(&out, pal, pal.text, scale, width, NOTE_SIZE, false);
    complete &= layout.width() <= width && layout.line_ranges().count() == out.lines().count();
    (out, complete)
}

/// One wrapped line inside the monospace resource/command well.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WellLine {
    /// Position in the concatenated quoted literals. A wrap-edge space marker
    /// replaces one character, so character offsets survive rewrapping.
    pub content: Range<usize>,
    pub text: String,
    /// True when this line begins a new resource after the first, for a subtle row separator.
    pub item_start: bool,
    pub change: Option<char>,
}

#[cfg(test)]
pub(super) fn wrap_resources(resources: &[String], width: f32, p: &mut Painter) -> (Vec<WellLine>, bool) {
    let (lines, complete, _) = wrap_scope(resources, &[], false, width, p);
    (lines, complete)
}

/// Every argument is part of the required scope except the preview of a file change.
fn wrap_scope(
    resources: &[String],
    preview: &[String],
    file_change: bool,
    width: f32,
    p: &mut Painter,
) -> (Vec<WellLine>, bool, usize) {
    let mut resource_end = 0;
    let mut lines = Vec::new();
    let mut complete = width > 0.0;
    let marker_w = p.measure(Face::Mono, MONO_SIZE, "␠");
    let mut offset = 0;
    for (index, resource) in resources.iter().chain(preview).enumerate() {
        let (change, escaped) = if index >= resources.len()
            && let Some((sign @ ("+" | "−"), text)) = resource.split_once(' ')
        {
            let trimmed = text.trim_end_matches(' ');
            let mut code = format!("{sign} {}", escape_text(trimmed, true));
            code.extend(std::iter::repeat_n('␠', text.len() - trimmed.len()));
            (sign.chars().next(), code)
        } else {
            (None, scope_literal(resource))
        };
        let (wrapped, fitted) = scope_lines(&escaped, width, marker_w, change.is_none(), |wrap_w| {
            p.paragraph_lines_wrapped(Face::Mono, MONO_SIZE, wrap_w, &escaped, [0; 3], Wrap::Anywhere)
                .into_iter()
                .map(|line| line.range)
                .collect()
        });
        let required = !file_change || index < resources.len();
        complete &= !required || fitted;
        for (i, text) in wrapped.into_iter().enumerate() {
            complete &= !required || p.measure(Face::Mono, MONO_SIZE, &text) <= width;
            let end = offset + text.chars().count();
            lines.push(WellLine {
                content: offset..end,
                text,
                change,
                item_start: index != 0 && index <= resources.len() && i == 0,
            });
            offset = end;
        }
        if required {
            resource_end = offset;
        }
    }
    (lines, complete, resource_end)
}

/// Summary of the measured well geometry for a permission card.
#[derive(Clone, Debug)]
pub(super) struct WellMetrics {
    pub lines: std::sync::Arc<[WellLine]>,
    pub text_w: f32,
    pub complete: bool,
    pub content_h: f32,
    pub viewport_h: f32,
    pub total_h: f32,
    pub overflow: bool,
    pub resource_count: usize,
    pub resource_end: usize,
    /// Wrapped lines in the entire scrollable preview, including any leading resource.
    pub preview_count: usize,
}

pub(super) fn measure_well(perm: &PermissionAsk, inner_w: f32, expanded: bool, p: &mut Painter) -> WellMetrics {
    #[cfg(test)]
    super::metrics_tests::WRAPS.set(super::metrics_tests::WRAPS.get() + 1);
    let text_w = inner_w - 2.0 * WELL_PAD_X - 8.0 - p.px();
    let file_change = matches!(perm.action.as_str(), "edit" | "write");
    let (lines, complete, resource_end) = wrap_scope(&perm.resources, &perm.preview, file_change, text_w, p);
    let preview_count = if perm.preview.is_empty() { 0 } else { lines.len() };
    let content_h = (lines.len().max(1) as f32) * WELL_LINE + 2.0 * WELL_PAD_Y;
    let max_h = if expanded { WELL_EXPANDED_H } else { WELL_COLLAPSED_H };
    let overflow = content_h > WELL_COLLAPSED_H + 0.5;
    let viewport_h = content_h.min(max_h);
    let total_h = viewport_h + if overflow { WELL_BAR_H } else { 0.0 };
    WellMetrics {
        lines: lines.into(),
        text_w,
        complete,
        content_h,
        viewport_h,
        total_h,
        overflow,
        resource_count: perm.resources.len(),
        resource_end,
        preview_count,
    }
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

pub(super) struct ChoiceRow {
    pub hit: super::Hit,
    pub focus: super::FocusTarget,
    pub label: String,
    pub desc: String,
    pub metrics: ChoiceMetrics,
}

pub(super) struct PermissionChoices {
    pub rows: Vec<ChoiceRow>,
    pub scope_complete: bool,
}

/// Measured heights and the exact scope for the permission choice rows.
pub(super) fn permission_choice_rows(perm: &PermissionAsk, inner_w: f32, scale: f32) -> PermissionChoices {
    use super::{FocusTarget, Hit};
    let text_w = (inner_w - 28.0).max(40.0);
    let mut rows = Vec::with_capacity(5);
    let push = |rows: &mut Vec<ChoiceRow>, hit: Hit, focus: FocusTarget, label: String, desc: String| {
        let metrics = measure_choice(&label, &desc, text_w, scale);
        rows.push(ChoiceRow { hit, focus, label, desc, metrics });
    };
    let disclosure = match perm.native_scope {
        Some(crate::opencode_chat::types::NativeScope::WebSearch) => {
            "With SearXNG and Brave configured, a failed or empty search may retry your query with the other provider."
        }
        Some(crate::opencode_chat::types::NativeScope::WebResearch) => {
            "Failed or empty Brave searches may retry through SearXNG if configured."
        }
        _ => "",
    };
    push(&mut rows, Hit::AllowOnce, FocusTarget::AllowOnce, "Yes".into(), disclosure.into());
    let mut scope_complete = true;
    if let Some(folder) = &perm.covers.cache {
        let (scope, complete) = scope_text("Folder:", std::slice::from_ref(folder), &[], text_w, scale);
        scope_complete = complete;
        push(
            &mut rows,
            Hit::AlwaysWide,
            FocusTarget::AlwaysWide,
            "Always allow writing to this build cache and stay in the sandbox".into(),
            format!("{scope}\n{}", claude_switch_agent::sandbox::caches::SHARED),
        );
    }
    if perm.for_session {
        use crate::opencode_chat::types::{NativeScope, SessionCommand};
        let mut desc = String::new();
        let session_label = match (&perm.native_scope, &perm.covers.session) {
            (Some(NativeScope::OutsideFolder { folder, display }), _) => {
                // More than the file's own folder: the whole of it is named.
                if display.starts_with("worktree ") || display.starts_with("repository ") {
                    let (scope, complete) =
                        scope_text("Everything in:", std::slice::from_ref(folder), &[], text_w, scale);
                    scope_complete &= complete;
                    desc = scope;
                }
                format!("Yes, and allow edits in {} for this session", escape_visible(display))
            }
            (Some(NativeScope::WebSearch), _) => "Yes, and allow web search for this session".into(),
            (Some(NativeScope::WebResearch), _) => "Yes, and allow web research for this session".into(),
            (Some(NativeScope::WebFetch { domain }), _) if domain.len() <= 32 => {
                format!("Yes, and allow {} for this session", escape_visible(domain))
            }
            (Some(NativeScope::WebFetch { domain }), _) => {
                let (scope, complete) = scope_text("Domain:", std::slice::from_ref(domain), &[], text_w, scale);
                scope_complete &= complete;
                desc = scope;
                "Yes, and allow this domain for this session".into()
            }
            (_, Some(SessionCommand::Exact { outside: false })) => {
                "Yes, and allow this exact command for this session".into()
            }
            (_, Some(SessionCommand::Exact { outside: true })) => {
                "Yes, and allow this exact command outside the sandbox for this session".into()
            }
            (_, Some(SessionCommand::OutsidePrefixes(prefixes))) => match prefixes.as_slice() {
                [prefix] if prefix.len() <= 24 => {
                    format!(
                        "Yes, and allow commands starting with {} outside the sandbox for this session",
                        escape_visible(prefix)
                    )
                }
                _ => {
                    let (scope, complete) = scope_text("Starting with:", prefixes, &[], text_w, scale);
                    scope_complete &= complete;
                    desc = scope;
                    let these = if prefixes.len() == 1 { "this" } else { "these" };
                    format!("Yes, and allow commands starting with {these}, outside the sandbox, for this session")
                }
            },
            _ => "Yes, and allow for this session".into(),
        };
        // A subagent's card: the approval is the whole chat's.
        if perm.subagent.as_deref().is_some_and(|s| !s.is_empty()) {
            if !desc.is_empty() {
                desc.push('\n');
            }
            desc.push_str("For the chat and all its subagents.");
        }
        push(&mut rows, Hit::AllowForSession, FocusTarget::AllowForSession, session_label, desc);
    }
    if let Some(native) = &perm.native_scope {
        use crate::opencode_chat::types::NativeScope;
        match native {
            NativeScope::Shell => {
                let exact = &perm.covers.exact;
                let all_exact = !perm.save.is_empty() && exact.len() == perm.save.len() && !exact.contains(&false);
                let marks: &[bool] = if all_exact { &[] } else { exact };
                let (scope, complete) = scope_text("For this project:", &perm.save, marks, text_w, scale);
                scope_complete &= complete;
                let title = match (all_exact, perm.save.len()) {
                    (true, 1) => "Yes, and don't ask again for this exact command",
                    (true, _) => "Yes, and don't ask again for these exact commands",
                    (false, _) => "Yes, and don't ask again for commands starting with",
                };
                push(&mut rows, Hit::AlwaysAllow, FocusTarget::AlwaysAllow, title.into(), scope);
                push(
                    &mut rows,
                    Hit::AlwaysWide,
                    FocusTarget::AlwaysWide,
                    "Yes, and don't ask again for shell commands in this folder".into(),
                    String::new(),
                );
            }
            NativeScope::OutsideShell { prefixes } => {
                let (label, mut desc, complete) = match prefixes.as_slice() {
                    [prefix] if prefix.len() <= 24 => (
                        format!(
                            "Yes, and don't ask again for commands starting with {} outside the sandbox",
                            escape_visible(prefix)
                        ),
                        "For this project. ".to_owned(),
                        true,
                    ),
                    _ => {
                        let (scope, complete) = save_scope_text(&perm.save, text_w, scale);
                        let these = if prefixes.len() == 1 { "this" } else { "these" };
                        (
                            format!("Yes, and don't ask again for commands starting with {these}, outside the sandbox"),
                            format!("{scope}\n"),
                            complete,
                        )
                    }
                };
                desc.push_str("Also scripts whose every command starts with an allowed prefix.");
                scope_complete &= complete;
                push(&mut rows, Hit::AlwaysAllow, FocusTarget::AlwaysAllow, label, desc);
            }
            NativeScope::Mcp { server, tool } => {
                let server = scope_literal(server);
                let tool = scope_literal(tool);
                push(
                    &mut rows,
                    Hit::AlwaysAllow,
                    FocusTarget::AlwaysAllow,
                    format!("Yes, and don't ask again for {tool} from {server}"),
                    String::new(),
                );
                push(
                    &mut rows,
                    Hit::AlwaysWide,
                    FocusTarget::AlwaysWide,
                    format!("Yes, and don't ask again for every tool from {server}"),
                    String::new(),
                );
            }
            NativeScope::WebFetch { domain } => {
                let (label, desc, complete) = if domain.len() <= 32 {
                    (format!("Yes, and don't ask again for {}", escape_visible(domain)), String::new(), true)
                } else {
                    let (scope, complete) = save_scope_text(&perm.save, text_w, scale);
                    ("Yes, and don't ask again for this domain".into(), scope, complete)
                };
                scope_complete &= complete;
                push(&mut rows, Hit::AlwaysAllow, FocusTarget::AlwaysAllow, label, desc);
            }
            NativeScope::WebSearch => {
                push(
                    &mut rows,
                    Hit::AlwaysAllow,
                    FocusTarget::AlwaysAllow,
                    "Yes, and don't ask again for web search".into(),
                    String::new(),
                );
            }
            NativeScope::WebResearch => {
                push(
                    &mut rows,
                    Hit::AlwaysAllow,
                    FocusTarget::AlwaysAllow,
                    "Yes, and don't ask again for web research".into(),
                    String::new(),
                );
            }
            NativeScope::OutsideFolder { display, .. } => {
                let (scope, complete) = save_scope_text(&perm.save, text_w, scale);
                scope_complete &= complete;
                push(
                    &mut rows,
                    Hit::AlwaysAllow,
                    FocusTarget::AlwaysAllow,
                    format!("Yes, and don't ask again for edits in {}", escape_visible(display)),
                    scope,
                );
            }
        }
    } else if !perm.save.is_empty() {
        let title = if perm.for_session && perm.message.as_deref().is_some_and(|m| m.contains("outside the sandbox")) {
            "Yes, and don't ask again outside the sandbox"
        } else {
            "Yes, and don't ask again"
        };
        let (scope, complete) = save_scope_text(&perm.save, text_w, scale);
        scope_complete &= complete;
        push(&mut rows, Hit::AlwaysAllow, FocusTarget::AlwaysAllow, title.into(), scope);
    }
    push(&mut rows, Hit::Reject, FocusTarget::Reject, "No".into(), String::new());
    PermissionChoices { rows, scope_complete }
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

/// Returns natural height, capped height and room for a usable decision.
pub(super) fn measure_card_height(
    ask: &Ask,
    draft: Option<&FormDraft>,
    well: Option<&WellMetrics>,
    status: Option<&(String, bool)>,
    width: f32,
    p: &mut Painter,
) -> (f32, f32, f32) {
    let minimum;
    let inner_w = (width - 2.0 * INSET).max(40.0);
    let scale = p.scale;
    let mut h = TOP_PAD + HEAD_H + HEAD_GAP;
    match ask {
        Ask::Permission(perm) => {
            if let Some(sub) = perm.subagent.as_deref().filter(|s| !s.is_empty()) {
                h += text_height(&format!("Subagent: {sub}"), scale, inner_w - 30., CHIP_SIZE, true).max(SUBAGENT_H)
                    + SUBAGENT_GAP;
            }
        }
        Ask::Form(form) if form.subagent.as_deref().is_some_and(|s| !s.is_empty()) => h += SUBAGENT_H + SUBAGENT_GAP,
        _ => {}
    }
    match ask {
        Ask::Permission(perm) => {
            if let Some(msg) = perm.message.as_deref().filter(|m| !m.trim().is_empty()) {
                h += text_height(msg, scale, inner_w, BODY_SIZE, false) + 8.0;
            }
            if let Some(well) = well {
                h += well.total_h + WELL_GAP;
            }
            if perm.incomplete {
                h += text_height(INCOMPLETE_SCOPE_TEXT, scale, inner_w, NOTE_SIZE, false) + 8.0;
            }
            h += text_height("Do you want to proceed?", scale, inner_w, CHOICE_SIZE, true) + 8.0;
            let choices = permission_choice_rows(perm, inner_w, scale);
            // Approval requires the entire scope and the first action on screen together.
            let approval_bottom = h + choices.rows[0].metrics.row_h;
            h += choices.rows.iter().map(|r| r.metrics.row_h).sum::<f32>() + 10.0;
            h += FIELD_H + 10.0;
            let footer_start = h;
            if let Some((text, _)) = status {
                h += text_height(text, scale, inner_w, NOTE_SIZE, false).max(STATUS_H) + 4.0;
            }
            h += FOOT_H + BOTTOM_PAD;
            minimum = approval_bottom + 6.0 + (h - footer_start);
        }
        Ask::Form(form) => {
            let footer = measure_form_footer_height(form, status, inner_w, p) + BOTTOM_PAD;
            minimum = h + 10.0 + CHOICE_MIN_H * 2.0 + footer;
            h += measure_form_body_height(form, draft, inner_w, scale) + footer;
        }
    }
    let natural = h.ceil();
    (natural, natural.min(MAX_CARD_H), minimum.ceil().min(natural))
}

pub(super) fn form_intro(form: &FormAsk) -> impl Iterator<Item = (&str, f32, bool)> {
    [(form.title.as_str(), ASK_SIZE, true), (form.description.as_str(), BODY_SIZE, false)]
        .into_iter()
        .filter(|(text, _, _)| !text.trim().is_empty())
}

pub(super) fn measure_form_body_height(form: &FormAsk, draft: Option<&FormDraft>, inner_w: f32, scale: f32) -> f32 {
    let mut h = 0.0;
    for (text, size, semibold) in form_intro(form) {
        h += text_height(text, scale, inner_w, size, semibold) + 10.0;
    }
    match &form.fields {
        None => {
            h += text_height(UNAVAILABLE_TEXT, scale, inner_w, BODY_SIZE, false) + 12.0;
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
    h += if form.fields.is_some() { action_buttons_height("Send answer", "Dismiss", inner_w, p) } else { BUTTON_H };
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

#[test]
fn argument_bar_counts_wrapped_lines_instead_of_arguments() {
    use crate::opencode_chat::types::AskKey;
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    let mut bmp = Bitmap::new(500, 300);
    let mut gfx = Gfx::new();
    let mut painter = Painter::new(&mut bmp, &mut gfx, 1.);
    let card = PermissionAsk {
        key: AskKey { session: "ses_1".into(), id: "call".into(), revision: 1 },
        action: "mcp__server__run".into(),
        resources: vec!["echo".into()],
        preview: std::sync::Arc::new(vec![format!(r#""argument": "{}""#, "x".repeat(2000))]),
        subagent: None,
        save: vec![],
        message: None,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete: false,
    };
    let well = measure_well(&card, 440., false, &mut painter);
    assert!(well.overflow && well.lines.len() > 8);
    assert_eq!(well.preview_count, well.lines.len());
    assert_eq!(well.resource_end, well.lines.last().unwrap().content.end);
}
