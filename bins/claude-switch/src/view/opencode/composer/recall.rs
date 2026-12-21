//! Native composer prompt recall (Up/Down) and searchable prompt history (Ctrl+R),
//! reusing Claude Chat's transcript prompt stepping (`view::chat::recall`) and popup
//! ranking/rendering (`view::chat::popups`).

use claude_switch_core::transcript::ItemId;
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use super::Composer;
use crate::opencode_chat::types::DraftText;
use crate::view::chat::popups::{HEADER, Kind, Plan, ROW, rank_prompts};
use crate::view::chat::recall::{prompt_text, step};
use crate::view::model::Model;

struct Browsing {
    generation: u64,
    shown: ItemId,
    draft: DraftText,
    attached_files: Vec<std::path::PathBuf>,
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

    fn reset_if_changed(&mut self, model: &Model) -> Option<(DraftText, Vec<std::path::PathBuf>)> {
        if self.loading.is_some_and(|(gen_id, _)| gen_id != model.generation)
            || model.agent.is_some()
            || model.error.is_some()
        {
            self.cancel_load();
        }
        if self.browsing.as_ref().is_some_and(|b| b.generation != model.generation || model.agent.is_some()) {
            return self.browsing.take().map(|b| (b.draft, b.attached_files));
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
}

impl HistoryPopup {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = 0;
        self.bounds = Rect::default();
        self.hits.clear();
        self.hover = None;
        self.pressed = None;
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
        let empty = "No earlier prompt matches. Up loads older history.";
        let plan = Plan { kind: Kind::History, bounds: self.bounds, items, selected, first, visible };
        self.hits = plan.draw(p, pal, &heading, empty, self.hover);
    }
}

impl Composer {
    pub(in crate::view::opencode) fn recall_waiting(&self) -> bool {
        self.recall.waiting()
    }

    pub(super) fn end_recall(&mut self) {
        self.recall.end();
    }

    /// Replaces the draft with plain text (for prompt recall / Ctrl+R fill) without touching
    /// `self.recall` itself.
    fn fill_recalled_text(&mut self, text: &str, caret_at_start: bool) {
        self.deferred_returns.clear();
        self.pictures.clear();
        self.attached_files.clear();
        self.limit_notice = None;
        self.slash.close();
        self.files.close();
        self.cards = super::cards::Cards::default();
        self.editor.set_text(text);
        self.editor.set_caret(if caret_at_start { 0 } else { self.editor.text().len() });
    }

    /// Restores a previously saved draft (text, paste cards, pictures, attached files) when leaving recall.
    fn restore_recalled_draft(&mut self, draft: DraftText, attached_files: Vec<std::path::PathBuf>) {
        self.deferred_returns.clear();
        self.limit_notice = None;
        self.slash.close();
        self.files.close();
        self.attached_files = attached_files;
        self.cards = super::cards::Cards::restore(&mut self.editor, &draft);
        self.pictures = draft.prompt.pictures.iter().map(super::pictures::Chip::restored).collect();
        if draft.prompt.unavailable {
            self.pictures.push(super::pictures::Chip::unavailable());
        }
    }

    fn show_recalled(&mut self, model: &Model, up: bool) -> bool {
        let current = self.recall.browsing.as_ref().map(|b| b.shown);
        let Some((id, prompt)) = step(&model.items, current, up) else {
            if !up && let Some(saved) = self.recall.browsing.take() {
                self.restore_recalled_draft(saved.draft, saved.attached_files);
                return true;
            }
            return false;
        };
        let prompt = prompt.to_owned();
        if self.recall.browsing.is_none() {
            let attached_files = self.attached_files.clone();
            let draft = self.cards.current_draft_without_files(&self.editor, &self.pictures, &self.deferred_returns);
            self.recall.browsing = Some(Browsing { generation: model.generation, shown: id, draft, attached_files });
        } else if let Some(b) = &mut self.recall.browsing {
            b.shown = id;
        }
        self.fill_recalled_text(&prompt, up);
        true
    }

    pub fn advance_recall(&mut self, model: &Model, focused: bool) -> bool {
        if !self.native {
            return false;
        }
        let mut changed = false;
        if let Some((saved, files)) = self.recall.reset_if_changed(model) {
            self.restore_recalled_draft(saved, files);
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
        if let Some((saved, files)) = self.recall.reset_if_changed(model) {
            self.restore_recalled_draft(saved, files);
        }
        let (caret, anchor) = self.editor.caret();
        let text = self.editor.text();
        let on_first_line = caret == anchor && !text[..caret].contains('\n');
        let on_last_line = caret == anchor && !text[caret..].contains('\n');
        match name {
            KeyName::Escape => {
                let was_loading = self.recall.loading.take().is_some();
                if let Some(saved) = self.recall.browsing.take() {
                    self.restore_recalled_draft(saved.draft, saved.attached_files);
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

    pub(super) fn history_key(
        &mut self,
        model: &Model,
        name: &KeyName,
        mods: Mods,
        text: Option<&str>,
    ) -> bool {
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
            KeyName::Up | KeyName::Down if plain => self.history.step(items.len(), *name == KeyName::Down),
            KeyName::Enter | KeyName::Tab if plain => {
                if !items.is_empty() {
                    let chosen = self.history.selected.min(items.len() - 1);
                    self.choose_history(&items[chosen]);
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

    pub(super) fn choose_history(&mut self, prompt: &str) {
        self.recall.end();
        self.history.close();
        self.fill_recalled_text(prompt, false);
    }
}
