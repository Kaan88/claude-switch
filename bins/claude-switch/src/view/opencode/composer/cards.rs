//! A TextArea owns the text and all keyboard, IME and pointer editing. Follow its
//! undo step IDs so the cards move with exactly the same edits, including menu undo.
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use mdshared_ui::textarea::{Outcome, StepId, TextArea, UndoEvent};

use super::{Composer, ComposerAction, DRAFT_LIMIT_MSG, ToolbarHit};
use crate::opencode_chat::types::PromptText;
use crate::view::pasted::{self, Paste, Pastes};

// TextArea lays out plain text. Give its one-grapheme slot a visible document glyph.
const MARK: &str = "📄";

#[derive(Default)]
pub(super) struct Cards {
    marks: Pastes,
    history: BTreeMap<StepId, Pastes>,
    expanded: OnceCell<PromptText>,
    page: usize,
}

impl Composer {
    pub(in crate::view::opencode) fn prompt(&self) -> PromptText {
        if let Some(draft) = &self.deferred_draft {
            return draft.clone();
        }
        let text = self.editor.text();
        let (full, pastes) = pasted::expand(text, &self.cards.marks, 0..text.len(), MARK);
        PromptText { full, pastes }
    }

    pub fn text(&self) -> &str {
        if let Some(draft) = &self.deferred_draft {
            return draft;
        }
        if self.cards.marks.is_empty() {
            return self.editor.text();
        }
        self.cards.expanded.get_or_init(|| self.prompt())
    }

    pub(super) fn selected(&self) -> String {
        pasted::expand(self.editor.text(), &self.cards.marks, self.editor.selection(), MARK).0
    }

    pub(super) fn expanded_len(&self, range: Range<usize>) -> usize {
        self.cards.marks.range(range.clone()).fold(range.len(), |n, (_, paste)| n - MARK.len() + paste.text.len())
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
                    if !self.cards.marks.is_empty() {
                        self.cards.history.insert(id, self.cards.marks.clone());
                    }
                }
                UndoEvent::Undone(id) | UndoEvent::Redone(id) => {
                    let saved = self.cards.history.remove(&id).unwrap_or_default();
                    let previous = std::mem::replace(&mut self.cards.marks, saved);
                    if !previous.is_empty() {
                        self.cards.history.insert(id, previous);
                    }
                    restored = true;
                }
                UndoEvent::Dropped(id, _) => {
                    self.cards.history.remove(&id);
                }
                _ => {}
            }
        }
        if restored || matches!(outcome, Outcome::Edited) {
            self.cards.expanded.take();
            if !restored && !self.cards.marks.is_empty() {
                let end = self.editor.caret().0;
                let old_end = old - (self.editor.text().len() - end);
                let at = start.min(end);
                pasted::replace(&mut self.cards.marks, at..old_end, end - at);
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
        let display = if card { MARK } else { text };
        let result = self.edit(|editor| if editor.insert(display) { Outcome::Edited } else { Outcome::Unused });
        if result != Outcome::Edited {
            return ComposerAction::Unused;
        }
        if card {
            self.cards.marks.insert(at, Arc::new(Paste::new(text)));
            self.cards.page = self.cards.marks.range(..at).count() / self.cards_per_page();
        }
        self.inserted()
    }

    /// Append a returned prompt as a single undoable insertion.
    pub fn put_back(&mut self, text: &PromptText) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.hidden {
            let mut draft = self.prompt();
            if !draft.is_empty() {
                draft.full.push_str("\n\n");
            }
            let offset = draft.len();
            draft.full.push_str(text);
            draft.pastes.extend(text.pastes.iter().map(|r| offset + r.start..offset + r.end));
            self.deferred_draft = Some(draft);
            return true;
        }
        let end = self.editor.text().len();
        let mut display = if end == 0 { String::new() } else { "\n\n".to_owned() };
        let mut marks = Pastes::new();
        let mut from = 0;
        for r in &text.pastes {
            // Server messages can have CRLF or control characters in the typed
            // spans. Measure them as TextArea will store them.
            display.push_str(TextArea::with_text(&text[from..r.start]).text());
            marks.insert(end + display.len(), Arc::new(Paste::new(&text[r.clone()])));
            display.push_str(MARK);
            from = r.end;
        }
        display.push_str(&text[from..]);
        self.editor.set_caret(end);
        self.edit(|e| if e.insert(&display) { Outcome::Edited } else { Outcome::Unused });
        self.cards.marks.extend(marks);
        true
    }

    pub(super) fn activate_card(&mut self, at: usize, hit: ToolbarHit) -> ComposerAction {
        let Some(paste) = self.cards.marks.get(&at).cloned() else { return ComposerAction::Redraw };
        if hit == ToolbarHit::OpenPaste(at) {
            return ComposerAction::OpenPaste(paste);
        }
        let replacement = if hit == ToolbarHit::Unpaste(at) { &*paste.text } else { "" };
        self.editor.select_range(at..at + MARK.len());
        self.edit(|e| if e.insert(replacement) { Outcome::Edited } else { Outcome::Unused });
        self.inserted()
    }

    fn cards_per_page(&self) -> usize {
        ((self.layout.editor.w - 58.0) / (pasted::PASTE_CARD_W + 6.0)).floor().max(1.0) as usize
    }

    pub(super) fn card_height(&self) -> f32 {
        if self.cards.marks.is_empty() { 0.0 } else { 46.0 }
    }

    pub(super) fn draw_cards(&mut self, p: &mut mdshared_ui::gfx::Painter, pal: &mdshared_ui::theme::Palette) {
        use mdshared_ui::gfx::{Face, Rect};
        let per_page = self.cards_per_page();
        let pages = self.cards.marks.len().div_ceil(per_page);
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
        for (&at, paste) in self.cards.marks.iter().skip(self.cards.page * per_page).take(per_page) {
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
