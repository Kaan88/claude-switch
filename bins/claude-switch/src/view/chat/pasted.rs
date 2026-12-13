//! Long pastes in the composer. Each card stands where its text was pasted.
//!
//! A display slot supplies one caret step. Only its recorded byte position identifies a card.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::Chat;

/// Claude Code's own size for its `[Pasted text #n +m lines]` marker (2.1.346, measured): more
/// than 800 characters (UTF-16 units) or more than two line breaks.
const MAX_CHARS: usize = 800;
const MAX_BREAKS: usize = 2;
/// A display slot. The same character in user text remains ordinary text.
pub(super) const SLOT: &str = "\u{fffc}";
/// What the message box draws for a mark: a small pill in the text.
pub(super) const MARK_LABEL: &str = "Pasted text";

/// A paste that becomes a card: one Claude Code would show as its marker. The line breaks around
/// it are not counted: Claude Code's own measure leaves them out.
pub(super) fn long(text: &str) -> bool {
    let text = text.trim_matches(['\n', '\r']);
    text.encode_utf16().count() > MAX_CHARS || line_breaks(text) > MAX_BREAKS
}

/// CRLF counts as one break. Lone CR and LF each count as one as well.
pub(in crate::view) fn line_breaks(text: &str) -> usize {
    text.match_indices(['\r', '\n']).filter(|&(at, ending)| ending == "\n" || !text[at + 1..].starts_with('\n')).count()
}

/// First nonblank line and line count for a draft card.
fn paste_summary(text: &str) -> (&str, usize) {
    let first = text.split(['\r', '\n']).map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let lines = (line_breaks(text) + usize::from(!text.ends_with(['\r', '\n']))).max(1);
    (first, lines)
}

/// A long paste kept as a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Paste {
    pub text: Arc<str>,
    /// The first line that is not blank, cut short for the card.
    first: String,
    /// Counted once, when the card is made: a big paste is not counted again on each redraw.
    lines: usize,
    /// "Pasted text · 40 lines".
    detail: String,
}

impl Paste {
    pub(super) fn new(text: impl Into<Arc<str>>) -> Self {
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
pub(super) type Pastes = BTreeMap<usize, Arc<Paste>>;

/// A part of a draft in the order it is sent.
#[derive(Clone, Copy, Debug)]
pub(super) enum Part<'a> {
    /// What the user typed, between the pastes.
    Typed(&'a str),
    Paste(&'a Paste),
}

impl Chat {
    /// The draft's cards and where their marks stand, in the order of its text.
    fn marks(&self) -> impl Iterator<Item = (usize, usize, &Paste)> + '_ {
        self.editor.pastes.iter().map(|(&at, paste)| (at, at + SLOT.len(), paste.as_ref()))
    }

    /// The draft's cards in the order their marks stand in its text: each with its number among
    /// them, which names it to the strip's controls.
    pub(super) fn cards(&self) -> impl Iterator<Item = (usize, &Paste)> + '_ {
        self.marks().enumerate().map(|(i, (_, _, paste))| (i, paste))
    }

    /// The number of cards in the draft.
    pub(super) fn card_count(&self) -> usize {
        self.marks().count()
    }

    /// Whether the draft holds a card.
    pub(super) fn pasted(&self) -> bool {
        self.card_count() > 0
    }

    /// The draft in the order it is sent: what was typed, and each long paste where it stands.
    pub(super) fn parts(&self) -> Vec<Part<'_>> {
        let mut parts = Vec::new();
        let mut start = 0;
        for (at, end, paste) in self.marks() {
            parts.push(Part::Typed(&self.editor.text[start..at]));
            parts.push(Part::Paste(paste));
            start = end;
        }
        parts.push(Part::Typed(&self.editor.text[start..]));
        parts
    }

    /// The draft as one text, its pastes where their marks stand: what goes to a subagent, and
    /// what a saved tab, a queued draft and the clipboard keep.
    pub(super) fn draft_text(&self) -> String {
        let mut out = String::with_capacity(self.editor.text.len());
        for part in self.parts() {
            match part {
                Part::Typed(text) => out.push_str(text),
                Part::Paste(paste) => out.push_str(&paste.text),
            }
        }
        out
    }

    /// A long paste as a card, in place of the selection at the caret.
    pub(super) fn paste_card(&mut self, text: String) {
        self.editor.paste_card(Arc::new(Paste::new(text)));
    }

    /// "Show in text field": the card's text in place of its mark, one undo step that Ctrl+Z
    /// reverses exactly (the card is back where it stood).
    pub(super) fn unpaste(&mut self, i: usize) {
        self.recall.end();
        let Some((at, end, paste)) = self.marks().nth(i) else { return };
        let text = Arc::clone(&paste.text);
        self.editor.swap(at..end, &text);
        self.clear_clipboard_offer();
        self.chip_page = self.chip_page.min(self.attachment_pages() - 1);
        if self.error.is_some_and(super::submission::attachment_error) && self.chips.is_empty() && !self.pasted() {
            self.error = None;
        }
    }

    /// Takes the card out of the draft as deleting its mark does: one undo step.
    pub(super) fn remove_card(&mut self, i: usize) {
        self.recall.end();
        let Some((at, end, _)) = self.marks().nth(i) else { return };
        self.editor.swap(at..end, "");
        self.clear_clipboard_offer();
        self.chip_page = self.chip_page.min(self.attachment_pages() - 1);
        if self.error.is_some_and(super::submission::attachment_error) && self.chips.is_empty() && !self.pasted() {
            self.error = None;
        }
    }

    /// The card's text for the viewer, with its detail.
    pub(super) fn card_text(&self, i: usize) -> Option<(String, Arc<str>)> {
        self.marks().nth(i).map(|(_, _, paste)| (paste.detail().to_owned(), Arc::clone(&paste.text)))
    }

    /// Tests: what Send writes for the draft, and the text the echo waits for.
    #[cfg(test)]
    pub(super) fn send_draft(&self) -> Option<(Vec<u8>, String)> {
        super::submission::message_bytes(&self.chips, &self.parts(), false)
    }
}
