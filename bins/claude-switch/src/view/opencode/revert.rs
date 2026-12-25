//! Confirmation cards for OpenCode undo/revert actions, reusing Claude Chat's Rewind UX patterns
//! (`view/chat/question/rewind.rs`) and OpenCode's raised ask-card safety guards (500 ms arm
//! delay, ignoring key repeat, and a non-destructive default where Enter without explicit focus
//! performs no destructive action).

use std::time::{Duration, Instant};

use mdshared_ui::cursor::Cursor;
use mdshared_ui::focus::draw_ring;
use mdshared_ui::gfx::{Face, Painter, Rect, mix};
use mdshared_ui::glyph;
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use crate::opencode_chat::types::{PromptText, RevertInfo};
use crate::view::look;

/// How long a newly opened or repositioned confirmation card ignores confirming keys/clicks,
/// matching `view/opencode/asks.rs` and Claude's cards.
pub(super) const ARM_DELAY: Duration = Duration::from_millis(500);

const INSET: f32 = 16.0;
const TOP_PAD: f32 = 12.0;
const BOTTOM_PAD: f32 = 12.0;
const HEAD_H: f32 = 24.0;
const FOOT_H: f32 = 30.0;
const LINE_H: f32 = 19.0;
const CHOICE_H: f32 = 42.0;
const CHOICE_GAP: f32 = 6.0;
const HINT_H: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RevertHit {
    RestoreBoth,
    RestoreConversation,
    ConfirmSend,
    ConfirmRedo,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevertFocus {
    Choice(usize),
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RevertAction {
    Unused,
    Redraw,
    Stage { message_id: String, files: bool },
    CommitAndSend { text: PromptText, expected: RevertInfo, outgoing: Option<String> },
    Redo { expected: RevertInfo },
}

#[derive(Clone, Debug)]
enum CardKind {
    Undo { message_id: String, prompt: String, running: bool },
    CommitSend { text: PromptText, prompt_preview: String, expected: RevertInfo, outgoing: Option<String> },
    Redo { expected: RevertInfo },
}

impl CardKind {
    fn file_summary(&self) -> Option<String> {
        const FILES_SHOWN: usize = 3;
        let expected = match self {
            Self::Undo { .. } => return None,
            Self::CommitSend { expected, .. } | Self::Redo { expected } => expected,
        };
        if expected.files.is_empty() {
            return None;
        }
        let mut names = expected
            .files
            .iter()
            .take(FILES_SHOWN)
            .map(|file| {
                let name = collapse_single_line(&file.file, 36);
                if file.status == "kept" { format!("{name} (kept)") } else { name }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let more = expected.files.len().saturating_sub(FILES_SHOWN);
        if more > 0 {
            names.push_str(&format!(", and {more} more"));
        }
        Some(names)
    }

    fn choice_count(&self) -> usize {
        match self {
            Self::Undo { .. } => 2,
            Self::CommitSend { .. } | Self::Redo { .. } => 1,
        }
    }

    fn stops(&self) -> Vec<RevertFocus> {
        match self {
            Self::Undo { .. } => vec![RevertFocus::Choice(0), RevertFocus::Choice(1), RevertFocus::Cancel],
            Self::CommitSend { .. } | Self::Redo { .. } => vec![RevertFocus::Choice(0), RevertFocus::Cancel],
        }
    }
}

#[derive(Clone, Debug)]
struct ConfirmState {
    kind: CardKind,
    /// `None` on open so pressing Enter without moving focus never triggers a destructive action.
    focused: Option<RevertFocus>,
    armed_at: Option<Instant>,
    last_area: Option<Rect>,
    hint: Option<&'static str>,
    hover: Option<RevertHit>,
    pressed: Option<RevertHit>,
    hits: Vec<(Rect, RevertHit)>,
    area: Rect,
}

impl ConfirmState {
    fn new(kind: CardKind, now: Instant) -> Self {
        Self {
            kind,
            focused: None,
            armed_at: Some(now + ARM_DELAY),
            last_area: None,
            hint: None,
            hover: None,
            pressed: None,
            hits: Vec::new(),
            area: Rect::default(),
        }
    }

    fn is_cooling(&self, now: Instant) -> bool {
        self.armed_at.is_some_and(|at| now < at)
    }

    fn expire_timers(&mut self, now: Instant) -> bool {
        if self.armed_at.is_some_and(|at| now >= at) {
            self.armed_at = None;
            if self.hint == Some(COOLING_HINT) {
                self.hint = None;
            }
            return true;
        }
        false
    }

    fn step_focus(&mut self, forward: bool) {
        let stops = self.kind.stops();
        if stops.is_empty() {
            return;
        }
        self.hint = None;
        self.focused = match self.focused {
            None => Some(if forward { stops[0] } else { stops[stops.len() - 1] }),
            Some(cur) => {
                let idx = stops.iter().position(|&s| s == cur).unwrap_or(0);
                let next = if forward { (idx + 1) % stops.len() } else { (idx + stops.len() - 1) % stops.len() };
                Some(stops[next])
            }
        };
    }
}

/// Undo / commit-revert confirmation card shown above the composer.
#[derive(Default)]
pub(super) struct RevertCard {
    pub(super) native: bool,
    state: Option<ConfirmState>,
}

impl RevertCard {
    pub fn is_open(&self) -> bool {
        self.state.is_some()
    }

    pub fn boundary_changed(&self, current: Option<&RevertInfo>) -> bool {
        match self.state.as_ref().map(|s| &s.kind) {
            Some(CardKind::CommitSend { expected, .. } | CardKind::Redo { expected }) => {
                current.is_none_or(|current| !current.same_boundary(expected))
            }
            _ => false,
        }
    }

    pub fn open(&mut self, message_id: String, prompt: String, running: bool, now: Instant) {
        self.state = Some(ConfirmState::new(
            CardKind::Undo { message_id, prompt: collapse_single_line(&prompt, 160), running },
            now,
        ));
    }

    pub fn open_commit_send(&mut self, text: PromptText, revert: &RevertInfo, outgoing: Option<String>, now: Instant) {
        let prompt_preview = collapse_single_line(&text, 160);
        self.state = Some(ConfirmState::new(
            CardKind::CommitSend { text, prompt_preview, expected: revert.clone(), outgoing },
            now,
        ));
    }

    pub fn open_redo(&mut self, expected: RevertInfo, now: Instant) {
        self.state = Some(ConfirmState::new(CardKind::Redo { expected }, now));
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

    pub fn deadline(&self) -> Option<Instant> {
        self.state.as_ref().and_then(|s| s.armed_at)
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        self.state.as_mut().is_some_and(|s| s.expire_timers(now))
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
        match &state.kind {
            CardKind::Undo { running, .. } => {
                h += p.paragraph_height(Face::Ui, 12.5, inner_w, BODY_CONVERSATION).ceil() + 4.0;
                h += p.paragraph_height(Face::Semibold, 12.0, inner_w, BODY_FILES_WARNING).ceil() + 4.0;
                if *running {
                    let note = if self.native { BODY_RUNNING_NOTE_NATIVE } else { BODY_RUNNING_NOTE };
                    h += p.paragraph_height(Face::Ui, 12.0, inner_w, note).ceil() + 4.0;
                }
            }
            CardKind::CommitSend { expected, .. } => {
                let body = commit_send_body(expected);
                h += p.paragraph_height(Face::Ui, 12.5, inner_w, &body).ceil() + 4.0;
                h += p.paragraph_height(Face::Semibold, 12.0, inner_w, BODY_COMMIT_WARNING).ceil() + 4.0;
            }
            CardKind::Redo { expected } => {
                h += p.paragraph_height(Face::Semibold, 12.0, inner_w, &redo_warning(expected)).ceil() + 4.0;
            }
        }
        if let Some(files) = state.kind.file_summary() {
            h += p.paragraph_height(Face::Ui, 12.0, inner_w, &files).ceil() + 4.0;
        }
        let choices = state.kind.choice_count() as f32;
        h += 6.0 + CHOICE_H * choices + CHOICE_GAP * (choices - 1.0).max(0.0);
        if state.hint.is_some() {
            h += 6.0 + HINT_H;
        }
        h += 10.0 + FOOT_H + BOTTOM_PAD;
        h.ceil()
    }

    pub fn draw(&mut self, p: &mut Painter, area: Rect, pal: &Palette, now: Instant) {
        let Some(state) = &mut self.state else { return };
        state.expire_timers(now);
        if state.last_area.is_some_and(|prev| area_changed(prev, area)) {
            state.armed_at = Some(now + ARM_DELAY);
            state.pressed = None;
        }
        state.last_area = Some(area);
        state.area = area;
        state.hits.clear();

        look::raised_box(p, pal, area, true);
        let clip = p.clip(area);
        let x = area.x + INSET;
        let w = (area.w - 2.0 * INSET).max(60.0);
        let mut y = area.y + TOP_PAD;

        let title = match &state.kind {
            CardKind::Undo { .. } => "Rewind to before",
            CardKind::CommitSend { .. } => "Keep undo and send message?",
            CardKind::Redo { .. } => "Redo and restore files?",
        };
        let head = Rect::new(x, y, w, HEAD_H);
        p.icon(glyph::UNDO, 14.0, head.x + 8.0, head.cy(), pal.accent);
        p.text(Face::Semibold, 13.5, head.x + 24.0, head.cy(), title, pal.text, (w - 56.0).max(0.0));
        let close_r = Rect::new(head.right() - 24.0, head.y, 24.0, 24.0);
        let close_hot = state.hover == Some(RevertHit::Cancel);
        if close_hot {
            p.rbox(close_r, 5.0, pal.hover);
        }
        p.icon(glyph::CLOSE, 13.0, close_r.cx(), close_r.cy(), if close_hot { pal.text } else { pal.muted });
        state.hits.push((close_r, RevertHit::Cancel));
        y += HEAD_H + 8.0;

        let quote = match &state.kind {
            CardKind::Undo { prompt, .. } => {
                if prompt.is_empty() {
                    "(empty message)"
                } else {
                    prompt.as_str()
                }
            }
            CardKind::CommitSend { prompt_preview, .. } => {
                if prompt_preview.is_empty() {
                    "(empty message)"
                } else {
                    prompt_preview.as_str()
                }
            }
            CardKind::Redo { .. } => "Restore the hidden conversation and its workspace changes.",
        };
        p.text(Face::Semibold, 13.5, x, y + LINE_H / 2.0, quote, pal.text, w);
        y += LINE_H + 8.0;

        match &state.kind {
            CardKind::Undo { running, .. } => {
                let conv_h = p.paragraph_height(Face::Ui, 12.5, w, BODY_CONVERSATION).ceil();
                p.paragraph(Face::Ui, 12.5, x, y, w, BODY_CONVERSATION, pal.muted);
                y += conv_h + 4.0;

                let warn_h = p.paragraph_height(Face::Semibold, 12.0, w, BODY_FILES_WARNING).ceil();
                p.paragraph(Face::Semibold, 12.0, x, y, w, BODY_FILES_WARNING, pal.warn);
                y += warn_h + 4.0;

                if *running {
                    let note = if self.native { BODY_RUNNING_NOTE_NATIVE } else { BODY_RUNNING_NOTE };
                    let run_h = p.paragraph_height(Face::Ui, 12.0, w, note).ceil();
                    p.paragraph(Face::Ui, 12.0, x, y, w, note, pal.muted);
                    y += run_h + 4.0;
                }
            }
            CardKind::CommitSend { expected, .. } => {
                let body = commit_send_body(expected);
                let body_h = p.paragraph_height(Face::Ui, 12.5, w, &body).ceil();
                p.paragraph(Face::Ui, 12.5, x, y, w, &body, pal.muted);
                y += body_h + 4.0;

                let warn_h = p.paragraph_height(Face::Semibold, 12.0, w, BODY_COMMIT_WARNING).ceil();
                p.paragraph(Face::Semibold, 12.0, x, y, w, BODY_COMMIT_WARNING, pal.warn);
                y += warn_h + 4.0;
            }
            CardKind::Redo { expected } => {
                let warning = redo_warning(expected);
                let h = p.paragraph_height(Face::Semibold, 12.0, w, &warning).ceil();
                p.paragraph(Face::Semibold, 12.0, x, y, w, &warning, pal.warn);
                y += h + 4.0;
            }
        }

        if let Some(files) = state.kind.file_summary() {
            let h = p.paragraph_height(Face::Ui, 12.0, w, &files).ceil();
            p.paragraph(Face::Ui, 12.0, x, y, w, &files, pal.muted);
            y += h + 4.0;
        }
        y += 6.0;

        let cooling = state.is_cooling(now);
        let edge = look::edge(pal);
        let choices: Vec<(usize, RevertHit, &str, &str, &str)> = match &state.kind {
            CardKind::Undo { .. } => vec![
                (
                    0,
                    RevertHit::RestoreBoth,
                    "1",
                    "Restore conversation and files",
                    "Reverts the conversation and restores workspace files modified since this message.",
                ),
                (
                    1,
                    RevertHit::RestoreConversation,
                    "2",
                    "Restore conversation only",
                    "Stages the conversation boundary without modifying workspace files.",
                ),
            ],
            CardKind::CommitSend { .. } => vec![(
                0,
                RevertHit::ConfirmSend,
                "1",
                "Send message and commit undo",
                "Permanently drops the hidden messages and sends your new prompt.",
            )],
            CardKind::Redo { .. } => vec![(
                0,
                RevertHit::ConfirmRedo,
                "1",
                "Redo and restore files",
                "Restores the conversation and rewrites the affected files.",
            )],
        };

        for (idx, hit, num, label, note) in choices {
            let row = Rect::new(x, y, w, CHOICE_H);
            let focused = state.focused == Some(RevertFocus::Choice(idx));
            let hot = !cooling && state.hover == Some(hit);
            let pressed = !cooling && state.pressed == Some(hit);
            let fill = if pressed {
                pal.press
            } else if focused {
                pal.on
            } else if hot {
                pal.hover
            } else {
                pal.bar
            };
            let border = if focused { mix(edge, pal.accent, 0.55) } else { edge };
            p.frame(row, 6.0, fill, border);
            if focused {
                draw_ring(p, pal, row, 6.0);
            }
            let badge = Rect::new(row.x + 10.0, row.y + 8.0, 20.0, 20.0);
            p.rbox(badge, 4.0, if focused { pal.accent } else { pal.page });
            p.text_center(Face::Semibold, 11.5, badge, num, if focused { pal.on_accent } else { pal.muted });
            let tx = badge.right() + 10.0;
            let tw = (row.right() - tx - 10.0).max(0.0);
            let title_ink = if cooling { pal.muted } else { pal.text };
            p.text(Face::Semibold, 12.5, tx, row.y + 14.0, label, title_ink, tw);
            p.text(Face::Ui, 11.0, tx, row.y + 30.0, note, pal.muted, tw);
            state.hits.push((row, hit));
            y += CHOICE_H + CHOICE_GAP;
        }

        if let Some(hint_msg) = state.hint {
            y += 2.0;
            p.text(Face::Ui, 11.5, x, y + HINT_H / 2.0, hint_msg, pal.warn, w);
            y += HINT_H;
        }

        y += 4.0;

        let foot = Rect::new(x, y, w, FOOT_H);
        let cancel_label = "Cancel (Esc)";
        let cancel_w = (p.measure(Face::Semibold, 12.0, cancel_label) + 22.0).ceil();
        let cancel_r = Rect::new(foot.right() - cancel_w, foot.y + 2.0, cancel_w, 26.0);
        let cancel_focused = state.focused == Some(RevertFocus::Cancel);
        let cancel_hot = state.hover == Some(RevertHit::Cancel);
        let cancel_fill = if state.pressed == Some(RevertHit::Cancel) {
            pal.press
        } else if cancel_focused {
            pal.on
        } else if cancel_hot {
            pal.hover
        } else {
            pal.bar
        };
        let cancel_border = if cancel_focused { mix(edge, pal.accent, 0.55) } else { edge };
        p.frame(cancel_r, 6.0, cancel_fill, cancel_border);
        if cancel_focused {
            draw_ring(p, pal, cancel_r, 6.0);
        }
        p.text_center(Face::Semibold, 12.0, cancel_r, cancel_label, pal.text);
        state.hits.push((cancel_r, RevertHit::Cancel));

        let hint = match &state.kind {
            CardKind::Undo { .. } => "↑↓/Tab choose · 1/2 pick · Esc cancels",
            CardKind::CommitSend { .. } => "↑↓/Tab choose · 1 sends · Esc cancels",
            CardKind::Redo { .. } => "↑↓/Tab choose · 1 redoes · Esc cancels",
        };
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

    pub fn pointer_press(&mut self, x: f32, y: f32, button: Button, now: Instant) -> RevertAction {
        let Some(state) = &mut self.state else { return RevertAction::Unused };
        state.expire_timers(now);
        if !state.area.contains(x, y) {
            return RevertAction::Unused;
        }
        if button == Button::Left
            && let Some(hit) = hit_at(state, x, y)
        {
            if hit != RevertHit::Cancel && state.is_cooling(now) {
                state.pressed = None;
                state.hint = Some(COOLING_HINT);
                return RevertAction::Redraw;
            }
            state.pressed = Some(hit);
            state.hint = None;
            state.focused = match hit {
                RevertHit::RestoreBoth | RevertHit::ConfirmSend | RevertHit::ConfirmRedo => {
                    Some(RevertFocus::Choice(0))
                }
                RevertHit::RestoreConversation => Some(RevertFocus::Choice(1)),
                RevertHit::Cancel => Some(RevertFocus::Cancel),
            };
            return RevertAction::Redraw;
        }
        RevertAction::Redraw
    }

    pub fn pointer_release(&mut self, x: f32, y: f32, button: Button, now: Instant) -> RevertAction {
        let Some(state) = &mut self.state else { return RevertAction::Unused };
        state.expire_timers(now);
        let Some(pressed) = state.pressed.take() else {
            return RevertAction::Unused;
        };
        if button != Button::Left || hit_at(state, x, y) != Some(pressed) {
            return RevertAction::Redraw;
        }
        if pressed == RevertHit::Cancel {
            self.state = None;
            return RevertAction::Redraw;
        }
        if state.is_cooling(now) {
            state.hint = Some(COOLING_HINT);
            return RevertAction::Redraw;
        }
        self.activate_choice(match pressed {
            RevertHit::RestoreBoth | RevertHit::ConfirmSend | RevertHit::ConfirmRedo => 0,
            RevertHit::RestoreConversation => 1,
            RevertHit::Cancel => unreachable!(),
        })
    }

    pub fn key(&mut self, name: &KeyName, mods: Mods, repeat: bool, now: Instant) -> RevertAction {
        let Some(state) = &mut self.state else { return RevertAction::Unused };
        state.expire_timers(now);
        if mods.ctrl || mods.alt {
            return RevertAction::Unused;
        }
        // Ignore held-key repeats so holding Enter (or 1/2/Esc) can never accidentally confirm.
        if repeat {
            return RevertAction::Redraw;
        }
        match name {
            KeyName::Escape => {
                self.state = None;
                RevertAction::Redraw
            }
            KeyName::Down => {
                state.step_focus(true);
                RevertAction::Redraw
            }
            KeyName::Up => {
                state.step_focus(false);
                RevertAction::Redraw
            }
            KeyName::Tab => {
                state.step_focus(!mods.shift);
                RevertAction::Redraw
            }
            KeyName::Char('1') if !mods.shift => {
                if state.is_cooling(now) {
                    state.hint = Some(COOLING_HINT);
                    return RevertAction::Redraw;
                }
                self.activate_choice(0)
            }
            KeyName::Char('2') if !mods.shift && matches!(state.kind, CardKind::Undo { .. }) => {
                if state.is_cooling(now) {
                    state.hint = Some(COOLING_HINT);
                    return RevertAction::Redraw;
                }
                self.activate_choice(1)
            }
            KeyName::Enter | KeyName::Space if !mods.shift => match state.focused {
                // Default without focus must do nothing destructive.
                None => {
                    state.hint = Some(CHOOSE_FIRST_HINT);
                    RevertAction::Redraw
                }
                Some(RevertFocus::Cancel) => {
                    self.state = None;
                    RevertAction::Redraw
                }
                Some(RevertFocus::Choice(idx)) => {
                    if state.is_cooling(now) {
                        state.hint = Some(COOLING_HINT);
                        return RevertAction::Redraw;
                    }
                    self.activate_choice(idx)
                }
            },
            _ => RevertAction::Redraw,
        }
    }

    fn activate_choice(&mut self, idx: usize) -> RevertAction {
        let Some(state) = self.state.take() else {
            return RevertAction::Redraw;
        };
        match state.kind {
            CardKind::Undo { message_id, .. } => RevertAction::Stage { message_id, files: idx == 0 },
            CardKind::CommitSend { text, expected, outgoing, .. } => {
                RevertAction::CommitAndSend { text, expected, outgoing }
            }
            CardKind::Redo { expected } => RevertAction::Redo { expected },
        }
    }

    #[cfg(test)]
    pub fn test_hit_rect(&self, target: RevertHit) -> Option<Rect> {
        self.state.as_ref()?.hits.iter().rev().find_map(|(r, h)| (*h == target).then_some(*r))
    }

    #[cfg(test)]
    pub(super) fn test_file_summary(&self) -> Option<String> {
        self.state.as_ref()?.kind.file_summary()
    }
}

const BODY_CONVERSATION: &str = "The conversation goes back to before this message. A message you wrote returns to the message box, or waits below the conversation if the box has a draft.";
const BODY_FILES_WARNING: &str = "⚠ Files changed from this turn onward will be restored to before this message (later edits on disk can be overwritten).";
const BODY_RUNNING_NOTE: &str = "A turn is running — OpenCode will interrupt it and wait for idle before undoing.";
const BODY_RUNNING_NOTE_NATIVE: &str =
    "A turn is running — the native agent will interrupt it and wait for idle before undoing.";
const BODY_COMMIT_WARNING: &str =
    "⚠ Sending now permanently commits this undo — Redo will no longer be available for the hidden turns.";
const COOLING_HINT: &str = "Just appeared — wait a moment.";
const CHOOSE_FIRST_HINT: &str = "Use ↑↓ or Tab to choose an option, or press Esc to cancel.";

fn redo_warning(expected: &RevertInfo) -> String {
    let files = expected.restored_files();
    let mut warning = if files == 0 {
        "Redo restores the messages only.".into()
    } else if files == 1 {
        "Redo rewrites one workspace file to its post-turn contents.".to_owned()
    } else {
        format!("Redo rewrites {files} workspace files to their post-turn contents.")
    };
    if let Some(kept) = expected.kept_note() {
        warning.push_str(&format!(" {kept}."));
    }
    warning
}

fn commit_send_body(expected: &RevertInfo) -> String {
    let hidden_messages = expected.hidden_messages;
    let restored_files = expected.restored_files();
    let mut parts = Vec::new();
    if hidden_messages == 1 {
        parts.push("1 hidden message".to_owned());
    } else if hidden_messages > 1 {
        parts.push(format!("{hidden_messages} hidden messages"));
    }
    if restored_files == 1 {
        parts.push("1 restored file".to_owned());
    } else if restored_files > 1 {
        parts.push(format!("{restored_files} restored files"));
    }
    parts.extend(expected.kept_note());
    if parts.is_empty() {
        "An undo is currently staged. Sending this message will keep the undo and drop the hidden turns.".to_owned()
    } else {
        format!(
            "An undo is currently staged ({}). Sending this message will keep the undo and drop the hidden turns.",
            parts.join(" · ")
        )
    }
}

fn area_changed(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() > 1.0 || (a.y - b.y).abs() > 1.0 || (a.w - b.w).abs() > 1.0 || (a.h - b.h).abs() > 1.0
}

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
