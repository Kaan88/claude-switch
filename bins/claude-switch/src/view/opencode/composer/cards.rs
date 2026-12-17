//! A TextArea owns the text and all keyboard, IME and pointer editing. Follow its
//! undo step IDs so the cards move with exactly the same edits, including menu undo.
use std::cell::OnceCell;
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use mdshared_ui::textarea::{MAX_UNDO_BYTES, Outcome, StepId, TextArea, UndoEvent};
use unicode_segmentation::UnicodeSegmentation;

use super::{Composer, ComposerAction, DRAFT_LIMIT_MSG, ToolbarHit};
use crate::opencode_chat::types::{MAX_PASTES, PromptText};
use crate::view::pasted::{self, Paste, Pastes};

// TextArea lays out plain text. Give its one-grapheme slot a visible document glyph.
const MARK: &str = "📄";

#[derive(Clone, Default)]
struct Snapshot {
    marks: Pastes,
    // TextArea displays cleaned text. Keep the exact bytes behind a revealed
    // span until the first edit inside it (display length, original paste).
    shown: BTreeMap<usize, (usize, Arc<Paste>)>,
}

impl Snapshot {
    /// Record the source only if the display cannot represent it verbatim.
    fn push_plain(&mut self, display: &mut String, base: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        let clean = TextArea::with_text(text);
        let visible = if clean.is_empty() { "�" } else { clean.text() };
        if visible != text {
            self.shown.insert(base + display.len(), (visible.len(), Arc::new(Paste::new(text))));
        }
        display.push_str(visible);
    }

    fn replace(&mut self, range: Range<usize>, len: usize) {
        pasted::replace(&mut self.marks, range.clone(), len);
        self.shown.retain(|&at, (size, _)| at >= range.end || at + *size <= range.start);
        pasted::replace(&mut self.shown, range, len);
    }

    fn expand(&self, text: &str, range: Range<usize>) -> PromptText {
        let mut draft = PromptText::default();
        let mut start = range.start;
        for (&at, (size, paste)) in self.shown.range(range.clone()) {
            if at + size > range.end {
                break;
            }
            self.append(&mut draft, text, start..at);
            draft.full.push_str(&paste.text);
            start = at + size;
        }
        self.append(&mut draft, text, start..range.end);
        draft
    }

    fn append(&self, draft: &mut PromptText, text: &str, range: Range<usize>) {
        let (full, pastes) = pasted::expand(text, &self.marks, range, MARK);
        if draft.is_empty() {
            *draft = PromptText { full, pastes };
            return;
        }
        let offset = draft.len();
        draft.full.push_str(&full);
        draft.pastes.extend(pastes.into_iter().map(|r| offset + r.start..offset + r.end));
    }

    fn bodies(&self) -> impl Iterator<Item = &Arc<Paste>> {
        self.marks.values().chain(self.shown.values().map(|(_, p)| p))
    }
}

#[derive(Default)]
pub(super) struct Cards {
    current: Snapshot,
    history: BTreeMap<StepId, Snapshot>,
    // The editor retains its own inserted and removed bytes until Dropped,
    // even if we have already retired the corresponding card snapshot.
    edits: BTreeMap<StepId, usize>,
    estimated_bytes: usize,
    expanded: OnceCell<PromptText>,
    page: usize,
}

impl Cards {
    fn charge(&mut self, bytes: usize) {
        // A cheap upper bound most of the time. Only walk snapshots to account
        // for shared and dropped bodies when we might have run out of room.
        self.estimated_bytes += bytes;
        if self.estimated_bytes <= MAX_UNDO_BYTES {
            return;
        }
        let mut seen = HashSet::new();
        // Undo exchanges a snapshot with the current state. Include that state
        // now so moving a large paste to redo never takes us over budget.
        let mut cost = |snapshot: &Snapshot| {
            snapshot.bodies().filter(|p| seen.insert(Arc::as_ptr(p))).map(|p| p.text.len()).sum::<usize>()
        };
        let mut used = self.edits.values().sum::<usize>() + cost(&self.current);
        for (&id, snapshot) in self.history.iter().rev() {
            let extra = cost(snapshot);
            if used + extra > MAX_UNDO_BYTES {
                self.history.retain(|&step, _| step > id);
                break;
            }
            used += extra;
        }
        self.estimated_bytes = used;
    }
}

