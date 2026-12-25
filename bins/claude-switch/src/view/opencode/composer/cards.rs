//! A TextArea owns the text and all keyboard, IME and pointer editing. Follow its
//! undo step IDs so the cards move with exactly the same edits, including menu undo.
use std::cell::OnceCell;
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use mdshared_ui::textarea::{MAX_UNDO_BYTES, Outcome, StepId, TextArea, UndoEvent};
use unicode_segmentation::UnicodeSegmentation;

use super::{Composer, ComposerAction, DRAFT_LIMIT_MSG, ToolbarHit};
use crate::opencode_chat::types::{DraftText, MAX_PASTES, PromptText};
use crate::view::draft_pictures;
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

    fn expand(&self, text: &str, range: Range<usize>) -> DraftText {
        let mut draft = DraftText::default();
        let mut start = range.start;
        for (&at, (size, paste)) in self.shown.range(range.clone()) {
            if at + size > range.end {
                break;
            }
            self.append(&mut draft.prompt, text, start..at);
            let offset = draft.len();
            draft.prompt.full.push_str(&paste.text);
            draft.shown.push(offset..draft.len());
            start = at + size;
        }
        self.append(&mut draft.prompt, text, start..range.end);
        draft
    }

    fn append(&self, draft: &mut PromptText, text: &str, range: Range<usize>) {
        let (full, pastes) = pasted::expand(text, &self.marks, range, MARK);
        if draft.is_empty() {
            *draft = PromptText { full, pastes, ..Default::default() };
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

/// Each joined typing or deletion run remains one contiguous replacement.
/// The editor owns its bytes. We only need the coordinates to replay it.
#[derive(Default)]
struct Step {
    returned: Option<Arc<()>>,
    held: Vec<(usize, super::pictures::Chip)>,
    snapshot: Snapshot,
    at: usize,
    removed: usize,
    inserted: usize,
}

/// Pictures that came back without a caption. The editor has no step for them, so they are one of
/// their own right after the step it was at.
struct Pictures {
    after: Option<StepId>,
    group: Arc<()>,
    held: Vec<(usize, super::pictures::Chip)>,
}

#[derive(Default)]
pub(super) struct Cards {
    current: Snapshot,
    history: BTreeMap<StepId, Step>,
    returned: Vec<Pictures>,
    /// The ones Undo took away, for Redo.
    undone: Vec<Pictures>,
    estimated_bytes: usize,
    expanded: OnceCell<Arc<DraftText>>,
    page: usize,
}

impl Cards {
    pub(super) fn expand_all(
        &self,
        text: &str,
        pictures: &[super::pictures::Chip],
        attached_files: &[std::path::PathBuf],
        deferred_returns: &[PromptText],
    ) -> DraftText {
        let mut draft = self.current.expand(text, 0..text.len());
        let paths = crate::view::attach::paths(attached_files);
        if !paths.is_empty() {
            if draft.prompt.full.is_empty() {
                draft.prompt.full = paths;
            } else if draft.prompt.full.starts_with('/') {
                if !draft.prompt.full.ends_with(char::is_whitespace) {
                    draft.prompt.full.push(' ');
                }
                draft.prompt.full.push_str(&paths);
            } else {
                let shift = paths.len() + 1;
                draft.prompt.full = format!("{paths} {}", draft.prompt.full);
                for r in &mut draft.prompt.pastes {
                    *r = r.start + shift..r.end + shift;
                }
                for r in &mut draft.shown {
                    *r = r.start + shift..r.end + shift;
                }
            }
        }
        draft.prompt.unavailable = pictures.iter().any(|p| p.is_unavailable() || p.is_failed());
        draft.prompt.pictures = pictures
            .iter()
            .filter_map(|p| p.picture())
            .chain(deferred_returns.iter().flat_map(|p| p.pictures.iter()))
            .cloned()
            .collect::<Vec<_>>()
            .into();
        for returned in deferred_returns {
            draft.prompt.unavailable |= returned.unavailable;
            if !draft.prompt.full.is_empty() {
                draft.prompt.full.push_str("\n\n");
            }
            let offset = draft.len();
            draft.prompt.full.push_str(returned);
            draft.prompt.pastes.extend(returned.pastes.iter().map(|r| offset + r.start..offset + r.end));
        }
        draft
    }

    /// The editor's `text` with the cards' own text in place of their glyphs, and nothing else.
    pub(super) fn expand_line(&self, text: &str) -> String {
        self.current.expand(text, 0..text.len()).prompt.full
    }

    pub(super) fn redoes_pictures(&self) -> bool {
        !self.undone.is_empty()
    }

    pub(super) fn invalidate(&mut self) {
        self.expanded.take();
    }

    pub(super) fn restore(editor: &mut TextArea, draft: &DraftText) -> Self {
        let (display, current) = Snapshot::display(&draft.prompt, &draft.shown, 0, MAX_PASTES);
        editor.set_text(&display);
        editor.set_caret(display.len());
        let estimated_bytes = current.bodies().map(|p| p.text.len()).sum();
        Self { current, estimated_bytes, ..Self::default() }
    }

    fn charge(&mut self, editor: &mut TextArea, bytes: usize) {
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
        let mut used = cost(&self.current);
        let mut keep = 0;
        for step in self.history.values().rev() {
            let extra = step.removed + step.inserted + cost(&step.snapshot);
            if keep > 0 && used + extra > MAX_UNDO_BYTES {
                break;
            }
            used += extra;
            keep += 1;
        }
        if keep < self.history.len() {
            used += self.retain_newest(editor, keep);
        }
        self.estimated_bytes = used;
        if used > MAX_UNDO_BYTES && self.history.len() > 1 {
            // Widening a replacement to a grapheme can cost extra bytes.
            self.charge(editor, 0);
        }
    }

    /// TextArea only exposes a full history reset. On overflow, unwind the
    /// surviving suffix and replay its edits against the new oldest state.
    /// Only called after a fresh edit, when the redo stack is already empty.
    fn retain_newest(&mut self, editor: &mut TextArea, keep: usize) -> usize {
        let mut replay = Vec::with_capacity(keep);
        for _ in 0..keep {
            let (id, step) = self.history.pop_last().unwrap();
            debug_assert_eq!(editor.undo_head(), Some(id));
            let text = editor.text()[step.at..step.at + step.inserted].to_owned();
            editor.undo();
            replay.push((step, text, editor.selection()));
        }
        self.history.clear();
        let base = editor.text().to_owned();
        editor.set_text(&base);
        let mut extra = 0;
        for (mut step, mut text, selection) in replay.into_iter().rev() {
            let end = step.at + step.removed;
            editor.select_range(step.at..end);
            let selected = editor.selection();
            // A caret can be inside a newly joined grapheme. Keep the extra
            // bytes when select_range rounds the endpoints down.
            if selected.start < step.at {
                text.insert_str(0, &editor.text()[selected.start..step.at]);
                step.at = selected.start;
            }
            if selected.end < end {
                let next = selected.end + editor.text()[selected.end..].graphemes(true).next().unwrap().len();
                text.push_str(&editor.text()[end..next]);
                editor.select_range(step.at..next);
            }
            extra += 2 * (text.len() - step.inserted);
            step.removed = editor.selection().len();
            step.inserted = text.len();
            let range = editor.selection();
            if selection == range || editor.selected_text() == text {
                editor.insert(&text);
            } else {
                editor.select_range(selection);
                editor.replace_range(range, &text);
            }
            self.history.insert(editor.undo_head().unwrap(), step);
        }
        for event in editor.take_undo_events() {
            if let UndoEvent::Dropped(id, _) = event {
                self.history.remove(&id);
            }
        }
        extra
    }
}

impl Composer {
    pub(in crate::view::opencode) fn prompt(&self) -> PromptText {
        self.saved_draft().prompt.clone()
    }

    fn expand_draft(&self) -> DraftText {
        self.cards.expand_all(self.editor.text(), &self.pictures, &self.attached_files, &self.deferred_returns)
    }

    /// Compare both display mode and bytes for autosave. A tick or redraw
    /// without an edit can share the same expanded draft.
    pub(in crate::view::opencode) fn saved_draft(&self) -> &Arc<DraftText> {
        self.cards.expanded.get_or_init(|| Arc::new(self.expand_draft()))
    }

    /// The real user draft for autosave and restart: while browsing Up/Down recall, Ctrl+R
    /// history, or a starter command, this remains the original saved draft rather than the
    /// temporary recalled text.
    pub(in crate::view::opencode) fn durable_draft(&self) -> Arc<DraftText> {
        if let Some(saved) = self.recall.saved_draft() {
            return saved.clone();
        }
        self.saved_draft().clone()
    }

    pub fn text(&self) -> &str {
        if self.deferred_returns.is_empty()
            && self.attached_files.is_empty()
            && self.cards.current.bodies().next().is_none()
        {
            return self.editor.text();
        }
        self.saved_draft()
    }

    pub(super) fn selected(&self) -> String {
        self.cards.current.expand(self.editor.text(), self.editor.selection()).prompt.full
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
        self.edit_from(self.editor.selection().start, f)
    }

    /// As [`edit`](Self::edit), for a change that starts at `start` and not at the selection.
    pub(super) fn edit_from(&mut self, start: usize, f: impl FnOnce(&mut TextArea) -> Outcome) -> Outcome {
        let old = self.editor.text().len();
        let outcome = f(&mut self.editor);
        let mut restored = false;
        for event in self.editor.take_undo_events() {
            match event {
                UndoEvent::Started(id) => {
                    self.cards
                        .history
                        .insert(id, Step { snapshot: self.cards.current.clone(), at: start, ..Default::default() });
                }
                UndoEvent::Undone(id) | UndoEvent::Redone(id) => {
                    let step = self.cards.history.get_mut(&id).expect("editor and cards share undo steps");
                    std::mem::swap(&mut self.cards.current, &mut step.snapshot);
                    if let Some(group) = &step.returned {
                        if matches!(event, UndoEvent::Undone(_)) {
                            // Move only surviving chips from this return. Other
                            // attachments can be removed or added independently.
                            for i in (0..self.pictures.len()).rev() {
                                if self.pictures[i].in_group(group) {
                                    step.held.push((i, self.pictures.remove(i)));
                                }
                            }
                        } else {
                            for (i, chip) in step.held.drain(..).rev() {
                                self.pictures.insert(i.min(self.pictures.len()), chip);
                            }
                        }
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
            if restored {
                self.recall.cancel_load();
            } else {
                self.cards.undone.clear();
                // Undo and Redo move within the drafts. Only a change of the text ends that.
                self.end_recall();
                let end = self.editor.caret().0;
                let old_end = old - (self.editor.text().len() - end);
                let at = start.min(end);
                self.cards.current.replace(at..old_end, end - at);
                if let Some(id) = self.editor.undo_head() {
                    let bytes = old_end - at + end - at;
                    let step = self.cards.history.get_mut(&id).unwrap();
                    step.at = step.at.min(at);
                    step.removed += old_end - at;
                    step.inserted += end - at;
                    self.cards.charge(&mut self.editor, bytes);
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

    /// Plain text with no card in it at the end of the draft, the caret after it, as one undo
    /// step (Quote reply). The caret and selection stay where they were until the text goes in,
    /// so undo brings them back.
    pub(super) fn append_plain(&mut self, text: &str) -> bool {
        let end = self.editor.text().len();
        let added = |e: &mut TextArea| if e.replace_range(end..end, text) { Outcome::Edited } else { Outcome::Unused };
        self.edit_from(end, added) == Outcome::Edited
    }

    fn insert_snapshot(&mut self, display: &str, inserted: Snapshot) -> bool {
        let result = self.edit(|e| if e.insert(display) { Outcome::Edited } else { Outcome::Unused });
        if result != Outcome::Edited {
            return false;
        }
        let bytes = inserted.bodies().map(|p| p.text.len()).sum();
        self.cards.current.marks.extend(inserted.marks);
        self.cards.current.shown.extend(inserted.shown);
        self.cards.charge(&mut self.editor, bytes);
        true
    }

    /// Append a returned prompt as a single undoable insertion.
    pub fn put_back(&mut self, text: &PromptText) -> bool {
        if text.is_empty() {
            return false;
        }
        // It belongs with the user's draft, not with an old prompt shown in its place.
        self.cancel_recall();
        if self.hidden {
            self.deferred_returns.push(text.clone());
            self.cards.expanded.take();
            return true;
        }
        let mut group = text.full.is_empty().then(|| Arc::new(()));
        if !text.full.is_empty() {
            let end = self.editor.text().len();
            let (display, returned) = Snapshot::display(text, &[], end, MAX_PASTES - self.cards.current.marks.len());
            self.editor.set_caret(end);
            if !self.insert_snapshot(&display, returned) {
                return false;
            }
            if (text.unavailable || !text.pictures.is_empty())
                && let Some(step) = self.editor.undo_head().and_then(|id| self.cards.history.get_mut(&id))
            {
                group = Some(Arc::new(()));
                step.returned = group.clone();
            }
        }
        if text.unavailable {
            let mut chip = super::pictures::Chip::unavailable();
            chip.returned = group.clone();
            self.pictures.push(chip);
            self.cards.invalidate();
            self.last_page();
        }
        if !text.pictures.is_empty() {
            for pic in &*text.pictures {
                let mut chip = super::pictures::Chip::restored(pic);
                chip.returned = group.clone();
                self.pictures.push(chip);
            }
            self.cards.invalidate();
            self.last_page();
        }
        if text.full.is_empty()
            && let Some(group) = group
        {
            // Typing after it is another step, or Undo could not tell which came first.
            self.editor.end_undo_step();
            self.cards.returned.push(Pictures { after: self.editor.undo_head(), group, held: Vec::new() });
        }
        true
    }

    /// Whether the user has a draft: in the box, or set aside for an old prompt shown in it. A
    /// picture that is still loading counts.
    pub(in crate::view::opencode) fn holds_draft(&self) -> bool {
        self.durable_draft().has_content() || self.unsaved_pictures()
    }

    /// Takes a message that an undo gave back out again. One the user changed, or put with other
    /// text, is their draft and stays.
    pub(in crate::view::opencode) fn take_out(&mut self, text: &PromptText) {
        if self.unsaved_pictures() || self.durable_draft().prompt != *text {
            return;
        }
        self.cancel_recall();
        self.clear_draft();
    }

    /// Whether Undo and Redo go to pictures that came back without a caption.
    pub(super) fn undoes_pictures(&self) -> (bool, bool) {
        let head = self.editor.undo_head();
        let shown = |p: &Pictures| self.pictures.iter().any(|c| c.in_group(&p.group));
        (
            self.cards.returned.iter().rev().find(|p| shown(p)).is_some_and(|p| p.after == head),
            self.cards.undone.last().is_some_and(|p| p.after == head),
        )
    }

    pub(super) fn undo_pictures(&mut self, back: bool) -> bool {
        let (undoes, redoes) = self.undoes_pictures();
        if !(if back { undoes } else { redoes }) {
            return false;
        }
        if back {
            // One whose pictures the user removed one by one has nothing left to undo.
            while let Some(mut step) = self.cards.returned.pop() {
                for i in (0..self.pictures.len()).rev() {
                    if self.pictures[i].in_group(&step.group) {
                        step.held.push((i, self.pictures.remove(i)));
                    }
                }
                if !step.held.is_empty() {
                    self.cards.undone.push(step);
                    break;
                }
            }
        } else if let Some(mut step) = self.cards.undone.pop() {
            for (i, chip) in step.held.drain(..).rev() {
                self.pictures.insert(i.min(self.pictures.len()), chip);
            }
            self.cards.returned.push(step);
        }
        self.cards.invalidate();
        self.last_page();
        true
    }
}

impl Snapshot {
    fn display(text: &PromptText, shown: &[Range<usize>], end: usize, room: usize) -> (String, Self) {
        let mut display = if end == 0 { String::new() } else { "\n\n".to_owned() };
        let mut returned = Snapshot::default();
        let mut from = 0;
        let ranges = if text.pastes.len() <= room && PromptText::valid_pastes(text, &text.pastes) {
            text.pastes.as_slice()
        } else {
            &[]
        };
        // Split each plain gap around its revealed spans. An edit in the
        // surrounding text must not discard a neighbouring paste's bytes.
        let mut shown = shown.iter().peekable();
        for card in ranges.iter().map(Some).chain([None]) {
            let until = card.map_or(text.len(), |r| r.start);
            while let Some(r) = shown.next_if(|r| r.start < until) {
                if r.start >= from
                    && r.start < r.end
                    && r.end <= until
                    && let Some(raw) = text.get(r.clone())
                {
                    returned.push_plain(&mut display, end, &text[from..r.start]);
                    returned.push_plain(&mut display, end, raw);
                    from = r.end;
                }
            }
            returned.push_plain(&mut display, end, &text[from..until]);
            if let Some(r) = card {
                returned.marks.insert(end + display.len(), Arc::new(Paste::new(&text[r.clone()])));
                display.push_str(MARK);
                from = r.end;
            }
        }
        (display, returned)
    }
}

impl Composer {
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

    pub(super) fn last_page(&mut self) {
        let total = self.cards.current.marks.len() + self.pictures.len() + self.attached_files.len();
        self.cards.page = total.saturating_sub(1) / self.cards_per_page();
    }

    fn cards_per_page(&self) -> usize {
        if !self.pictures.is_empty() || !self.attached_files.is_empty() {
            return draft_pictures::CHIPS_PER_PAGE;
        }
        ((self.layout.editor.w - 58.0) / (pasted::PASTE_CARD_W + 6.0)).floor().max(1.0) as usize
    }

    pub(super) fn card_height(&self) -> f32 {
        if self.cards.current.marks.is_empty() && self.pictures.is_empty() && self.attached_files.is_empty() {
            0.0
        } else {
            46.0
        }
    }

    pub(super) fn draw_cards(&mut self, p: &mut mdshared_ui::gfx::Painter, pal: &mdshared_ui::theme::Palette) {
        use mdshared_ui::gfx::{Face, Rect};
        let per_page = self.cards_per_page();
        let count = self.cards.current.marks.len();
        let pic_count = self.pictures.len();
        let total = count + pic_count + self.attached_files.len();
        let pages = total.div_ceil(per_page);
        if pages == 0 {
            return;
        }
        self.cards.page = self.cards.page.min(pages - 1);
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
        let start = self.cards.page * per_page;
        let end = (start + per_page).min(total);
        let slot = draft_pictures::slot(right - x);
        for (i, (&at, paste)) in self.cards.current.marks.iter().enumerate().skip(start).take(per_page) {
            let width = if self.pictures.is_empty() && self.attached_files.is_empty() {
                (right - x - 6.0).clamp(0.0, pasted::PASTE_CARD_W)
            } else {
                draft_pictures::paste_width(right - x, slot, end - i - 1)
            };
            let card = Rect::new(x, area.y - 45.0, width, 42.0);
            let targets = [ToolbarHit::OpenPaste(at), ToolbarHit::Unpaste(at), ToolbarHit::RemovePaste(at)];
            pasted::draw(p, pal, card, paste, true, self.hover, targets, &mut self.hits);
            x = card.right() + 6.0;
        }
        let pic_start = start.saturating_sub(count).min(pic_count);
        let pic_end = end.saturating_sub(count).min(pic_count);
        for i in pic_start..pic_end {
            let card = Rect::new(x, area.y - 45., slot.min(65.), 42.);
            let remove = self.pictures[i].draw(self.wake.clone(), p, pal, card);
            let hit = ToolbarHit::RemovePicture(i);
            crate::view::chat::paint::button(p, pal, remove, "×", self.hover == Some(hit), false);
            self.hits.push((remove, hit));
            x = card.right() + 6.;
        }
        let file_base = count + pic_count;
        let file_start = start.saturating_sub(file_base).min(self.attached_files.len());
        let file_end = end.saturating_sub(file_base).min(self.attached_files.len());
        for i in file_start..file_end {
            let chip = Rect::new(x, area.y - 37.0, slot, 26.0);
            let remove = crate::view::chat::composer::draw_file_chip(p, pal, chip, &self.attached_files[i]);
            let hit = ToolbarHit::RemoveFile(i);
            crate::view::chat::paint::button(p, pal, remove, "×", self.hover == Some(hit), false);
            self.hits.push((remove, hit));
            x = chip.right() + 6.0;
        }
    }

    pub(super) fn next_card_page(&mut self) -> ComposerAction {
        let total = self.cards.current.marks.len() + self.pictures.len() + self.attached_files.len();
        self.cards.page = (self.cards.page + 1) % total.div_ceil(self.cards_per_page()).max(1);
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
    fn paste_clipboard_busy_keeps_draft_and_reports_error_until_retry() {
        let busy = crate::view::chat::CLIPBOARD_BUSY;
        let mut c = Composer::new("draft".into());
        for plain in [false, true] {
            let action = c.paste_from(Err(busy), || panic!("busy clipboard must not read HTML"), plain);
            assert!(matches!(action, ComposerAction::Redraw));
            assert_eq!(c.limit_notice(), Some(busy));
            assert_eq!(c.text(), "draft");
        }
        c.paste_text(" more".into(), None, true);
        assert_eq!(c.limit_notice(), None);
        assert_eq!(c.text(), "draft more");
    }

    #[test]
    fn quote_reply_undo_brings_back_the_caret_the_selection_and_cards() {
        let mut c = Composer::new("hello world".into());
        c.editor.select_range(2..5);
        assert!(matches!(c.quote("said"), ComposerAction::Inserted));
        assert_eq!(c.text(), "hello world\n\n> said\n\n");
        let end = c.text().len();
        assert_eq!(c.editor.selection(), end..end, "the caret below the quote");
        undo(&mut c);
        assert_eq!(c.text(), "hello world");
        assert_eq!(c.editor.selection(), 2..5, "the selection as it was");

        // A card after the caret keeps its text through the quote and its undo.
        let mut c = Composer::new(Default::default());
        c.insert_text("a\nb\nc\nd", true);
        c.editor.set_caret(0);
        assert!(matches!(c.quote("x"), ComposerAction::Inserted));
        assert_eq!(c.prompt().full, "a\nb\nc\nd\n\n> x\n\n");
        assert_eq!(c.prompt().pastes.len(), 1);
        undo(&mut c);
        assert_eq!(c.prompt().full, "a\nb\nc\nd");
        assert_eq!(c.prompt().pastes.len(), 1);
        assert_eq!(c.editor.selection(), 0..0);
    }

    #[test]
    fn quote_reply_is_offered_only_when_the_quote_fits_under_the_draft_limit() {
        use super::super::MAX_DRAFT_BYTES;
        // "\n\n> x\n\n" is 7 bytes after a draft.
        let c = Composer::new("a".repeat(MAX_DRAFT_BYTES - 7).as_str().into());
        assert!(c.takes_quote("x"));
        assert!(!c.takes_quote("xy"), "one byte over the limit");
        let c = Composer::new("a".repeat(MAX_DRAFT_BYTES).as_str().into());
        assert!(!c.takes_quote("x"), "a draft at the limit takes no quote");
    }

    #[test]
    fn quote_reply_quotes_each_line_of_unicode_separated_text() {
        let mut c = Composer::new(Default::default());
        assert!(matches!(c.quote("one\u{2028}two\u{2029}three\u{85}four"), ComposerAction::Inserted));
        assert_eq!(c.text(), "> one\n> two\n> three\n> four\n\n");
    }

    #[test]
    fn paste_card_count_limit_keeps_the_rest_verbatim() {
        let mut c = Composer::new(Default::default());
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
        let mut c = Composer::new(Default::default());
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
        let mut c = Composer::new(Default::default());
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
    fn paste_card_sixteenth_megabyte_reveal_keeps_newest_undo() {
        let mut c = Composer::new(Default::default());
        for i in 0..16 {
            c.editor.select_all();
            let body = char::from(b'a' + i).to_string().repeat(1024 * 1024);
            c.insert_text(&body, true);
            c.activate_card(0, ToolbarHit::Unpaste(0));
            assert_eq!(c.editor.text(), body);
        }
        assert!(c.cards.estimated_bytes <= MAX_UNDO_BYTES);
        assert_eq!(c.editor.undo_steps(), c.cards.history.len());
        assert!((2..32).contains(&c.editor.undo_steps()));
        assert_eq!(undo(&mut c), Outcome::Edited);
        assert_eq!(c.editor.text(), MARK);
        assert_eq!(c.cards.current.marks[&0].text.as_ref(), "p".repeat(1024 * 1024));
        assert_eq!(undo(&mut c), Outcome::Edited);
        assert_eq!(c.editor.text(), "o".repeat(1024 * 1024));
        assert!(c.cards.current.marks.is_empty());
        for _ in 0..2 {
            assert_eq!(c.edit(|e| if e.redo() { Outcome::Edited } else { Outcome::Unused }), Outcome::Edited);
        }
        assert_eq!(c.editor.text(), "p".repeat(1024 * 1024));
    }

    #[test]
    fn paste_card_undo_and_redo_share_a_bounded_history() {
        let mut c = Composer::new(Default::default());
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
        assert_eq!(undo(&mut c), Outcome::Unused);
        assert_eq!(c.text(), body);
        assert_eq!(c.cards.current.marks.len(), 1);
        assert!(c.cards.estimated_bytes <= MAX_UNDO_BYTES);
        assert!(!c.editor.can_undo());
        for _ in 0..steps {
            assert_eq!(c.edit(|e| if e.redo() { Outcome::Edited } else { Outcome::Unused }), Outcome::Edited);
        }
        assert_eq!(c.text(), body);
    }
}
