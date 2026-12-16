//! Confirmation card for staging an OpenCode revert (Undo), reusing Claude Chat's Rewind UX
//! patterns (`view/chat/question/rewind.rs`) and OpenCode's raised ask-card styling.

use mdshared_ui::cursor::Cursor;
use mdshared_ui::focus::draw_ring;
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use crate::view::look;

const INSET: f32 = 16.0;
const TOP_PAD: f32 = 12.0;
const BOTTOM_PAD: f32 = 12.0;
const HEAD_H: f32 = 24.0;
const FOOT_H: f32 = 30.0;
const LINE_H: f32 = 19.0;
const CHOICE_H: f32 = 42.0;
const CHOICE_GAP: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RevertHit {
    RestoreBoth,
    RestoreConversation,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RevertAction {
    Unused,
    Redraw,
    Stage { message_id: String, files: bool },
}

#[derive(Clone, Debug)]
struct ConfirmState {
    message_id: String,
    prompt: String,
    running: bool,
    selected: usize,
    hover: Option<RevertHit>,
    pressed: Option<RevertHit>,
    hits: Vec<(Rect, RevertHit)>,
    area: Rect,
}

/// Undo confirmation card shown above the composer before staging a revert on OpenCode.
#[derive(Default)]
pub(super) struct RevertCard {
    state: Option<ConfirmState>,
}

impl RevertCard {
    pub fn is_open(&self) -> bool {
        self.state.is_some()
    }

    pub fn open(&mut self, message_id: String, prompt: String, running: bool) {
        self.state = Some(ConfirmState {
            message_id,
            prompt: collapse_single_line(&prompt, 160),
            running,
            selected: 0,
            hover: None,
            pressed: None,
            hits: Vec::new(),
            area: Rect::default(),
        });
    }

    pub fn close(&mut self) -> bool {
        self.state.take().is_some()
    }

    pub fn cancel_press(&mut self) -> bool {
        self.state.as_mut().is_some_and(|s| s.pressed.take().is_some())
    }

    pub fn pointer_left(&mut self) -> bool {
        self.state.as_mut().is_some_and(|s| s.hover.take().is_some())
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.state.as_ref().is_some_and(|s| s.area.h > 0.0 && s.area.contains(x, y))
    }

    pub fn cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        let state = self.state.as_ref()?;
        if state.area.h <= 0.0 || !state.area.contains(x, y) {
            return None;
        }
        if hit_at(state, x, y).is_some() { Some(Cursor::Hand) } else { Some(Cursor::Default) }
    }

    pub fn height(&self, width: f32, p: &mut Painter) -> f32 {
        let Some(state) = &self.state else { return 0.0 };
        let inner_w = (width - 2.0 * INSET).max(80.0);
        let mut h = TOP_PAD + HEAD_H + 8.0 + LINE_H + 8.0;
        h += p.paragraph_height(Face::Ui, 12.5, inner_w, BODY_CONVERSATION).ceil() + 4.0;
        h += p.paragraph_height(Face::Semibold, 12.0, inner_w, BODY_FILES_WARNING).ceil() + 4.0;
        if state.running {
            h += p.paragraph_height(Face::Ui, 12.0, inner_w, BODY_RUNNING_NOTE).ceil() + 4.0;
        }
        h += 6.0 + CHOICE_H * 2.0 + CHOICE_GAP + 10.0 + FOOT_H + BOTTOM_PAD;
        h.ceil()
    }

    pub fn draw(&mut self, p: &mut Painter, area: Rect, pal: &Palette) {
        let Some(state) = &mut self.state else { return };
        state.area = area;
        state.hits.clear();

        look::raised_box(p, pal, area, true);
        let clip = p.clip(area);
        let x = area.x + INSET;
        let w = (area.w - 2.0 * INSET).max(60.0);
        let mut y = area.y + TOP_PAD;

        // Header: icon + title + close button.
        let head = Rect::new(x, y, w, HEAD_H);
        p.icon(glyph::UNDO, 14.0, head.x + 8.0, head.cy(), pal.accent);
        p.text(Face::Semibold, 13.5, head.x + 24.0, head.cy(), "Undo to before", pal.text, (w - 56.0).max(0.0));
        let close_r = Rect::new(head.right() - 24.0, head.y, 24.0, 24.0);
        let close_hot = state.hover == Some(RevertHit::Cancel);
        if close_hot {
            p.rbox(close_r, 5.0, pal.hover);
        }
        p.icon(glyph::CLOSE, 13.0, close_r.cx(), close_r.cy(), if close_hot { pal.text } else { pal.muted });
        state.hits.push((close_r, RevertHit::Cancel));
        y += HEAD_H + 8.0;

        // Quoted prompt line.
        let quote = if state.prompt.is_empty() { "(empty message)" } else { state.prompt.as_str() };
        p.text(Face::Semibold, 13.5, x, y + LINE_H / 2.0, quote, pal.text, w);
        y += LINE_H + 8.0;

        // Description and explicit file-restore warning.
        let conv_h = p.paragraph_height(Face::Ui, 12.5, w, BODY_CONVERSATION).ceil();
        p.paragraph(Face::Ui, 12.5, x, y, w, BODY_CONVERSATION, pal.muted);
        y += conv_h + 4.0;

        let warn_h = p.paragraph_height(Face::Semibold, 12.0, w, BODY_FILES_WARNING).ceil();
        p.paragraph(Face::Semibold, 12.0, x, y, w, BODY_FILES_WARNING, pal.warn);
        y += warn_h + 4.0;

        if state.running {
            let run_h = p.paragraph_height(Face::Ui, 12.0, w, BODY_RUNNING_NOTE).ceil();
            p.paragraph(Face::Ui, 12.0, x, y, w, BODY_RUNNING_NOTE, pal.muted);
            y += run_h + 4.0;
        }

        y += 6.0;

        // Choices matching Claude Chat's Rewind card patterns.
        let choices = [
            (
                0usize,
                RevertHit::RestoreBoth,
                "1",
                "Restore conversation and files",
                "Reverts the conversation and restores workspace files modified since this message.",
            ),
            (
                1usize,
                RevertHit::RestoreConversation,
                "2",
                "Restore conversation only",
                "Stages the conversation boundary without modifying workspace files.",
            ),
        ];
        let edge = look::edge(pal);
        for (idx, hit, num, title, note) in choices {
            let row = Rect::new(x, y, w, CHOICE_H);
            let selected = state.selected == idx;
            let hot = state.hover == Some(hit);
            let pressed = state.pressed == Some(hit);
            let fill = if pressed {
                pal.press
            } else if selected {
                pal.on
            } else if hot {
                pal.hover
            } else {
                pal.bar
            };
            let border = if selected { mix(edge, pal.accent, 0.55) } else { edge };
            p.frame(row, 6.0, fill, border);
            if selected {
                draw_ring(p, pal, row, 6.0);
            }
            let badge = Rect::new(row.x + 10.0, row.y + 8.0, 20.0, 20.0);
            p.rbox(badge, 4.0, if selected { pal.accent } else { pal.page });
            p.text_center(Face::Semibold, 11.5, badge, num, if selected { pal.on_accent } else { pal.muted });
            let tx = badge.right() + 10.0;
            let tw = (row.right() - tx - 10.0).max(0.0);
            p.text(Face::Semibold, 12.5, tx, row.y + 14.0, title, pal.text, tw);
            p.text(Face::Ui, 11.0, tx, row.y + 30.0, note, pal.muted, tw);
            state.hits.push((row, hit));
            y += CHOICE_H + CHOICE_GAP;
        }

        y += 4.0;

        // Footer: keyboard hint on left, Cancel (Esc) on right.
        let foot = Rect::new(x, y, w, FOOT_H);
        let cancel_label = "Cancel (Esc)";
        let cancel_w = (p.measure(Face::Semibold, 12.0, cancel_label) + 22.0).ceil();
        let cancel_r = Rect::new(foot.right() - cancel_w, foot.y + 2.0, cancel_w, 26.0);
        let cancel_hot = state.hover == Some(RevertHit::Cancel);
        let cancel_fill = if state.pressed == Some(RevertHit::Cancel) {
            pal.press
        } else if cancel_hot {
            pal.hover
        } else {
            pal.bar
        };
        p.frame(cancel_r, 6.0, cancel_fill, edge);
        p.text_center(Face::Semibold, 12.0, cancel_r, cancel_label, pal.text);
        state.hits.push((cancel_r, RevertHit::Cancel));

        let hint = "↑↓ choose · Enter confirms · Esc cancels";
        let hint_w = (cancel_r.x - foot.x - 10.0).max(0.0);
        if hint_w > 60.0 {
            p.text(Face::Ui, 11.5, foot.x, foot.cy(), hint, pal.muted, hint_w);
        }

        p.restore(clip);
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> RevertAction {
        let Some(state) = &mut self.state else { return RevertAction::Unused };
        let prev = state.hover;
        state.hover = hit_at(state, x, y);
        if state.hover != prev { RevertAction::Redraw } else { RevertAction::Unused }
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, button: Button) -> RevertAction {
        let Some(state) = &mut self.state else { return RevertAction::Unused };
        if !state.area.contains(x, y) {
            return RevertAction::Unused;
        }
        if button == Button::Left
            && let Some(hit) = hit_at(state, x, y)
        {
            state.pressed = Some(hit);
            match hit {
                RevertHit::RestoreBoth => state.selected = 0,
                RevertHit::RestoreConversation => state.selected = 1,
                RevertHit::Cancel => {}
            }
            return RevertAction::Redraw;
        }
        RevertAction::Redraw
    }

    pub fn pointer_release(&mut self, x: f32, y: f32, button: Button) -> RevertAction {
        let Some(state) = &mut self.state else { return RevertAction::Unused };
        let Some(pressed) = state.pressed.take() else {
            return RevertAction::Unused;
        };
        if button != Button::Left || hit_at(state, x, y) != Some(pressed) {
            return RevertAction::Redraw;
        }
        match pressed {
            RevertHit::RestoreBoth => {
                let message_id = state.message_id.clone();
                self.state = None;
                RevertAction::Stage { message_id, files: true }
            }
            RevertHit::RestoreConversation => {
                let message_id = state.message_id.clone();
                self.state = None;
                RevertAction::Stage { message_id, files: false }
            }
            RevertHit::Cancel => {
                self.state = None;
                RevertAction::Redraw
            }
        }
    }

    pub fn key(&mut self, name: &KeyName, mods: Mods) -> RevertAction {
        let Some(state) = &mut self.state else { return RevertAction::Unused };
        if mods.ctrl || mods.alt {
            return RevertAction::Unused;
        }
        match name {
            KeyName::Escape => {
                self.state = None;
                RevertAction::Redraw
            }
            KeyName::Up | KeyName::Down | KeyName::Tab => {
                state.selected = 1 - state.selected;
                RevertAction::Redraw
            }
            KeyName::Char('1') if !mods.shift => {
                let message_id = state.message_id.clone();
                self.state = None;
                RevertAction::Stage { message_id, files: true }
            }
            KeyName::Char('2') if !mods.shift => {
                let message_id = state.message_id.clone();
                self.state = None;
                RevertAction::Stage { message_id, files: false }
            }
            KeyName::Enter if !mods.shift => {
                let files = state.selected == 0;
                let message_id = state.message_id.clone();
                self.state = None;
                RevertAction::Stage { message_id, files }
            }
            _ => RevertAction::Redraw,
        }
    }

    #[cfg(test)]
    pub fn test_hit_rect(&self, target: RevertHit) -> Option<Rect> {
        self.state.as_ref()?.hits.iter().rev().find_map(|(r, h)| (*h == target).then_some(*r))
    }
}

const BODY_CONVERSATION: &str =
    "The conversation goes back to before this message, and its text is restored into the message box.";
const BODY_FILES_WARNING: &str = "⚠ Files changed from this turn onward will be restored to before this message (later edits on disk can be overwritten).";
const BODY_RUNNING_NOTE: &str = "A turn is running — OpenCode will interrupt it and wait for idle before undoing.";

fn hit_at(state: &ConfirmState, x: f32, y: f32) -> Option<RevertHit> {
    state.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
}

fn collapse_single_line(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    for word in text.split_whitespace() {
        let add = word.chars().count() + usize::from(!out.is_empty());
        if chars + add > max_chars {
            out.push('…');
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        chars += add;
    }
    out
}