impl Composer {
    pub(in crate::view::opencode) fn prompt(&self) -> PromptText {
        let text = self.editor.text();
        let mut draft = self.cards.current.expand(text, 0..text.len());
        for returned in &self.deferred_returns {
            if !draft.is_empty() {
                draft.full.push_str("\n\n");
            }
            let offset = draft.len();
            draft.full.push_str(returned);
            draft.pastes.extend(returned.pastes.iter().map(|r| offset + r.start..offset + r.end));
        }
        draft
    }

    pub fn text(&self) -> &str {
        if self.deferred_returns.is_empty() && self.cards.current.bodies().next().is_none() {
            return self.editor.text();
        }
        self.cards.expanded.get_or_init(|| self.prompt())
    }

    pub(super) fn selected(&self) -> String {
        self.cards.current.expand(self.editor.text(), self.editor.selection()).full
    }

    pub(super) fn expanded_len(&self, range: Range<usize>) -> usize {
        let current = &self.cards.current;
        let len =
            current.marks.range(range.clone()).fold(range.len(), |n, (_, paste)| n - MARK.len() + paste.text.len());
        current
            .shown
            .range(range.clone())
            .fold(len, |n, (&at, (size, paste))| if at + size <= range.end { n - size + paste.text.len() } else { n })
    }

    /// A normal editor change replaces one span, ending at the new caret.
    /// The unchanged suffix tells us its old end, even for Ctrl+Delete.
    pub(super) fn edit(&mut self, f: impl FnOnce(&mut TextArea) -> Outcome) -> Outcome {
        let start = self.editor.selection().start;
        let old = self.editor.text().len();
        let outcome = f(&mut self.editor);
        let mut restored = false;
        for event in self.editor.take_undo_events() {
            match event {
                UndoEvent::Started(id) => {
                    self.cards.history.insert(id, self.cards.current.clone());
                }
                UndoEvent::Undone(id) | UndoEvent::Redone(id) => {
                    let Some(saved) = self.cards.history.get_mut(&id) else {
                        // TextArea has no per-step eviction. Stop keyboard and
                        // menu undo at our earlier limit, never expose bare slots.
                        self.editor.redo();
                        self.editor.take_undo_events();
                        return Outcome::Redraw;
                    };
                    std::mem::swap(&mut self.cards.current, saved);
                    restored = true;
                }
                UndoEvent::Dropped(id, _) => {
                    self.cards.history.remove(&id);
                    self.cards.edits.remove(&id);
                }
                _ => {}
            }
        }
        if restored || matches!(outcome, Outcome::Edited) {
            self.cards.expanded.take();
            if !restored {
                let end = self.editor.caret().0;
                let old_end = old - (self.editor.text().len() - end);
                let at = start.min(end);
                self.cards.current.replace(at..old_end, end - at);
                if let Some(id) = self.editor.undo_head() {
                    let bytes = old_end - at + end - at;
                    *self.cards.edits.entry(id).or_default() += bytes;
                    self.cards.charge(bytes);
                }
            }
        }
        outcome
    }

    pub(super) fn insert_text(&mut self, text: &str, card: bool) -> ComposerAction {
        if self.would_exceed_draft_limit(text.len()) {
            self.limit_notice = Some(DRAFT_LIMIT_MSG.into());
            return ComposerAction::Redraw;
        }
        let at = self.editor.selection().start;
        let marks = &self.cards.current.marks;
        let mut inserted = Snapshot::default();
        let mut plain = String::new();
        let display = if !card {
            text
        } else if marks.len() - marks.range(self.editor.selection()).count() < MAX_PASTES {
            inserted.marks.insert(at, Arc::new(Paste::new(text)));
            MARK
        } else {
            inserted.push_plain(&mut plain, at, text);
            &plain
        };
        if !self.insert_snapshot(display, inserted) {
            return ComposerAction::Unused;
        }
        if card {
            self.cards.page = self.cards.current.marks.range(..at).count() / self.cards_per_page();
        }
        self.inserted()
    }

