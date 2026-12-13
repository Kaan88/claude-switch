//! Long pastes in the message box: a card instead of the text itself, standing in the draft where
//! it was pasted, so that Claude Code records it in its own tags and the sent message shows the
//! same card (owner, 2026-12-13; `ui::rows::PasteCard`).
//!
//! A card is one character of the draft, its **mark** (a private-use character of its own), so the
//! draft's text, selection, caret and undo all treat it as one character: a paste goes in at the
//! caret in place of the selection, as any text does, Backspace or Cut takes it out, and Ctrl+Z
//! brings it back. The paste itself is kept beside (`editor::ComposerEditor::pastes`), exactly as
//! the box keeps text, and is put back where its mark stands when the draft is sent, copied or
//! saved. What goes to Claude Code is what the user pasted, where they pasted it.

use std::ops::Range;
use std::sync::Arc;

use claude_switch_core::pastes;
use claude_switch_core::transcript::{ItemId, ItemKind};

use super::Chat;
use super::submission::screen::PASTES_APART;
use crate::view::model::Model;

/// Claude Code's own size for its `[Pasted text #n +m lines]` marker (2.1.346, measured): more
/// than 800 characters (UTF-16 units) or more than two line breaks.
const MAX_CHARS: usize = 800;
const MAX_BREAKS: usize = 2;
/// The marks: the Basic Multilingual Plane's private-use area, one character for each card.
const FIRST_MARK: u32 = 0xE000;
const MARK_COUNT: u32 = 0x1900;
/// What the message box draws for a mark: a small pill in the text.
pub(super) const MARK_LABEL: &str = "Pasted text";

/// A paste that becomes a card: one Claude Code would show as its marker. The line breaks around
/// it are not counted: Claude Code's own measure leaves them out.
pub(super) fn long(text: &str) -> bool {
    let text = text.trim_matches(['\n', '\r']);
    text.encode_utf16().count() > MAX_CHARS || text.matches('\n').count() > MAX_BREAKS
}

/// Whether `c` stands for a card.
pub(super) fn is_mark(c: char) -> bool {
    (FIRST_MARK..FIRST_MARK + MARK_COUNT).contains(&(c as u32))
}

/// Whether `text` holds the mark of a card.
pub(super) fn has_mark(text: &str) -> bool {
    text.chars().any(is_mark)
}

/// The mark of the card number `n`.
pub(super) fn mark(n: usize) -> char {
    char::from_u32(FIRST_MARK + n as u32).expect("a card's number is below MARK_COUNT")
}

/// A paste as the box keeps text: line breaks as `\n`, tabs, and no other control character (the
/// terminal cannot take one, and the box would show a box for it). Nothing else changes, and no
/// space or blank line is trimmed: this is what is sent.
pub(super) fn kept(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    text.chars().filter(|&c| !is_mark(c) && (!c.is_control() || matches!(c, '\n' | '\t'))).collect()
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
        let first: String =
            text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("").chars().take(80).collect();
        let lines = text.lines().count().max(1);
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

/// The cards of one draft's history, by number. A card stays while undo or redo can bring its
/// mark back; what nothing can bring back is let go, and its number used again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Pastes {
    cards: Vec<Option<Paste>>,
}

impl Pastes {
    /// A new card for `text`, and the mark that stands for it; `None` when the numbers are used
    /// up, and the paste stays text.
    fn push(&mut self, text: String) -> Option<char> {
        let at = self.cards.iter().position(Option::is_none).unwrap_or(self.cards.len());
        if at as u32 >= MARK_COUNT {
            return None;
        }
        let paste = Paste::new(text);
        if at == self.cards.len() {
            self.cards.push(Some(paste));
        } else {
            self.cards[at] = Some(paste);
        }
        Some(mark(at))
    }

    /// How many numbers were ever used.
    pub(super) fn len(&self) -> usize {
        self.cards.len()
    }

    pub(super) fn get(&self, mark: char) -> Option<&Paste> {
        self.cards.get(mark as usize - FIRST_MARK as usize).and_then(Option::as_ref)
    }

    /// The cards whose marks stand in the draft's `text`, by number.
    pub(super) fn numbers(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.cards.len()).filter(|&n| self.cards[n].is_some())
    }

    /// Forgets the card number `n`, whose mark nothing can bring back.
    pub(super) fn forget(&mut self, n: usize) {
        self.cards[n] = None;
    }
}

