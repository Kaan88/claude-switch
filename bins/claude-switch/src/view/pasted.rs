//! Long-paste cards shared by the Claude and OpenCode message boxes.
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::theme::Palette;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

/// Claude Code's own size for its `[Pasted text #n +m lines]` marker (2.1.346, measured): more
/// than 800 characters (UTF-16 units) or more than two line breaks.
const MAX_CHARS: usize = 800;
const MAX_BREAKS: usize = 2;
/// A display slot. The same character in user text remains ordinary text.
pub(in crate::view) const SLOT: &str = "\u{fffc}";
/// What the message box draws for a mark: a small pill in the text.
pub(in crate::view) const MARK_LABEL: &str = "Pasted text";

/// A paste that becomes a card: one Claude Code would show as its marker. The line breaks around
/// it are not counted: Claude Code's own measure leaves them out.
pub(in crate::view) fn long(text: &str) -> bool {
    let text = text.trim_matches(['\n', '\r']);
    text.encode_utf16().count() > MAX_CHARS || line_breaks(text) > MAX_BREAKS
}

/// CRLF counts as one break. Lone CR and LF each count as one as well.
pub(in crate::view) fn line_breaks(text: &str) -> usize {
    text.match_indices(['\r', '\n']).filter(|&(at, ending)| ending == "\n" || !text[at + 1..].starts_with('\n')).count()
}

/// First nonblank line and line count, shared by drafts and sent cards.
pub(in crate::view) fn paste_summary(text: &str) -> (&str, usize) {
    let first = text.split(['\r', '\n']).map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let lines = (line_breaks(text) + usize::from(!text.ends_with(['\r', '\n']))).max(1);
    (first, lines)
}

/// A long paste kept as a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::view) struct Paste {
    pub text: Arc<str>,
    /// The first line that is not blank, cut short for the card.
    first: String,
    /// Counted once, when the card is made: a big paste is not counted again on each redraw.
    lines: usize,
    /// "Pasted text · 40 lines".
    detail: String,
}

impl Paste {
    pub(in crate::view) fn new(text: impl Into<Arc<str>>) -> Self {
        let text: Arc<str> = text.into();
        let (first, lines) = paste_summary(&text);
        let first = first.chars().take(80).collect();
        let detail = if lines > 1 { format!("{MARK_LABEL} · {lines} lines") } else { MARK_LABEL.to_owned() };
        Paste { text, first, lines, detail }
    }

    /// The card's first line and its number of lines.
    pub fn summary(&self) -> (&str, usize) {
        (&self.first, self.lines)
    }

    /// "Pasted text · 40 lines".
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// Card positions in a draft or undo snapshot, in byte order.
pub(in crate::view) type Pastes = BTreeMap<usize, Arc<Paste>>;

pub(super) fn command(text: &str) -> bool {
    text.trim_start().starts_with(['/', '!'])
}

/// Shift surviving cards after a replacement in display coordinates.
pub(super) fn replace(pastes: &mut Pastes, range: Range<usize>, len: usize) {
    let mut affected = pastes.split_off(&range.start);
    let after = affected.split_off(&range.end);
    pastes.extend(after.into_iter().map(|(at, paste)| (at - range.end + range.start + len, paste)));
}

/// Replace only recorded marks. Literal occurrences of the display character are ordinary text.
pub(super) fn expand(text: &str, pastes: &Pastes, range: Range<usize>, slot: &str) -> (String, Vec<Range<usize>>) {
    let mut out = String::new();
    let mut spans = Vec::new();
    let mut start = range.start;
    for (&at, paste) in pastes.range(range.clone()) {
        out.push_str(&text[start..at]);
        spans.push(out.len()..out.len() + paste.text.len());
        out.push_str(&paste.text);
        start = at + slot.len();
    }
    out.push_str(&text[start..range.end]);
    (out, spans)
}

pub(super) const PASTE_CARD_W: f32 = 270.0;
const SHOW_IN_FIELD: &str = "Show in text field ›";

/// Targets in paint order: open the viewer, show in the field, remove.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw<T: Copy + PartialEq>(
    p: &mut Painter,
    pal: &Palette,
    card: Rect,
    paste: &Paste,
    editable: bool,
    hover: Option<T>,
    targets: [T; 3],
    hits: &mut Vec<(Rect, T)>,
) {
    let [open, unpaste, remove] = targets;
    p.rbox(card, 6.0, if hover == Some(open) { pal.hover } else { pal.bar });
    hits.push((card, open));
    let icon = Rect::new(card.x + 7.0, card.y + 8.0, 26.0, 26.0);
    p.rbox(icon, 5.0, pal.on);
    p.icon(mdshared_ui::glyph::DOC, 13.0, icon.cx(), icon.cy(), pal.accent);

    let x = icon.right() + 8.0;
    let right = card.right() - if editable { 20.0 } else { 7.0 };
    let (first, _) = paste.summary();
    p.text(Face::Semibold, 11.5, x, card.y + 14.0, first, pal.text, (right - x).max(0.0));
    let row = card.y + 29.0;
    if !editable {
        p.text(Face::Ui, 10.5, x, row, paste.detail(), pal.muted, (right - x).max(0.0));
        return;
    }
    let link_w = p.measure(Face::Ui, 10.5, SHOW_IN_FIELD);
    let room = card.right() - 7.0 - x - link_w - 8.0;
    // As much of "Pasted text · N lines" as leaves the link its room.
    let shown = [paste.detail(), "Pasted text"].into_iter().find(|d| p.measure(Face::Ui, 10.5, d) <= room);
    let link_x = match shown {
        Some(d) => {
            p.text(Face::Ui, 10.5, x, row, d, pal.muted, room);
            x + p.measure(Face::Ui, 10.5, d) + 8.0
        }
        None => x,
    };
    let link = Rect::new(link_x, row - 8.0, link_w.min(card.right() - 7.0 - link_x).max(0.0), 16.0);

    let ink = if hover == Some(unpaste) { pal.text } else { pal.accent };
    p.text(Face::Ui, 10.5, link.x, row, SHOW_IN_FIELD, ink, link.w);
    hits.push((link, unpaste));
    let close = Rect::new(card.right() - 17.0, card.y, 17.0, 17.0);
    crate::view::chat::button(p, pal, close, "×", hover == Some(remove), false);
    hits.push((close, remove));
}