    fn insert_snapshot(&mut self, display: &str, inserted: Snapshot) -> bool {
        let result = self.edit(|e| if e.insert(display) { Outcome::Edited } else { Outcome::Unused });
        if result != Outcome::Edited {
            return false;
        }
        let bytes = inserted.bodies().map(|p| p.text.len()).sum();
        self.cards.current.marks.extend(inserted.marks);
        self.cards.current.shown.extend(inserted.shown);
        self.cards.charge(bytes);
        true
    }

    /// Append a returned prompt as a single undoable insertion.
    pub fn put_back(&mut self, text: &PromptText) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.hidden {
            self.deferred_returns.push(text.clone());
            self.cards.expanded.take();
            return true;
        }
        let end = self.editor.text().len();
        let mut display = if end == 0 { String::new() } else { "\n\n".to_owned() };
        let mut returned = Snapshot::default();
        let mut from = 0;
        let ranges = if self.cards.current.marks.len() + text.pastes.len() <= MAX_PASTES
            && PromptText::valid_pastes(text, &text.pastes)
        {
            text.pastes.as_slice()
        } else {
            &[]
        };
        for r in ranges {
            returned.push_plain(&mut display, end, &text[from..r.start]);
            returned.marks.insert(end + display.len(), Arc::new(Paste::new(&text[r.clone()])));
            display.push_str(MARK);
            from = r.end;
        }
        returned.push_plain(&mut display, end, &text[from..]);
        self.editor.set_caret(end);
        self.insert_snapshot(&display, returned)
    }

    pub(super) fn activate_card(&mut self, at: usize, hit: ToolbarHit) -> ComposerAction {
        let Some(paste) = self.cards.current.marks.get(&at).cloned() else { return ComposerAction::Redraw };
        if hit == ToolbarHit::OpenPaste(at) {
            return ComposerAction::OpenPaste(paste);
        }
        // select_range rounds down to grapheme boundaries. Replace the whole
        // cluster, putting back any adjacent combining marks unchanged.
        self.editor.set_caret(at);
        let start = self.editor.selection().start;
        let text = self.editor.text();
        let end = start + text[start..].graphemes(true).next().unwrap().len();
        let mut replacement = text[start..at].to_owned();
        let show = hit == ToolbarHit::Unpaste(at);
        if show {
            let clean = TextArea::with_text(&paste.text);
            replacement.push_str(if clean.is_empty() { "�" } else { clean.text() });
        }
        let size = replacement.len() - (at - start);
        let mut inserted = Snapshot::default();
        if show && replacement[at - start..] != *paste.text {
            inserted.shown.insert(at, (size, paste));
        }
        // A joiner can even connect two adjacent document glyphs.
        for (&other, body) in self.cards.current.marks.range(start..end) {
            if other != at {
                let shifted = if other < at { other } else { other - MARK.len() + size };
                inserted.marks.insert(shifted, body.clone());
            }
        }
        replacement.push_str(&text[at + MARK.len()..end]);
        self.editor.select_range(start..end);
        self.insert_snapshot(&replacement, inserted);
        self.inserted()
    }

    fn cards_per_page(&self) -> usize {
        ((self.layout.editor.w - 58.0) / (pasted::PASTE_CARD_W + 6.0)).floor().max(1.0) as usize
    }

    pub(super) fn card_height(&self) -> f32 {
        if self.cards.current.marks.is_empty() { 0.0 } else { 46.0 }
    }

    pub(super) fn draw_cards(&mut self, p: &mut mdshared_ui::gfx::Painter, pal: &mdshared_ui::theme::Palette) {
        use mdshared_ui::gfx::{Face, Rect};
        let per_page = self.cards_per_page();
        let pages = self.cards.current.marks.len().div_ceil(per_page);
        if pages == 0 {
            return;
        }
        self.cards.page %= pages;
        let area = self.layout.editor;
        let mut x = area.x + 4.0;
        let right = if pages > 1 {
            let more = Rect::new(area.right() - 54.0, area.y - 38.0, 54.0, 26.0);
            p.text_center(Face::Semibold, 11.5, more, &format!("{}/{} ›", self.cards.page + 1, pages), pal.accent);
            self.hits.push((more, ToolbarHit::MorePastes));
            more.x
        } else {
            area.right()
        };
        for (&at, paste) in self.cards.current.marks.iter().skip(self.cards.page * per_page).take(per_page) {
            let card = Rect::new(x, area.y - 45.0, (right - x - 6.0).clamp(0.0, pasted::PASTE_CARD_W), 42.0);
            let targets = [ToolbarHit::OpenPaste(at), ToolbarHit::Unpaste(at), ToolbarHit::RemovePaste(at)];
            pasted::draw(p, pal, card, paste, true, self.hover, targets, &mut self.hits);
            x = card.right() + 6.0;
        }
    }

    pub(super) fn next_card_page(&mut self) -> ComposerAction {
        self.cards.page += 1;
        ComposerAction::Redraw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn undo(c: &mut Composer) -> Outcome {
        c.edit(|e| if e.undo() { Outcome::Edited } else { Outcome::Unused })
    }

    #[test]
    fn paste_card_count_limit_keeps_the_rest_verbatim() {
        let mut c = Composer::new(String::new());
        let body = "a\r\nb\r\nc\r\nd";
        for _ in 0..=MAX_PASTES {
            c.insert_text(body, true);
        }
        assert_eq!(c.prompt().pastes.len(), MAX_PASTES);
        assert_eq!(c.text(), body.repeat(MAX_PASTES + 1));
        undo(&mut c);
        assert_eq!(c.text(), body.repeat(MAX_PASTES));
    }

    #[test]
    fn paste_card_removal_leaves_combining_character_in_place() {
        let mut c = Composer::new(String::new());
        c.insert_text("a\nb\nc\nd", true);
        c.insert_text("\u{301}tail", false);
        c.activate_card(0, ToolbarHit::RemovePaste(0));
        assert_eq!(c.text(), "\u{301}tail");
        undo(&mut c);
        assert_eq!(c.text(), "a\nb\nc\nd\u{301}tail");
        c.activate_card(0, ToolbarHit::Unpaste(0));
        assert_eq!(c.text(), "a\nb\nc\nd\u{301}tail");
        assert!(c.prompt().pastes.is_empty());
    }

    #[test]
    fn paste_card_revealed_bytes_follow_outside_edits_and_undo() {
        let mut c = Composer::new(String::new());
        let original = "a\r\nb\u{7}\r\nc\r\nd";
        c.insert_text(original, true);
        c.activate_card(0, ToolbarHit::Unpaste(0));
        c.insert_text("!", false);
        c.editor.set_caret(0);
        c.insert_text("?", false);
        c.editor.select_all();
        assert_eq!(c.selected(), format!("?{original}!"));
        c.editor.set_caret(2);
        c.insert_text("x", false);
        assert_eq!(c.text(), "?ax\nb\nc\nd!");
        undo(&mut c);
        assert_eq!(c.text(), format!("?{original}!"));
    }

    #[test]
    fn paste_card_undo_and_redo_share_a_bounded_history() {
        let mut c = Composer::new(String::new());
        let body = "a".repeat(1024 * 1024);
        for _ in 0..40 {
            c.editor.select_all();
            c.insert_text(&body, true);
        }
        let steps = c.cards.history.len();
        assert!((29..32).contains(&steps));
        for _ in 0..steps {
            assert_eq!(undo(&mut c), Outcome::Edited);
        }
        assert_eq!(undo(&mut c), Outcome::Redraw);
        assert_eq!(c.text(), body);
        assert_eq!(c.cards.current.marks.len(), 1);
        let retained: usize = c.cards.history.values().flat_map(Snapshot::bodies).map(|p| p.text.len()).sum();
        assert!(retained + c.cards.edits.values().sum::<usize>() <= MAX_UNDO_BYTES);
        for _ in 0..steps {
            assert_eq!(c.edit(|e| if e.redo() { Outcome::Edited } else { Outcome::Unused }), Outcome::Edited);
        }
        assert_eq!(c.text(), body);
    }
}