/// A part of a draft in the order it is sent.
#[derive(Clone, Copy, Debug)]
pub(super) enum Part<'a> {
    /// What the user typed, between the pastes.
    Typed(&'a str),
    Paste(&'a Paste),
}

/// A message sent with cards, waiting for the transcript's record of it: its text as sent, where
/// its pastes stand in it, the session and reading of the transcript, and where that transcript
/// ended when it went (only a prompt written after it can be its record).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SentPastes {
    text: String,
    pastes: Vec<Range<usize>>,
    session: Option<String>,
    generation: u64,
    floor: u64,
}

/// How many sent messages wait for their record at most; the oldest go first.
const MOST_PENDING: usize = 8;

/// What was sent for a draft with cards: the parts between the separators of `expected`, every
/// second one a paste (`submission::message_bytes`).
pub(super) fn sent(expected: &str) -> Option<(String, Vec<Range<usize>>)> {
    if !expected.contains(PASTES_APART) {
        return None;
    }
    let mut text = String::new();
    let mut pastes = Vec::new();
    for (i, part) in expected.split(PASTES_APART).enumerate() {
        // What Switch put in front of the message (goal-over notice) is not part of the prompt.
        let part = if i == 0 { claude_switch_core::goal::without_over_notice(part) } else { part };
        let start = text.len();
        text.push_str(part);
        if i % 2 == 1 {
            pastes.push(start..text.len());
        }
    }
    Some((text, pastes))
}

impl Chat {
    /// The draft's cards and where their marks stand, in the order of its text.
    fn marks(&self) -> impl Iterator<Item = (usize, usize, &Paste)> + '_ {
        self.editor.text.char_indices().filter_map(|(at, c)| {
            if !is_mark(c) {
                return None;
            }
            self.editor.pastes.get(c).map(|paste| (at, at + c.len_utf8(), paste))
        })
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

    /// A long paste as a card, in place of the selection at the caret. False when the draft has
    /// held more cards than there are marks: the caller then pastes the text.
    pub(super) fn paste_card(&mut self, text: String) -> bool {
        match self.editor.pastes.push(text) {
            Some(mark) => {
                self.editor.paste_mark(mark);
                true
            }
            None => false,
        }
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

    /// A message with cards went to Claude Code: its record is looked for in the transcript.
    pub(super) fn note_pastes(
        &mut self,
        text: String,
        pastes: Vec<Range<usize>>,
        session: Option<&str>,
        generation: u64,
        floor: u64,
    ) {
        if pastes.is_empty() {
            return;
        }
        self.pastes_pending.push(SentPastes { text, pastes, session: session.map(str::to_owned), generation, floor });
        if self.pastes_pending.len() > MOST_PENDING {
            self.pastes_pending.remove(0);
        }
    }

    /// Pairs the sent messages with cards with the prompts the transcript records for them
    /// (`pastes::placed`): each with the offset of its prompt and the pasted ranges in the
    /// prompt's text, for the caller to keep, under the session shown now (a message sent
    /// before its session was named is paired all the same). A message of another session or
    /// reading is not looked for, and waits.
    pub(in crate::view) fn pair_pastes(&mut self, model: &Model, session: Option<&str>) {
        let mut paired = Vec::new();
        self.pastes_pending.retain(|sent| {
            // Another reading of the transcript is not this message's; a session named at the
            // send that is not this one is not either (one not named yet may be).
            if sent.generation != model.chat.generation
                || sent.session.as_deref().is_some_and(|sent| Some(sent) != session)
            {
                return true;
            }
            let from = ItemId { offset: sent.floor.saturating_sub(1), block: 0 };
            let found = model.items.range(from..).find_map(|(id, item)| match &item.kind {
                ItemKind::Prompt { text, pastes, synthetic: false, .. } => {
                    pastes::placed(text, pastes, &sent.text, &sent.pastes).map(|ranges| (id.offset, ranges))
                }
                _ => None,
            });
            match found {
                Some(found) => {
                    paired.push(found);
                    false
                }
                None => true,
            }
        });
        self.pastes_paired.extend(paired);
    }

    /// The records paired since the last look (`pair_pastes`), for the caller to keep.
    pub(in crate::view) fn take_paired_pastes(&mut self) -> Vec<(u64, Vec<Range<usize>>)> {
        std::mem::take(&mut self.pastes_paired)
    }
}
