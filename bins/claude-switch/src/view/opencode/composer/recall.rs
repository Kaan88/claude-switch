//! Native composer prompt recall (Up/Down), searchable prompt history (Ctrl+R), and starter
//! command fill share one reversible draft transaction preserving text, paste cards, attached
//! files, deferred returns, and still-preparing pictures.

use std::path::PathBuf;
use std::sync::Arc;

use claude_switch_core::transcript::ItemId;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use super::Composer;
use crate::opencode_chat::types::{DraftText, PromptText};
use crate::view::Wake;
use crate::view::chat::popups::{HEADER, Kind, Plan, ROW, rank_prompts};
use crate::view::chat::recall::{prompt_text, step};
use crate::view::model::Model;

/// Complete live draft moved aside during Up/Down recall, Ctrl+R fill, or starter fill so
/// restoring returns exact paste cards, undo history, attached files, deferred returns, and
/// still-preparing picture tasks untouched.
pub(super) struct SavedDraft {
    text: String,
    caret: usize,
    cards: super::cards::Cards,
    pictures: Vec<super::pictures::Chip>,
    attached_files: Vec<PathBuf>,
    deferred_returns: Vec<PromptText>,
    durable: Arc<DraftText>,
}

impl SavedDraft {
    fn refresh_durable(&mut self) {
        self.durable =
            Arc::new(self.cards.expand_all(&self.text, &self.pictures, &self.attached_files, &self.deferred_returns));
    }
}

struct Browsing {
    generation: u64,
    /// `Some(id)` while stepping through transcript prompts with Up/Down; `None` when filled
    /// from Ctrl+R or a welcome starter pill (still reversible via Escape or Down).
    shown: Option<ItemId>,
    saved: SavedDraft,
}

#[derive(Default)]
pub(super) struct PromptRecall {
    browsing: Option<Browsing>,
    loading: Option<(u64, u64)>,
}

impl PromptRecall {
    pub fn end(&mut self) {
        self.browsing = None;
        self.loading = None;
    }

    pub fn active(&self) -> bool {
        self.browsing.is_some()
    }

    pub fn waiting(&self) -> bool {
        self.loading.is_some()
    }

    pub fn cancel_load(&mut self) {
        self.loading = None;
    }

    pub(super) fn saved_draft(&self) -> Option<&Arc<DraftText>> {
        self.browsing.as_ref().map(|b| &b.saved.durable)
    }

    pub(super) fn has_unsaved_pictures(&self) -> bool {
        self.browsing
            .as_ref()
            .is_some_and(|b| b.saved.pictures.iter().any(|p| p.picture().is_none() && !p.is_unavailable() && !p.is_failed()))
    }

    pub(super) fn fail_pending_pictures(&mut self) -> bool {
        let Some(b) = self.browsing.as_mut() else {
            return false;
        };
        let mut changed = false;
        for chip in &mut b.saved.pictures {
            if chip.fail_if_pending() {
                changed = true;
            }
        }
        if changed {
            b.saved.refresh_durable();
        }
        changed
    }

    pub(super) fn collect_saved_pictures(&mut self, wake: Option<Wake>) -> bool {
        let Some(b) = self.browsing.as_mut() else {
            return false;
        };
        let mut changed = false;
        for chip in &mut b.saved.pictures {
            if let Ok(true) = chip.poll(wake.clone()) {
                changed = true;
            }
        }
        if changed {
            b.saved.refresh_durable();
        }
        changed
    }

    fn reset_if_changed(&mut self, model: &Model) -> Option<SavedDraft> {
        if self.loading.is_some_and(|(gen_id, _)| gen_id != model.generation)
            || model.agent.is_some()
            || model.error.is_some()
        {
            self.cancel_load();
        }
        if self.browsing.as_ref().is_some_and(|b| b.generation != model.generation || model.agent.is_some()) {
            return self.browsing.take().map(|b| b.saved);
        }
        None
    }

