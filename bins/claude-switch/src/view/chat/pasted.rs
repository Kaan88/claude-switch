//! Long pastes in the message box: a card instead of the text itself, standing in the draft where
//! it was pasted, so that Claude Code records it in its own tags and the sent message shows the
//! same card (owner, 2026-12-13; `ui::rows::PasteCard`).
//!
//! A display slot supplies one caret step. Only its recorded byte position identifies a card.

use std::collections::BTreeMap;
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

/// First nonblank line and line count, shared by drafts and sent cards.
pub(in crate::view) fn paste_summary(text: &str) -> (&str, usize) {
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

/// A message waiting for the transcript's record of it: its text as sent, where
/// its pastes stand in it, the session and reading of the transcript, and where that transcript
/// ended when it went (only a prompt written after it can be its record).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SentPastes {
    text: String,
    pastes: Vec<Range<usize>>,
    session: Option<String>,
    generation: u64,
    floor: u64,
    source: PasteSource,
    id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PasteSource {
    Terminal,
    Json(String),
}

/// How many sent messages wait for their record at most.
const MOST_PENDING: usize = 64;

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

    /// Terminal sends reserve prompts in order, including those without cards. JSON sends
    /// have a UUID, so only those with cards need to wait for a prompt.
    pub(super) fn note_pastes(
        &mut self,
        text: String,
        pastes: Vec<Range<usize>>,
        session: Option<&str>,
        generation: u64,
        floor: u64,
        source: PasteSource,
    ) -> Option<u64> {
        if pastes.is_empty() && matches!(source, PasteSource::Json(_)) {
            return None;
        }
        if self.pastes_pending.len() >= MOST_PENDING {
            if let Some(at) = self.pastes_pending.iter().position(|sent| matches!(sent.source, PasteSource::Json(_))) {
                self.pastes_pending.remove(at);
            } else if matches!(source, PasteSource::Terminal) {
                // Never evict an older terminal reservation while a newer card could steal its prompt.
                return None;
            }
        }
        self.paste_send_id = self.paste_send_id.wrapping_add(1);
        let id = self.paste_send_id;
        self.pastes_pending.push(SentPastes {
            text,
            pastes,
            session: session.map(str::to_owned),
            generation,
            floor,
            source,
            id,
        });
        Some(id)
    }

    pub(super) fn cancel_json_pastes(&mut self, ids: &[String]) {
        self.pastes_pending.retain(|sent| {
            !matches!(&sent.source, PasteSource::Json(uuid) if ids.iter().any(|id| id.eq_ignore_ascii_case(uuid)))
        });
    }

    pub(super) fn cancel_terminal_paste(&mut self, id: u64) {
        self.pastes_pending.retain(|sent| sent.id != id);
    }

    /// Reserves terminal prompt offsets in send order. JSON prompts carry the sender’s UUID.
    pub(in crate::view) fn pair_pastes(&mut self, model: &Model, session: Option<&str>) {
        let Some(session) = session.filter(|_| model.agent.is_none()) else { return };
        let generation = model.chat.generation;
        let mut last = self.paste_terminal_offset.filter(|(g, _)| *g == generation).map(|(_, at)| at);
        let mut terminal_paired = None;
        let mut expired_at = None;
        self.pastes_pending.retain(|sent| {
            if sent.generation != generation || sent.session.as_deref().is_some_and(|s| s != session) {
                return true;
            }
            let terminal = matches!(sent.source, PasteSource::Terminal);
            let floor = if terminal { sent.floor.max(last.map_or(0, |at| at.saturating_add(1))) } else { sent.floor };
            // Another terminal send may match the prompt that closed the previous window.
            let floor = if terminal { floor.max(expired_at.unwrap_or(0)) } else { floor };
            let from = ItemId { offset: floor, block: 0 };
            for (id, item) in model.items.range(from..) {
                let ItemKind::Prompt { text, uuid, pastes, pictures, synthetic: false, queued } = &item.kind else {
                    continue;
                };
                if let PasteSource::Json(sent_uuid) = &sent.source
                    && !uuid.as_ref().is_some_and(|uuid| uuid.eq_ignore_ascii_case(sent_uuid))
                {
                    continue;
                }
                if let Some(ranges) = pastes::placed(text, pastes, &sent.text, &sent.pastes, pictures.len()) {
                    if terminal {
                        last = Some(id.offset);
                        terminal_paired = Some(sent.id);
                    }
                    if !ranges.is_empty() {
                        self.pastes_paired.push((id.offset, ranges));
                    }
                    return false;
                }
                // A terminal send can appear in the running turn’s queue or start the next turn.
                // Once that turn’s prompt is present, a still-unmatched send has missed its window.
                if terminal && !queued && expired_at != Some(id.offset) {
                    expired_at = Some(id.offset);
                    return false;
                }
            }
            true
        });
        if let Some(at) = expired_at {
            last = Some(last.map_or(at, |prev| prev.max(at)));
        }
        // A newer queued send can be recorded before the next turn starts. Its reservation
        // closes the window for older terminal sends still waiting for a match.
        if let Some(paired) = terminal_paired {
            self.pastes_pending.retain(|sent| !matches!(sent.source, PasteSource::Terminal) || sent.id > paired);
        }
        self.paste_terminal_offset = last.map(|at| (generation, at));
    }

    /// The records paired since the last look (`pair_pastes`), for the caller to keep.
    pub(in crate::view) fn take_paired_pastes(&mut self) -> Vec<(u64, Vec<Range<usize>>)> {
        std::mem::take(&mut self.pastes_paired)
    }
}