    fn load_earlier(&mut self, model: &Model) -> bool {
        if model.has_earlier && model.error.is_none() {
            self.loading = Some((model.generation, model.earlier_version));
            model.earlier();
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
pub(super) struct HistoryPopup {
    pub open: bool,
    pub query: String,
    pub selected: usize,
    pub bounds: Rect,
    hits: Vec<(Rect, usize)>,
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    loading: Option<(u64, u64)>,
}

impl HistoryPopup {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn waiting(&self) -> bool {
        self.loading.is_some()
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = 0;
        self.bounds = Rect::default();
        self.hits.clear();
        self.hover = None;
        self.pressed = None;
        self.loading = None;
    }

    fn load_earlier(&mut self, model: &Model) -> bool {
        if model.has_earlier && model.error.is_none() {
            self.loading = Some((model.generation, model.earlier_version));
            model.earlier();
            true
        } else {
            false
        }
    }

    pub fn items(&self, model: &Model) -> Vec<String> {
        let prompts = model.items.values().rev().filter_map(prompt_text);
        rank_prompts(prompts, &self.query).into_iter().map(str::to_owned).collect()
    }

    pub fn step(&mut self, count: usize, down: bool) {
        if count == 0 {
            self.selected = 0;
        } else if down {
            self.selected = (self.selected + 1) % count;
        } else {
            self.selected = (self.selected + count - 1) % count;
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, i)| *i)
    }

    pub fn draw(&mut self, p: &mut Painter, pal: &Palette, anchor: Rect, window: Rect, model: &Model) {
        self.bounds = Rect::default();
        self.hits.clear();
        if !self.open || anchor.w < 80.0 {
            return;
        }
        let available = (anchor.y - window.y - 8.0 - HEADER - 4.0).max(0.0);
        let max_rows = ((available / ROW) as usize).min(8);
        if max_rows == 0 {
            return;
        }
        let items = self.items(model);
        let visible = max_rows.min(items.len().max(1));
        let selected = self.selected.min(items.len().saturating_sub(1));
        let first = selected.saturating_sub(visible - 1);
        let height = HEADER + ROW * visible as f32 + 4.0;
        self.bounds = Rect::new(anchor.x, (anchor.y - 4.0 - height).max(window.y + 4.0), anchor.w, height);
        let heading = format!("Earlier prompts · search: {}▏ · Ctrl+R next · Enter fills", self.query);
        let empty = if self.loading.is_some() {
            "Loading older history…"
        } else if model.has_earlier {
            "No earlier prompt matches. Up loads older history."
        } else {
            "No earlier prompt matches."
        };
        let plan = Plan { kind: Kind::History, bounds: self.bounds, items, selected, first, visible };
        self.hits = plan.draw(p, pal, &heading, empty, self.hover);
    }
}

impl Composer {
    pub(in crate::view::opencode) fn recall_waiting(&self) -> bool {
        self.recall.waiting() || self.history.waiting()
    }

    pub(super) fn end_recall(&mut self) {
        self.recall.end();
    }

    /// Moves the active draft aside (once per browsing session) and replaces the visible editor
    /// with `text` so Escape or Down restores the exact original draft, including cards, files,
    /// deferred returns, and still-preparing pictures.
    pub(super) fn enter_reversible_draft(
        &mut self,
        generation: u64,
        shown: Option<ItemId>,
        text: &str,
        caret_at_start: bool,
    ) {
        if self.recall.browsing.is_none() {
            let durable = self.saved_draft().clone();
            let saved = SavedDraft {
                text: self.editor.text().to_owned(),
                caret: self.editor.caret().0,
                cards: std::mem::take(&mut self.cards),
                pictures: std::mem::take(&mut self.pictures),
                attached_files: std::mem::take(&mut self.attached_files),
                deferred_returns: std::mem::take(&mut self.deferred_returns),
                durable,
            };
            self.recall.browsing = Some(Browsing { generation, shown, saved });
        } else {
            self.deferred_returns.clear();
            self.pictures.clear();
            self.attached_files.clear();
            self.cards = super::cards::Cards::default();
            if let Some(b) = &mut self.recall.browsing {
                b.shown = shown;
            }
        }
        self.limit_notice = None;
        self.slash.close();
        self.files.close();
        self.editor.set_text(text);
        self.editor.set_caret(if caret_at_start { 0 } else { self.editor.text().len() });
        self.cards.invalidate();
    }

    /// Restores the exact live draft moved aside by [`enter_reversible_draft`].
    fn restore_saved_draft(&mut self, saved: SavedDraft) {
        self.limit_notice = None;
        self.slash.close();
        self.files.close();
        self.cards = saved.cards;
        self.pictures = saved.pictures;
        self.attached_files = saved.attached_files;
        self.deferred_returns = saved.deferred_returns;
        self.editor.set_text(&saved.text);
        self.editor.set_caret(saved.caret.min(self.editor.text().len()));
        self.cards.invalidate();
    }

    fn show_recalled(&mut self, model: &Model, up: bool) -> bool {
        let current = self.recall.browsing.as_ref().and_then(|b| b.shown);
        let Some((id, prompt)) = step(&model.items, current, up) else {
            if !up && let Some(b) = self.recall.browsing.take() {
                self.restore_saved_draft(b.saved);
                return true;
            }
            return false;
        };
        let prompt = prompt.to_owned();
        self.enter_reversible_draft(model.generation, Some(id), &prompt, up);
        true
    }

    pub fn advance_recall(&mut self, model: &Model, focused: bool) -> bool {
        if !self.native {
            return false;
        }
        let mut changed = false;
        if let Some(saved) = self.recall.reset_if_changed(model) {
            self.restore_saved_draft(saved);
            changed = true;
        }
        if self.history.loading.is_some_and(|(g, _)| g != model.generation)
            || model.agent.is_some()
            || model.error.is_some()
        {
            self.history.loading = None;
        } else if self.history.is_open()
            && self.history.loading.is_some_and(|(_, version)| version != model.earlier_version)
        {
            self.history.loading = None;
            changed = true;
        }
        if focused && self.recall.loading.is_some_and(|(_, version)| version != model.earlier_version) {
            self.recall.cancel_load();
            if !self.show_recalled(model, true) {
                let _ = self.recall.load_earlier(model);
            }
            return true;
        }
        changed
    }

    pub(super) fn recall_key(&mut self, model: &Model, name: &KeyName, mods: Mods) -> bool {
        if !self.native || !mods.none() || model.agent.is_some() {
            return false;
        }
        if let Some(saved) = self.recall.reset_if_changed(model) {
            self.restore_saved_draft(saved);
        }
        let (caret, anchor) = self.editor.caret();
        let text = self.editor.text();
        let on_first_line = caret == anchor && !text[..caret].contains('\n');
        let on_last_line = caret == anchor && !text[caret..].contains('\n');
        match name {
            KeyName::Escape => {
                let was_loading = self.recall.loading.take().is_some();
                if let Some(b) = self.recall.browsing.take() {
                    self.restore_saved_draft(b.saved);
                    return true;
                }
                was_loading
            }
            KeyName::Up if on_first_line => {
                if self.recall.waiting() {
                    return true;
                }
                if self.show_recalled(model, true) {
                    return true;
                }
                if self.recall.load_earlier(model) {
                    return true;
                }
                self.recall.active()
            }
            KeyName::Down if self.recall.active() && on_last_line => {
                self.recall.cancel_load();
                self.show_recalled(model, false)
            }
            _ => false,
        }
    }

    pub(super) fn history_key(&mut self, model: &Model, name: &KeyName, mods: Mods, text: Option<&str>) -> bool {
        if !self.native {
            return false;
        }
        if matches!(name, KeyName::Char('r' | 'R')) && mods.ctrl && !mods.alt && !mods.shift {
            if self.history.is_open() {
                let count = self.history.items(model).len();
                self.history.step(count, true);
            } else {
                self.slash.close();
                self.files.close();
                self.picker = None;
                self.editor.close_menu();
                self.history.close();
                self.history.open = true;
            }
            return true;
        }
        if !self.history.is_open() {
            return false;
        }
        let items = self.history.items(model);
        let plain = mods.none();
        match name {
            KeyName::Escape => self.history.close(),
            KeyName::Up if plain => {
                if (items.is_empty() || self.history.selected == 0) && self.history.load_earlier(model) {
                    return true;
                }
                self.history.step(items.len(), false);
            }
            KeyName::Down if plain => {
                if (items.is_empty() || self.history.selected + 1 >= items.len()) && self.history.load_earlier(model) {
                    return true;
                }
                self.history.step(items.len(), true);
            }
            KeyName::Enter | KeyName::Tab if plain => {
                if !items.is_empty() {
                    let chosen = self.history.selected.min(items.len() - 1);
                    self.choose_history(model, &items[chosen]);
                } else {
                    self.history.close();
                }
            }
            KeyName::Backspace => {
                self.history.query.pop();
                self.history.selected = 0;
            }
            _ => {
                if let Some(typed) = text.filter(|t| !t.chars().any(char::is_control) && !mods.ctrl && !mods.alt) {
                    self.history.query.push_str(typed);
                    self.history.selected = 0;
                }
            }
        }
        true
    }

    pub(super) fn history_text(&mut self, text: &str) -> bool {
        if !self.native || !self.history.is_open() {
            return false;
        }
        self.history.query.push_str(text);
        self.history.selected = 0;
        true
    }

    pub(super) fn choose_history(&mut self, model: &Model, prompt: &str) {
        self.history.close();
        self.enter_reversible_draft(model.generation, None, prompt, false);
    }
}
