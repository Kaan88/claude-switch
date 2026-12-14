use claude_switch_core::transcript::ChatInfo;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::infobar::{ActionKind, Hit, InfoBar, Look, Severity, draw_infobar_with};
use mdshared_ui::theme::Palette;

use super::{Chat, Chip, Control, Drawer, Gate, commands, editor, paint::button, popups, submission};
use crate::state::Target;
use crate::view::look;

/// What the last full frame drew the message box with, for a field-only frame: the field is drawn
/// with the same placeholder, caret focus and agent colour, and only while the rest of the box
/// would come out the same.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FieldLook {
    pub focused: bool,
    pub wide: bool,
    pub stop: Option<bool>,
    pub welcome: bool,
    pub agent: Option<(String, mdshared_ui::gfx::Rgb)>,
    pub basis: FieldBasis,
}

/// What of the box besides its field a key can change: the notice, whether Send is armed for
/// something to send, the Queue pill in its place (its width moves the toolbar), the shell mode,
/// the attachments, a lock and the next prompt's chip.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FieldBasis {
    notice: Option<&'static str>,
    something: bool,
    queues: bool,
    shell: bool,
    chips: usize,
    locked: bool,
    next_prompt: bool,
}

impl FieldBasis {
    pub(super) fn of(chat: &Chat, info: &ChatInfo) -> Self {
        FieldBasis {
            notice: chat.notice(info),
            something: !chat.editor.text.trim().is_empty() || !chat.chips.is_empty(),
            queues: queues(chat),
            shell: chat.shell_mode,
            chips: chat.chips.len() + chat.card_count(),
            locked: chat.locked(),
            next_prompt: chat.popups.next_prompt.is_some(),
        }
    }
}

pub(super) struct Draw<'a> {
    pub pal: &'a Palette,
    pub focused: bool,
    pub wide: bool,
    pub hover: Option<Target>,
    pub hits: &'a mut Vec<(Rect, Target)>,
    pub pins: &'a [String],
    /// The quick-command chips in their order (Settings › Chat).
    pub chips: &'a [Control],
    /// Own command lines by slot; an empty one has no chip.
    pub own: &'a [String],
    /// A turn is running, and whether Stop's checks pass now: Stop stands in its own slot beside
    /// the Send button.
    pub stop: Option<bool>,
    /// A new session before its first message: the box says what can be typed.
    pub welcome: bool,
    /// The box sends to this subagent (its conversation is shown): its name and colour, which the
    /// box's edge and placeholder take.
    pub agent: Option<(String, mdshared_ui::gfx::Rgb)>,
    /// This tab's per-tab handover point override (`None` when using the global setting).
    pub handover_override: Option<claude_switch_core::compact::HardPoint>,
}

/// The chips in their default order.
pub(super) const DEFAULT_CHIPS: [Control; 7] = [
    Control::Model,
    Control::Effort,
    Control::Context,
    Control::Mode,
    Control::Compact,
    Control::Clear,
    Control::Commands,
];

/// The chip a Settings key names; `None` for a key this version does not know.
pub(crate) fn chip_control(key: &str) -> Option<Control> {
    let at = claude_switch_core::config::QUICK_CHIPS.iter().position(|(k, _)| *k == key)?;
    DEFAULT_CHIPS.get(at).copied()
}

/// The quick-command chips Settings shows, in order. The Compact chip is Switch's handover unless
/// Settings › Chat says Claude Code's `/compact`.
pub(crate) fn chips_of(prefs: &claude_switch_core::config::ChatPrefs) -> Vec<Control> {
    prefs
        .shown()
        .filter_map(chip_control)
        .map(|c| if c == Control::Compact && prefs.compact_handover { Control::Handover } else { c })
        .collect()
}

/// The Compact chip's label: what it runs.
pub(super) const HANDOVER_LABEL: &str = "Handover";
pub(super) const COMPACT_LABEL: &str = "/compact";

const MODE_W: f32 = 125.0;
/// An own command's widest chip.
const OWN_MAX: f32 = 150.0;

fn chip_width(control: Control) -> f32 {
    match control {
        Control::Model => MODEL_W,
        Control::Effort => EFFORT_CHIP_MAX,
        Control::Context => CONTEXT_CHIP_MAX,
        Control::Mode => MODE_W,
        Control::Compact | Control::Handover => 64.0,
        Control::Clear => 44.0,
        _ => 32.0,
    }
}
/// The room the notice's bar needs above the toolbar when its text is not known yet (the first
/// frame of a notice, before `notice_height` has measured the real bar).
pub(super) const NOTICE_ESTIMATE: f32 = 30.0;

/// The composer's notice as the toolkit's InfoBar (owner, 2026-12-01: the toolkit's piece
/// replaces the hand-drawn strip), and the control each action id (its index) stands for. The
/// buttons are the ones the strip had, left to right in the order it put them right to left;
/// the text wraps, so the bar is as tall as it needs and the layout takes its height.
pub(super) fn notice_bar(chat: &Chat, info: &ChatInfo) -> Option<(InfoBar, Vec<Control>)> {
    let note = chat.notice(info)?;
    let restore_failed = note == super::clipboard::RESTORE_FAILED;
    let mcp_warning = chat.mcp_warning == Some(note);
    // In the order the strip added them: the first is rightmost.
    let mut add: Vec<(&str, Control)> = Vec::new();
    let consent = note == super::clipboard::UNSAVED && chat.clipboard_offer.is_some() && !chat.locked();
    if let Some(note) = chat.wake_note {
        match note {
            super::WakeNote::Stuck => {
                add.push(("Try again", Control::WakeAgain));
                add.push(("Close tab", Control::CloseAsleep));
            }
        }
    } else if restore_failed {
        add.push(("Dismiss", Control::DismissClipboardNotice));
    } else if consent {
        add.push((SEND_WITHOUT_BACKUP, Control::SendWithoutClipboardBackup));
    } else if chat.enter_only() {
        add.push(("Cancel", Control::CancelSend));
        if chat.reason.is_none() {
            add.push(("Press Enter", Control::PressEnter));
        }
    } else if chat.locked() && chat.effort_step.is_none() {
        if chat.cancellable_wait() {
            add.push(("Cancel", Control::CancelSend));
        }
        if chat.queue.is_some() {
            add.push(("Send now", Control::SendNow));
            if chat.last_gate == Some(Gate::Running)
                && chat.can_stop(info)
                && let Some(turn) = chat.stop_turn
            {
                add.push(("Stop", Control::Stop(turn.0, turn.1)));
            }
        }
    } else if mcp_warning {
        add.push(("Switch to the terminal", Control::SwitchMcpToTerminal));
    } else if chat.error == Some(submission::CHECK) && chat.last_gate == Some(Gate::Check) && chat.reason.is_none() {
        add.push(("Send anyway", Control::Override));
    } else if chat.last_gate == Some(Gate::Running)
        && chat.can_stop(info)
        && let Some(turn) = chat.stop_turn
    {
        add.push(("Stop", Control::Stop(turn.0, turn.1)));
    } else if note == UNWATCHED {
        add.push(("Dismiss", Control::DismissUnwatched));
    }
    let severity =
        if chat.error == Some(note) || restore_failed || mcp_warning { Severity::Warning } else { Severity::Info };
    let text = if note == super::stream::UNRECORDED { chat.json_refusal.as_deref().unwrap_or(note) } else { note };
    let mut bar = InfoBar::new(severity, "", text).closable(mcp_warning).inline_actions(true);
    let mut controls = Vec::new();
    for (label, control) in add.into_iter().rev() {
        let kind = match control {
            Control::CancelSend | Control::DismissClipboardNotice | Control::DismissUnwatched => ActionKind::Subtle,
            Control::SendNow | Control::PressEnter | Control::WakeAgain => ActionKind::Accent,
            _ => ActionKind::Secondary,
        };
        bar = bar.action_with(controls.len() as u32, label, kind);
        controls.push(control);
    }
    Some((bar, controls))
}

/// The notice's height in the layout (its bar and the 2 px around it) in a box `width` wide, or
/// 0 without a notice.
pub(super) fn notice_height(p: &mut Painter, chat: &Chat, info: &ChatInfo, width: f32) -> f32 {
    notice_bar(chat, info).map_or(0.0, |(bar, _)| bar.height(p, (width - 4.0).max(0.0)).ceil() + 4.0)
}

/// What the left group takes on the toolbar's line: its chips but the permission mode (shown
/// only when there is room left), the gaps between them and the row's 1 px inset.
pub(super) fn left_group(chips: &[Control]) -> f32 {
    let fixed: Vec<f32> = chips.iter().filter(|c| **c != Control::Mode).map(|c| chip_width(*c)).collect();
    if fixed.is_empty() { 0.0 } else { fixed.iter().sum::<f32>() + 4.0 * (fixed.len() - 1) as f32 + 1.0 }
}

/// The message box's placeholder while a turn runs.
pub(super) const QUEUE_HINT: &str = "Message Claude while it works…";
/// The centre of the editor's first row, from its top.
const FIRST_ROW: f32 = 15.0;
/// The round Send button.
const SEND: f32 = 32.0;
/// Send while a turn runs: a message sent then waits in Claude Code's queue, so the button says so
/// (item 12). A pill, wider than the round button. The layout reserves the round one only, so the
/// pill is drawn when its extra width fits the old budget (always when stacked), else the round
/// button stays: the toolbar never stacks because of it.
const QUEUE_W: f32 = 50.0;
const PICKER_HEADER: f32 = 22.0;
const PICKER_ROW: f32 = 25.0;
const PILL_FONT: f32 = 11.5;
const CHIPS_PER_PAGE: usize = 3;
/// A long paste's card in the box at its widest, and its link back into the text.
const PASTE_CARD_W: f32 = 270.0;

/// The bytes a piece of a row takes in the draft: a card's mark is one character.
fn piece_len(piece: &editor::Piece<'_>) -> usize {
    match piece {
        editor::Piece::Text(text) => text.len(),
        editor::Piece::Card(_) => super::pasted::SLOT.len(),
    }
}
const SHOW_IN_FIELD: &str = "Show in text field ›";
const SEND_WITHOUT_BACKUP: &str = "Send anyway (some of your clipboard cannot be put back)";

pub(super) struct Suggestions {
    bounds: Rect,
    matches: Vec<usize>,
    selected: usize,
    first: usize,
    visible: usize,
}

impl Suggestions {
    pub fn pointer_behind(&self, mouse: (f32, f32)) -> (f32, f32) {
        if self.bounds.contains(mouse.0, mouse.1) { (-1.0, -1.0) } else { mouse }
    }
}

/// Said once in a tab that runs with Claude Code's own compaction while automatic handover is on.
pub(crate) const UNWATCHED: &str = "This tab still has Claude Code's own compaction: it started before automatic \
     handover was on. Close and reopen it to have Switch hand it over instead.";

/// What the composer says while a read-only panel card is up.
pub(super) const PANEL_UP: &str = "Close Claude Code's panel above to send.";
/// Notices about the terminal's prompt that a menu or panel card makes redundant.
const SCREEN_NOTICES: [&str; 3] =
    [super::submission::CHECK, super::submission::NO_QUIET_PROMPT, super::submission::NOT_EMPTY];

impl Chat {
    /// The picker and transcript use the same final rectangle, not the layout's maximum envelope.
    pub(super) fn suggestion_plan(&self, pins: &[String]) -> Option<Suggestions> {
        let r = self.layout.suggestions;
        let max_rows = ((r.h - PICKER_HEADER - 4.0) / PICKER_ROW).max(0.0) as usize;
        if !self.commands.open || max_rows == 0 {
            return None;
        }
        let matches = self.commands.matches(&self.editor.text, pins);
        let visible = matches.len().max(1).min(max_rows);
        let selected = self.commands.selected.min(matches.len().saturating_sub(1));
        let first = selected.saturating_sub(visible - 1);
        let h = PICKER_HEADER + PICKER_ROW * visible as f32 + 4.0;
        let bounds = Rect::new(r.x, r.bottom() - h, r.w, h);
        Some(Suggestions { bounds, matches, selected, first, visible })
    }

    pub(super) fn notice(&self, _info: &ChatInfo) -> Option<&'static str> {
        // With a menu or panel card up, the card says what the screen shows: the composer only
        // says why it waits, not that the terminal's prompt is not visible.
        let card = self
            .question
            .menu
            .as_ref()
            .filter(|_| self.question.visible())
            .map(|menu| if menu.panel() { PANEL_UP } else { super::Reason::Menu.label() })
            .or_else(|| {
                (self.question.blocked_shown() && self.question.visible()).then_some(super::Reason::Menu.label())
            });
        let error = match (self.error, card) {
            (Some(error), Some(card)) if SCREEN_NOTICES.contains(&error) => Some(card),
            (error, _) => error,
        };
        let reason = |r: super::Reason| match card {
            Some(card) if r == super::Reason::Menu => card,
            _ => r.label(),
        };
        self.shell_keys_notice()
            .or_else(|| {
                self.reason
                    .filter(|r| matches!(r, super::Reason::Permission | super::Reason::QuestionTerminal))
                    .map(super::Reason::label)
            })
            .or_else(|| (self.clipboard_restore.failed() && !self.locked()).then_some(super::clipboard::RESTORE_FAILED))
            .or_else(|| self.wake_note.map(super::WakeNote::text))
            .or_else(|| self.effort_step.as_ref().map(|step| step.notice()))
            .or(error)
            .or_else(|| {
                self.mcp_warning.filter(|_| !self.locked() && self.held_notice().is_none() && self.outbox.is_empty())
            })
            .or_else(|| self.layout_notice.map(|(text, _)| text))
            .or_else(|| self.recovery_notice())
            .or_else(|| self.reason.map(reason))
            .or_else(|| self.user_waiting())
            .or_else(|| self.held_notice())
            .or_else(|| (self.queue.is_some() && self.pictures_loading()).then_some("Preparing pasted pictures…"))
            .or_else(|| self.recall.waiting().then_some("Loading earlier prompts…"))
            .or_else(|| {
                self.queue.as_ref().map(|queue| {
                    if queue.sends_now() {
                        "Goes into the turn as soon as Claude Code's input takes it."
                    } else if self.last_gate == Some(Gate::Running) {
                        "A turn is running. This will be sent when it ends."
                    } else if self.drawer_focus {
                        "Queue paused while the terminal has focus."
                    } else {
                        "Not sent yet: waiting for Claude Code's prompt to be ready. It goes by itself."
                    }
                })
            })
            // Last, and only at rest with nothing on its way: a send's status and buttons (Cancel,
            // Send now, Stop) never wait behind it (review 2026-12-02).
            .or_else(|| {
                (!self.outbox.is_empty()).then_some(
                    "Not sent yet: waiting for the message box and Claude Code's prompt to be free. It goes by itself.",
                )
            })
            .or_else(|| self.unwatched_shown().then_some(UNWATCHED))
    }

    /// The compaction notice may show: nothing is queued, staged or running.
    fn unwatched_shown(&self) -> bool {
        self.unwatched && !self.locked() && !self.enter_only() && self.last_gate != Some(Gate::Running)
    }

    pub(super) fn attachment_pages(&self) -> usize {
        (self.chips.len() + self.card_count()).div_ceil(CHIPS_PER_PAGE).max(1)
    }
}

impl Draw<'_> {
    /// The row over the toolbar: the running shells' chip, then the goal Switch keeps for the
    /// session (its chip with the counter, Pause or Resume, and the goal itself as far as the
    /// row has room).
    pub(super) fn shell_chip(&mut self, p: &mut Painter, area: Rect, count: usize, goal: Option<&super::goal::Line>) {
        if area.h <= 0.0 {
            return;
        }
        let mut x = area.x + 3.0;
        if count > 0 {
            let label = crate::view::shells::running_label(count);
            let w = p.measure(Face::Semibold, PILL_FONT, &label) + 18.0;
            if w <= area.w {
                self.pill(p, Rect::new(x, area.y + 1.0, w, 21.0), &label, Control::Shells, false, true);
                x += w + 6.0;
            }
        }
        let Some(goal) = goal else { return };
        let w = (p.measure(Face::Semibold, PILL_FONT, &goal.label) + 18.0).ceil();
        if x + w > area.right() {
            return;
        }
        let running = goal.tone == super::goal::Tone::Running;
        self.pill(p, Rect::new(x, area.y + 1.0, w, 21.0), &goal.label, Control::Goal, running, true);
        x += w + 4.0;
        if let Some(label) = goal.toggle {
            let w = (p.measure(Face::Semibold, PILL_FONT, label) + 18.0).ceil();
            if x + w <= area.right() {
                self.pill(p, Rect::new(x, area.y + 1.0, w, 21.0), label, Control::GoalToggle, false, true);
                x += w + 4.0;
            }
        }
        let ink = if goal.tone == super::goal::Tone::Met { self.pal.text } else { self.pal.muted };
        p.text(Face::Ui, 11.5, x + 4.0, area.y + 11.5, &goal.detail, ink, (area.right() - x - 8.0).max(0.0));
    }

    pub fn composer(
        mut self,
        p: &mut Painter,
        chat: &mut Chat,
        info: &ChatInfo,
        suggestions: Option<Suggestions>,
        popup: Option<popups::Plan>,
        stream: bool,
    ) {
        chat.field_look = Some(FieldLook {
            focused: self.focused,
            wide: self.wide,
            stop: self.stop,
            welcome: self.welcome,
            agent: self.agent.clone(),
            basis: FieldBasis::of(chat, info),
        });
        let l = chat.layout;
        let clip = p.clip(l.composer);
        // A raised box: with the keyboard its border is a little stronger, not the accent.
        look::raised_box(p, self.pal, l.box_frame, self.focused);
        // Over a subagent's conversation the box is the agent's: its edge in the agent's colour.
        if let Some((_, colour)) = &self.agent {
            look::edged_box(p, self.pal, l.box_frame, *colour);
        }
        self.attachments(p, chat);
        self.editor(p, chat);
        self.shell_chip(p, l.shell_chip, chat.shell_count, chat.goal_line.as_ref());
        self.notice(p, chat, info);
        self.toolbar(p, chat, info, stream);
        p.restore(clip);
        chat.layout.suggestions =
            suggestions.as_ref().map(|s| s.bounds).or(popup.as_ref().map(|s| s.bounds)).unwrap_or_default();
        if let Some(suggestions) = suggestions {
            self.suggestions(p, chat, suggestions);
        } else if let Some(popup) = popup {
            self.popup(p, chat, popup);
        }
    }

    /// The text field alone, on the box's ground: a key's field-only frame (`draw_chat_field`).
    pub fn field(mut self, p: &mut Painter, chat: &mut Chat) {
        p.fill(chat.layout.editor, look::raised(self.pal));
        self.editor(p, chat);
    }

    /// The `@` file list or the Ctrl+R prompt search, drawn like the command list.
    fn popup(&mut self, p: &mut Painter, chat: &Chat, plan: popups::Plan) {
        let popups::Plan { kind, bounds: r, items, selected, first, visible } = plan;
        p.rbox(r, 8.0, self.pal.popup_line);
        p.rbox(r.inset(1.0), 7.0, self.pal.popup);
        self.hits.push((r, Target::Chat(Control::CommandBackground)));
        let clip = p.clip(r);
        let heading = match kind {
            popups::Kind::Files if chat.popups.loading_files() => "Files · reading the session folder…".to_owned(),
            popups::Kind::Files => "Files · ↑↓ choose · Tab or Enter inserts · Esc closes".to_owned(),
            popups::Kind::History => {
                format!("Earlier prompts · search: {}▏ · Ctrl+R next · Enter fills", chat.popups.query)
            }
        };
        p.text(Face::Ui, 11.0, r.x + 10.0, r.y + 11.0, &heading, self.pal.muted, r.w - 20.0);
        if items.is_empty() {
            let empty = match kind {
                popups::Kind::Files if chat.popups.loading_files() => "",
                popups::Kind::Files => "No matching file in the session folder.",
                popups::Kind::History => "No earlier prompt matches. Up loads older history.",
            };
            p.text(
                Face::Ui,
                12.0,
                r.x + 10.0,
                r.y + popups::HEADER + popups::ROW / 2.0,
                empty,
                self.pal.muted,
                r.w - 20.0,
            );
        }
        for (n, item) in items.iter().enumerate().skip(first).take(visible) {
            let row = Rect::new(
                r.x + 4.0,
                r.y + popups::HEADER + (n - first) as f32 * popups::ROW,
                r.w - 8.0,
                popups::ROW - 1.0,
            );
            let target = Target::Chat(Control::Popup(n));
            if n == selected || self.hover == Some(target) {
                p.rbox(row, 5.0, if n == selected { self.pal.on } else { self.pal.hover });
            }
            let shown = item.split_whitespace().collect::<Vec<_>>().join(" ");
            let face = if kind == popups::Kind::Files { Face::Mono } else { Face::Ui };
            p.text(face, 12.0, row.x + 8.0, row.cy(), &shown, self.pal.text, row.w - 16.0);
            self.hits.push((row, target));
        }
        p.restore(clip);
    }

    fn hit(&mut self, p: &mut Painter, r: Rect, label: &str, control: Control, picked: bool) {
        let target = Target::Chat(control);
        button(p, self.pal, r, label, self.hover == Some(target), picked);
        self.hits.push((r, target));
    }

    fn pill(&mut self, p: &mut Painter, r: Rect, label: &str, control: Control, picked: bool, enabled: bool) {
        let target = Target::Chat(control);
        let hover = enabled && self.hover == Some(target);
        let accent = picked && control == Control::Send;
        let fill = if accent {
            self.pal.accent
        } else if hover {
            self.pal.hover
        } else if picked {
            self.pal.on
        } else {
            self.pal.bar
        };
        let ink = if accent {
            self.pal.on_accent
        } else if picked {
            self.pal.accent
        } else if enabled {
            self.pal.text
        } else {
            self.pal.muted
        };
        p.rbox(r, r.h / 2.0, fill);
        debug_assert!(p.measure(Face::Semibold, PILL_FONT, label) <= r.w - 8.0, "{label} exceeds {}", r.w);
        p.text_center(Face::Semibold, PILL_FONT, r, label, ink);
        if enabled {
            self.hits.push((r, target));
        }
    }

    /// The strip above the text: the draft's long pastes as cards, in the order of the text,
    /// then the attached files and pictures. Each by its place in the strip.
    fn attachments(&mut self, p: &mut Painter, chat: &Chat) {
        let cards: Vec<&super::pasted::Paste> = chat.cards().map(|(_, paste)| paste).collect();
        let chips = chat.chips.len();
        if cards.is_empty() && chips == 0 {
            return;
        }
        let r = chat.layout.attachments;
        let mut x = r.x + 4.0;
        let pages = chat.attachment_pages();
        let more = if pages > 1 { 62.0 } else { 0.0 };
        let slot = ((r.right() - x - more) / CHIPS_PER_PAGE as f32 - 6.0).clamp(0.0, 150.0);
        let page_end = (cards.len() + chips).min((chat.chip_page + 1) * CHIPS_PER_PAGE);
        for i in chat.chip_page * CHIPS_PER_PAGE..page_end {
            if let Some(paste) = cards.get(i) {
                // Wider than a file's chip, as far as the chips after it on the page leave room.
                let after = (page_end - i - 1) as f32 * (slot + 6.0);
                let w = (r.right() - more - x - after - 6.0).min(PASTE_CARD_W).max(slot);
                let card = Rect::new(x, r.y + 1.0, w, 42.0);
                self.paste_card(p, chat, card, i, paste);
                x = card.right() + 6.0;
                continue;
            }
            let i = i - cards.len();
            let chip = &chat.chips[i];
            if chip.picture_bytes().is_some() {
                let card = Rect::new(x, r.y + 1.0, slot.min(65.0), 42.0);
                p.rbox(card, 5.0, self.pal.bar);
                if let Some(im) = chip.picture().and_then(|pic| pic.thumbnail.as_ref()) {
                    let s = ((card.w - 3.0).max(0.0) / im.w as f32).min(40.0 / im.h as f32);
                    let (w, h) = (im.w as f32 * s, im.h as f32 * s);
                    p.image(&im.rgba, im.w, im.h, Rect::new(card.cx() - w / 2.0, card.cy() - h / 2.0, w, h), 4.0, 1.0);
                } else {
                    p.text(
                        Face::Ui,
                        11.5,
                        card.x + 6.0,
                        card.cy() + 4.0,
                        match chip {
                            Chip::Loading(_) => "Loading…",
                            Chip::PictureFailed => "Failed",
                            _ => "Picture",
                        },
                        self.pal.text,
                        (card.w - 12.0).max(0.0),
                    );
                }
                if !chat.editor_locked() {
                    self.hit(p, Rect::new(card.right() - 17.0, card.y, 17.0, 17.0), "×", Control::Remove(i), false);
                }
                x = card.right() + 6.0;
                continue;
            }
            let Chip::Path(path) = chip else { continue };
            let chip = Rect::new(x, r.y + 8.0, slot, 26.0);
            p.rbox(chip, 6.0, self.pal.bar);
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("File");
            p.text(Face::Ui, 11.5, chip.x + 7.0, chip.cy(), name, self.pal.text, (chip.w - 26.0).max(0.0));
            if !chat.editor_locked() {
                self.hit(p, Rect::new(chip.right() - 19.0, chip.y, 19.0, chip.h), "×", Control::Remove(i), false);
            }
            x += slot + 6.0;
        }
        if pages > 1 {
            let label = format!("{}/{} ›", chat.chip_page + 1, pages);
            self.hit(p, Rect::new(r.right() - 62.0, r.y + 8.0, 60.0, 26.0), &label, Control::MoreChips, false);
        }
    }

    /// A long paste's card (`pasted.rs`): its first line and size, a click shows it in the viewer;
    /// "Show in text field ›" puts its text back in place of it, × takes it out. The first line
    /// and the count of lines were made with the card: nothing of a big paste is read here.
    fn paste_card(&mut self, p: &mut Painter, chat: &Chat, card: Rect, i: usize, paste: &super::pasted::Paste) {
        let open = Target::Chat(Control::OpenPaste(i));
        p.rbox(card, 6.0, if self.hover == Some(open) { self.pal.hover } else { self.pal.bar });
        self.hits.push((card, open));
        let icon = Rect::new(card.x + 7.0, card.y + 8.0, 26.0, 26.0);
        p.rbox(icon, 5.0, self.pal.on);
        p.icon(mdshared_ui::glyph::DOC, 13.0, icon.cx(), icon.cy(), self.pal.accent);
        let editable = !chat.editor_locked();
        let x = icon.right() + 8.0;
        let right = card.right() - if editable { 20.0 } else { 7.0 };
        let (first, _) = paste.summary();
        p.text(Face::Semibold, 11.5, x, card.y + 14.0, first, self.pal.text, (right - x).max(0.0));
        let row = card.y + 29.0;
        if !editable {
            p.text(Face::Ui, 10.5, x, row, paste.detail(), self.pal.muted, (right - x).max(0.0));
            return;
        }
        let link_w = p.measure(Face::Ui, 10.5, SHOW_IN_FIELD);
        let room = card.right() - 7.0 - x - link_w - 8.0;
        // As much of "Pasted text · N lines" as leaves the link its room.
        let shown = [paste.detail(), "Pasted text"].into_iter().find(|d| p.measure(Face::Ui, 10.5, d) <= room);
        let link_x = match shown {
            Some(d) => {
                p.text(Face::Ui, 10.5, x, row, d, self.pal.muted, room);
                x + p.measure(Face::Ui, 10.5, d) + 8.0
            }
            None => x,
        };
        let link = Rect::new(link_x, row - 8.0, link_w.min(card.right() - 7.0 - link_x).max(0.0), 16.0);
        let unpaste = Target::Chat(Control::Unpaste(i));
        let ink = if self.hover == Some(unpaste) { self.pal.text } else { self.pal.accent };
        p.text(Face::Ui, 10.5, link.x, row, SHOW_IN_FIELD, ink, link.w);
        self.hits.push((link, unpaste));
        self.hit(p, Rect::new(card.right() - 17.0, card.y, 17.0, 17.0), "×", Control::RemovePaste(i), false);
    }

    fn editor(&mut self, p: &mut Painter, chat: &mut Chat) {
        let e = chat.layout.editor;
        self.hits.push((e, Target::Chat(Control::Editor)));
        let c = p.clip(e);
        let x = e.x + editor_left(chat.shell_mode);
        let width = editor_text_width(e, chat.shell_mode);
        if chat.shell_mode {
            // Claude Code's own mark for its shell mode; a click leaves it.
            let mark = Rect::new(e.x + 8.0, e.y + FIRST_ROW - SHELL_MARK / 2.0, SHELL_MARK, SHELL_MARK);
            let target = Target::Chat(Control::ShellMode);
            let fill = if self.hover == Some(target) { self.pal.hover } else { self.pal.on };
            p.rbox(mark, 6.0, fill);
            p.text_center(Face::Semibold, 13.0, mark, "!", self.pal.accent);
            self.hits.push((mark, target));
        }
        let next_chip = chat.popups.next_prompt.clone().filter(|_| !chat.locked());
        // While a turn runs a message goes into it (or waits for it), and the box says so.
        let to_agent = self.agent.as_ref().map(|(name, _)| format!("Message {name}…"));
        let hint = match () {
            _ if chat.shell_mode => super::shell::HINT,
            _ if to_agent.is_some() => to_agent.as_deref().unwrap_or_default(),
            _ if self.stop.is_some() && !chat.locked() => QUEUE_HINT,
            _ if self.welcome => super::welcome::HINT,
            _ => "Message Claude Code…",
        };
        let ed = &mut chat.editor;
        ed.flow(p, width, e.h);
        let selection = ed.selection();
        let caret_row = ed.caret_row();
        if ed.text.is_empty() {
            let ink = match &self.agent {
                Some((_, colour)) if !chat.shell_mode => *colour,
                _ => self.pal.muted,
            };
            p.text(editor::FACE, editor::TEXT_SIZE, x, e.y + FIRST_ROW, hint, ink, width);
            if let Some(next) = next_chip.as_deref() {
                let label = format!("↳ {}  ·  Tab", short(next, 80));
                let w = (p.measure(Face::Ui, PILL_FONT, &label) + 18.0).min(width);
                let r = Rect::new(x - 2.0, e.y + FIRST_ROW + editor::LINE - 10.0, w, 20.0);
                let target = Target::Chat(Control::NextPrompt);
                p.rbox(r, 10.0, if self.hover == Some(target) { self.pal.hover } else { self.pal.bar });
                p.text(Face::Ui, PILL_FONT, r.x + 9.0, r.cy(), &label, self.pal.text, r.w - 14.0);
                self.hits.push((r, target));
            }
        }
        for (i, row) in ed.rows.iter().enumerate().skip(ed.scroll).take(ed.visible) {
            let y = e.y + FIRST_ROW + (i - ed.scroll) as f32 * editor::LINE;
            let span = &ed.text[row.clone()];
            let before = |at| ed.stop_in(i, at).unwrap_or(0.0);
            let start = selection.start.max(row.start);
            let end = selection.end.min(row.end);
            let selected = (end > start).then(|| (before(start), before(end)));
            let caret = (self.focused && i == caret_row).then(|| before(ed.caret.min(row.end)));
            if let Some((a, b)) = selected {
                p.fill(Rect::new(x + a, y - 10.0, b - a, 20.0), self.pal.on);
            }
            // The row's text, and a card's mark as its pill where it stands. A display hyphen
            // joins the last text of the row; a row that ends in a card gets one after it.
            let hyphen = editor::hyphen(&ed.text, row, &ed.pastes);
            let mut pieces = editor::pieces(span, row.start, &ed.pastes, ed.mark_width());
            let joined = hyphen && matches!(pieces.last(), Some(editor::Piece::Text(text)) if !text.is_empty());
            let joined = if joined { pieces.pop() } else { None };
            let mut at = row.start;
            for piece in &pieces {
                let from = at;
                at += piece_len(piece);
                match piece {
                    editor::Piece::Text(text) if !text.is_empty() => {
                        // Rows are wrapped by summed advances; shaping the row whole may differ by a hair.
                        p.text(editor::FACE, editor::TEXT_SIZE, x + before(from), y, text, self.pal.text, width + 8.0);
                    }
                    editor::Piece::Card(w) => {
                        let pill = Rect::new(x + before(from), y - 9.0, *w, 18.0);
                        p.rbox(pill, 5.0, self.pal.bar);
                        p.text_center(
                            editor::MARK_FACE,
                            editor::MARK_SIZE,
                            pill,
                            super::pasted::MARK_LABEL,
                            self.pal.text,
                        );
                    }
                    editor::Piece::Text(_) => {}
                }
            }
            if let Some(editor::Piece::Text(text)) = joined {
                let text = format!("{text}-");
                p.text(editor::FACE, editor::TEXT_SIZE, x + before(at), y, &text, self.pal.text, width + 8.0);
            } else if hyphen {
                p.text(editor::FACE, editor::TEXT_SIZE, x + before(at), y, "-", self.pal.text, width + 8.0);
            }
            if let Some(at) = caret {
                p.fill(Rect::new(x + at, y - 9.0, p.px(), 18.0), self.pal.accent);
            }
        }
        p.restore(c);
    }

    fn notice(&mut self, p: &mut Painter, chat: &Chat, info: &ChatInfo) {
        let Some((bar, controls)) = notice_bar(chat, info) else { return };
        let r = chat.layout.notice.inset(2.0);
        let hover = if self.hover == Some(Target::Chat(Control::DismissMcpWarning)) {
            Some(Hit::Close)
        } else {
            controls.iter().position(|c| self.hover == Some(Target::Chat(*c))).map(|i| Hit::Action(i as u32))
        };
        draw_infobar_with(p, self.pal, r, &bar, Look { hover, ..Look::default() });
        let parts = bar.parts(p, r);
        if let Some(close) = parts.close {
            self.hits.push((close, Target::Chat(Control::DismissMcpWarning)));
        }
        for (id, rect) in parts.actions {
            if let Some(&control) = controls.get(id as usize) {
                self.hits.push((rect, Target::Chat(control)));
            }
        }
    }

    /// Send reads "Queue" while a send would queue and the toolbar has the room for the wider
    /// button (see `QUEUE_W`).
    fn queue_pill(&self, chat: &Chat) -> bool {
        let l = chat.layout;
        let base = TOOLBAR_RIGHT + if self.wide { DETAILS_W } else { 0.0 };
        queues(chat) && (l.stacked || l.toolbar.w - base - left_group(self.chips) >= QUEUE_W - SEND)
    }

    fn toolbar(&mut self, p: &mut Painter, chat: &Chat, info: &ChatInfo, stream: bool) {
        let l = chat.layout;
        let r = l.toolbar;
        let mut x = r.x + 1.0;
        // A line of the toolbar is as high as Send; the chips sit in its middle.
        let top = r.y + (SEND - 24.0) / 2.0;
        let model = chat.chip_model(info).unwrap_or("Model");
        let model = model_label(p, model);
        let effort = chat.effort_label(info);
        let compacted = info.compacted;
        let after = info.compacted_size.map_or_else(|| "—".to_owned(), tokens);
        let context = match (info.context, self.handover_override) {
            (_, Some(point)) => {
                let limit = crate::auto_handover::point_short_label(point);
                if compacted {
                    format!("After {after} / {limit}")
                } else if let Some(n) = info.context {
                    format!("{} / {limit}", tokens(n))
                } else {
                    format!("Context / {limit}")
                }
            }
            (_, None) if compacted => format!("After {after}"),
            (Some(n), None) => format!("Context {}", tokens(n)),
            (None, None) => "Context —".into(),
        };
        // Reserve fixed widths for values so a change cannot move adjacent controls.
        let level = effort.trim_end_matches(" (default)");
        let effort = format!("{level} ▾");
        let context_w = if self.handover_override.is_some() {
            (p.measure(Face::Semibold, PILL_FONT, &context) + 12.0).ceil().max(CONTEXT_CHIP_MAX)
        } else {
            CONTEXT_CHIP_MAX
        };
        let extra_context = if self.chips.contains(&Control::Context) { context_w - CONTEXT_CHIP_MAX } else { 0.0 };
        let pill = self.queue_pill(chat);
        let base = TOOLBAR_RIGHT + if self.wide { DETAILS_W } else { 0.0 };
        let right = if l.stacked { 0.0 } else { base + if pill { QUEUE_W - SEND } else { 0.0 } };
        let room = r.w - right - left_group(self.chips) - extra_context;
        // The permission mode, when the row has room left for it.
        let mode = chat.mode_label();
        let mode_shown = room >= MODE_W + 4.0;
        for &control in self.chips {
            let label = match control {
                Control::Model => model.as_str(),
                Control::Effort => effort.as_str(),
                Control::Context => context.as_str(),
                Control::Mode if mode_shown => mode.as_str(),
                Control::Mode => continue,
                Control::Compact => COMPACT_LABEL,
                Control::Handover => HANDOVER_LABEL,
                Control::Clear => "Clear",
                _ => "/ …",
            };
            let w = if control == Control::Context { context_w } else { chip_width(control) };
            if x + w > r.right() - right {
                continue;
            }
            let chip = Rect::new(x, top, w, 24.0);
            if control == Control::Effort {
                self.effort_pill(p, chip, &effort, level, chat.ultracode_on());
            } else {
                self.toolbar_pill(
                    p,
                    chip,
                    label,
                    Target::Chat(control),
                    (control == Control::Commands && chat.commands.open)
                        || (control == Control::Context && self.handover_override.is_some()),
                    true,
                );
            }
            x += w + 4.0;
        }
        // Own commands after the others, each only when it fits whole before the right group.
        let end = r.right() - right;
        for (n, line) in self.own.iter().enumerate().filter(|(_, line)| !line.is_empty()) {
            let fits = |p: &mut Painter, text: &str| {
                let w = (p.measure(Face::Semibold, PILL_FONT, text) + 16.0).ceil();
                (w <= OWN_MAX).then_some(w)
            };
            let name = line.split(' ').next().unwrap_or(line);
            let Some((label, w)) =
                fits(p, line).map(|w| (line.as_str(), w)).or_else(|| fits(p, name).map(|w| (name, w)))
            else {
                continue;
            };
            if x + w > end {
                break;
            }
            self.toolbar_pill(
                p,
                Rect::new(x, top, w, 24.0),
                label,
                Target::Chat(Control::Own(n)),
                false,
                !chat.locked(),
            );
            x += w + 4.0;
        }
        let row = r.y + if l.stacked { SEND - 2.0 } else { 0.0 };
        let width = if self.queue_pill(chat) { QUEUE_W } else { SEND };
        let rsend = Rect::new(r.right() - width - 1.0, row, width, SEND);
        let y = row + (SEND - 24.0) / 2.0;
        // The slot left of Send is kept for the small Stop, so nothing moves when it shows.
        let mut x = rsend.x - STOP_SLOT - 4.0;
        // The round button is always Send. While a turn runs Stop stands in its own slot beside
        // it, draft or not: a send into the running turn never turns the button under the
        // pointer into Stop.
        self.send(p, chat, rsend);
        if let Some(ready) = self.stop {
            self.stop_button(p, Rect::new(x + 1.0, y, 24.0, 24.0), chat.stop_turn.filter(|_| ready));
        }
        if self.wide {
            x -= 58.0;
            self.toolbar_pill(
                p,
                Rect::new(x, y, 58.0, 24.0),
                "Details",
                Target::Chat(Control::Panel),
                !chat.side_hidden,
                true,
            );
            x -= 4.0;
        }
        x -= 82.0;
        self.toolbar_pill(
            p,
            Rect::new(x, y, 82.0, 24.0),
            if stream {
                "CLI"
            } else if chat.drawer == Drawer::Closed {
                "CLI ▴"
            } else {
                "CLI ▾"
            },
            if stream { Target::ChatMode(false) } else { Target::Chat(Control::Drawer) },
            !stream && chat.drawer != Drawer::Closed,
            true,
        );
        x -= 63.0;
        let attach = Rect::new(x, y, 59.0, 24.0);
        self.toolbar_pill(p, attach, "Attach…", Target::Chat(Control::Attach), false, !chat.locked());
    }

    /// Stop: a small plain button with a square, beside Send. It is dimmed and takes no click
    /// while its checks fail; a click goes the way every Stop does.
    fn stop_button(&mut self, p: &mut Painter, r: Rect, turn: Option<crate::view::working::Turn>) {
        let pal = self.pal;
        let target = turn.map(|turn| Target::Chat(Control::Stop(turn.0, turn.1)));
        let hot = target.is_some() && self.hover == target;
        let side = 9.0;
        let square = Rect::new(r.cx() - side / 2.0, r.cy() - side / 2.0, side, side);
        if hot {
            p.rbox(r, 6.0, pal.hover);
        }
        p.rbox(square, 2.0, if turn.is_some() { pal.text } else { pal.faint });
        if let Some(target) = target {
            self.hits.push((r, target));
        }
    }

    /// Send: a round button, the accent with an up arrow when there is something to send and the
    /// gate allows it, grey when not.
    fn send(&mut self, p: &mut Painter, chat: &Chat, r: Rect) {
        let pal = self.pal;
        let target = Target::Chat(Control::Send);
        let enabled = !chat.locked();
        let armed =
            enabled && chat.recovery_notice().is_none() && matches!(chat.last_gate, Some(Gate::Ready | Gate::Running));
        let something = !chat.editor.text.trim().is_empty() || !chat.chips.is_empty() || chat.pasted();
        let hot = enabled && self.hover == Some(target);
        let ground = look::raised(pal);
        let (fill, ink) = if armed && something {
            (if hot { mdshared_ui::gfx::mix(pal.accent, pal.on_accent, 0.12) } else { pal.accent }, pal.on_accent)
        } else {
            (if hot { pal.hover } else { look::quiet_fill(pal, ground) }, if enabled { pal.muted } else { pal.faint })
        };
        if self.queue_pill(chat) {
            p.rbox(r, r.h / 2.0, fill);
            p.text_center(Face::Semibold, PILL_FONT, r, "Queue", ink);
        } else {
            look::round_icon(p, r, fill, look::ARROW_UP, 16.0, ink);
        }
        if enabled {
            self.hits.push((r, target));
        }
    }

    /// The effort level, purple (label and lit dots) while Claude Code's own Ultracode is on, as
    /// its terminal draws the word.
    fn effort_pill(&mut self, p: &mut Painter, r: Rect, label: &str, level: &str, ultracode: bool) {
        let target = Target::Chat(Control::Effort);
        let ground = if self.hover == Some(target) { self.pal.hover } else { self.pal.field };
        p.rbox(r, 5.0, ground);
        let ultra = ultracode.then(|| look::ultra(self.pal, ground));
        let active = commands::EFFORT.iter().position(|&name| name == level).map(|n| n + 1).unwrap_or(0);
        for n in 0..5 {
            let dot = Rect::new(r.x + 5.0 + n as f32 * 5.0, r.cy() - 2.0, 4.0, 4.0);
            p.rbox(dot, 2.0, if n < active { ultra.unwrap_or(self.pal.accent) } else { self.pal.line });
        }
        debug_assert!(p.measure(Face::Semibold, PILL_FONT, label) <= r.w - 33.0);
        let ink = ultra.unwrap_or(self.pal.text);
        p.text_center(Face::Semibold, PILL_FONT, Rect::new(r.x + 29.0, r.y, r.w - 31.0, r.h), label, ink);
        self.hits.push((r, target));
    }

    fn toolbar_pill(&mut self, p: &mut Painter, r: Rect, label: &str, target: Target, picked: bool, enabled: bool) {
        let state = matches!(target, Target::Chat(Control::Model | Control::Effort | Control::Context | Control::Mode));
        let panel = matches!(
            target,
            Target::Chat(Control::Attach | Control::Drawer | Control::Panel) | Target::ChatMode(false)
        );
        let fill = if enabled && self.hover == Some(target) {
            self.pal.hover
        } else if picked {
            self.pal.on
        } else if state {
            self.pal.field
        } else if panel {
            self.pal.bar
        } else {
            self.pal.page
        };
        p.rbox(r, if state { 5.0 } else { 12.0 }, fill);
        let ink = if !enabled {
            self.pal.muted
        } else if picked {
            self.pal.accent
        } else {
            self.pal.text
        };
        debug_assert!(p.measure(Face::Semibold, PILL_FONT, label) <= r.w - 8.0, "{label} exceeds {}", r.w);
        p.text_center(Face::Semibold, PILL_FONT, r, label, ink);
        if enabled {
            self.hits.push((r, target));
        }
    }

    fn suggestions(&mut self, p: &mut Painter, chat: &Chat, plan: Suggestions) {
        let Suggestions { bounds: r, matches, selected, first, visible } = plan;
        p.rbox(r, 8.0, self.pal.popup_line);
        p.rbox(r.inset(1.0), 7.0, self.pal.popup);
        self.hits.push((r, Target::Chat(Control::CommandBackground)));
        let clip = p.clip(r);
        let heading = if chat.commands.loading() {
            "Commands · reading local names…"
        } else {
            "Commands · ↑↓ choose · Tab fills · Enter runs"
        };
        p.text(Face::Ui, 11.0, r.x + 10.0, r.y + 11.0, heading, self.pal.muted, r.w - 20.0);
        if matches.is_empty() {
            p.text(
                Face::Ui,
                12.0,
                r.x + 10.0,
                r.y + PICKER_HEADER + PICKER_ROW / 2.0,
                "No matching suggestions. Enter runs the command you typed.",
                self.pal.muted,
                r.w - 20.0,
            );
        }
        for (n, &index) in matches.iter().enumerate().skip(first).take(visible) {
            let cmd = &chat.commands.catalog[index];
            let row = Rect::new(
                r.x + 4.0,
                r.y + PICKER_HEADER + (n - first) as f32 * PICKER_ROW,
                r.w - 8.0,
                PICKER_ROW - 1.0,
            );
            let star = Rect::new(row.x, row.y, 27.0, row.h);
            let target = Target::Chat(Control::Suggestion(index));
            if n == selected || self.hover == Some(target) {
                p.rbox(row, 5.0, if n == selected { self.pal.on } else { self.pal.hover });
            }
            let pinned = self.pins.contains(&cmd.name);
            self.hit(p, star, if pinned { "★" } else { "☆" }, Control::PinCommand(index), pinned);
            let mut right = row.right() - 3.0;
            for (i, value) in commands::choices(&cmd.name).iter().enumerate().rev() {
                let w = (p.measure(Face::Semibold, 11.5, value) + 12.0).max(33.0);
                right -= w;
                self.hit(p, Rect::new(right, row.y + 2.0, w, row.h - 4.0), value, Control::Argument(index, i), false);
                right -= 4.0;
            }
            let name = format!("/{}", cmd.name);
            let x = star.right() + 5.0;
            let name_w = p.measure(Face::Semibold, 12.0, &name).min(((right - x) * 0.63).max(0.0));
            p.text(Face::Semibold, 12.0, x, row.cy(), &name, self.pal.text, name_w + 1.0);
            let desc = x + name_w + 11.0;
            p.text(Face::Ui, 11.5, desc, row.cy(), &cmd.description, self.pal.muted, (right - desc - 3.0).max(0.0));
            self.hits.push((Rect::new(star.right(), row.y, (right - star.right()).max(0.0), row.h), target));
        }
        p.restore(clip);
    }
}

/// The editor's wrapping width inside its rectangle (8 px of padding on each side, and the `!`
/// mark's room in shell mode).
pub(super) fn editor_text_width(e: Rect, shell: bool) -> f32 {
    (e.w - 8.0 - editor_left(shell)).max(0.0)
}

/// Where the draft's text starts in the editor: after the `!` mark in shell mode.
pub(super) fn editor_left(shell: bool) -> f32 {
    if shell { 8.0 + SHELL_MARK + 6.0 } else { 8.0 }
}

/// The `!` mark of shell mode, at the start of the first row.
const SHELL_MARK: f32 = 20.0;

fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.into() } else { s.chars().take(max - 1).chain(['…']).collect() }
}

fn tokens(n: u64) -> String {
    for (unit, suffix) in [
        (1_000_000_000_000_000_000, "E"),
        (1_000_000_000_000_000, "P"),
        (1_000_000_000_000, "T"),
        (1_000_000_000, "B"),
        (1_000_000, "M"),
        (1_000, "k"),
    ] {
        if n >= unit {
            let value = n / unit;
            return if value < 100 {
                format!("{value}.{}{suffix}", n % unit / (unit / 10))
            } else {
                format!("{value}{suffix}")
            };
        }
    }
    n.to_string()
}

fn compact_model(model: &str) -> String {
    let model = model.strip_prefix("Demo ").unwrap_or(model);
    if let Some(model) = model.strip_prefix("claude-") {
        for family in ["sonnet", "opus", "haiku", "fable"] {
            if model.split('-').any(|part| part == family) {
                let mut versions = model.split('-').filter(|s| s.len() == 1 && s.bytes().all(|b| b.is_ascii_digit()));
                let family = format!("{}{}", family[..1].to_ascii_uppercase(), &family[1..]);
                return match (versions.next(), versions.next()) {
                    (Some(major), Some(minor)) => format!("{family} {major}.{minor}"),
                    (Some(major), None) => format!("{family} {major}"),
                    _ => family,
                };
            }
        }
    }
    for family in ["Sonnet", "Opus", "Haiku", "Fable"] {
        if let Some(rest) = model.strip_prefix(family) {
            let version = rest.split_whitespace().next().filter(|s| {
                s.len() <= 5 && s.as_bytes()[0].is_ascii_digit() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            });
            return version.map_or_else(|| family.to_owned(), |v| format!("{family} {v}"));
        }
    }
    short(model, 12)
}

const MODEL_W: f32 = 104.0;
/// The room kept left of Send for the small Stop button.
const STOP_SLOT: f32 = 26.0;
/// The right-hand group on the toolbar's line: Attach, Terminal, the Stop slot and Send with
/// their gaps.
const TOOLBAR_RIGHT: f32 = 59.0 + 4.0 + 82.0 + 4.0 + STOP_SLOT + 4.0 + SEND + 1.0;
/// The Details chip and its gap, when the right group has it.
const DETAILS_W: f32 = 62.0;
/// The widest short Effort chip ("Effort medium ▾") and Context chip ("Context 999.9k"):
/// the layout keeps room for them, and a test measures them against these.
pub(super) const EFFORT_CHIP_MAX: f32 = 99.0;
pub(super) const CONTEXT_CHIP_MAX: f32 = 92.0;

/// The toolbar width the left chips need to share one line with the right group. Narrower, the
/// layout puts the groups on two lines rather than let a chip shrink below its label.
pub(super) fn toolbar_one_line(wide: bool, left: f32) -> f32 {
    TOOLBAR_RIGHT + if wide { DETAILS_W } else { 0.0 } + left
}

/// Whether a click on Send now queues the message: a turn runs and the text is no command (a
/// command is refused during a turn, see `submission`). The action is Send's either way.
fn queues(chat: &Chat) -> bool {
    chat.last_gate == Some(Gate::Running)
        && !chat.locked()
        && !chat.shell_mode
        && !chat.editor.text.trim_start().starts_with('/')
}

fn model_label(p: &mut Painter, model: &str) -> String {
    let label = format!("{} ▾", compact_model(model));
    if label.contains('…') || p.measure(Face::Semibold, PILL_FONT, &label) > MODEL_W - 10.0 {
        "Model ▾".into()
    } else {
        label
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::chat::{Layout, clipboard};
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::Gfx;

    #[test]
    fn a_key_that_turns_send_into_queue_or_back_is_drawn_whole() {
        // While a turn runs Send is the wider Queue pill unless the draft is a command: a `/`
        // typed first changes it, and the toolbar beside it moves (review of 2026-12-02).
        let mut chat = Chat { last_gate: Some(Gate::Running), ..Default::default() };
        let info = ChatInfo::default();
        chat.editor.insert("fix");
        let before = FieldBasis::of(&chat, &info);
        chat.editor.move_to(0, false);
        chat.editor.insert("/");
        assert_ne!(FieldBasis::of(&chat, &info), before, "Queue became Send");
        let command = FieldBasis::of(&chat, &info);
        chat.editor.insert("x");
        assert_eq!(FieldBasis::of(&chat, &info), command, "more of the command: the field alone");
    }

    #[test]
    fn the_clipboard_loss_choice_fits_and_is_not_the_send_gate_override() {
        let mut app = super::super::tests::demo();
        let pal = *app.pal();
        let tab = app.tabs.shown_mut().unwrap();
        super::super::tests::image_draft(tab, "");
        tab.pane.as_mut().unwrap().chat.fail_clipboard_backup = true;
        crate::state::AppState::chat_send(tab, std::time::Instant::now(), true);
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        assert_eq!(chat.notice(&ChatInfo::default()), Some(clipboard::UNSAVED));
        chat.layout = Layout::new(Rect::new(0.0, 0.0, 760.0, 480.0), true, false, None, true, true);
        let mut bitmap = Bitmap::new(1140, 720);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bitmap, &mut gfx, 1.5);
        // The frame measures the bar and lays the composer out again with its height.
        let area = Rect::new(0.0, 0.0, 760.0, 480.0);
        let measured = notice_height(&mut p, chat, &ChatInfo::default(), chat.layout.notice.w);
        chat.layout = Layout::measured(area, true, false, true, measured);
        let mut hits = Vec::new();
        Draw {
            pal: &pal,
            focused: true,
            wide: false,
            hover: None,
            hits: &mut hits,
            pins: &[],
            chips: &DEFAULT_CHIPS,
            own: &[],
            stop: None,
            welcome: false,
            agent: None,
            handover_override: None,
        }
        .notice(&mut p, chat, &ChatInfo::default());
        let [(rect, target)] = &hits[..] else { panic!("only the explicit clipboard choice should be shown") };
        assert_eq!(target, &Target::Chat(Control::SendWithoutClipboardBackup));
        assert!(chat.layout.notice.contains(rect.x, rect.cy()));
        assert!(rect.w >= p.measure(Face::Semibold, PILL_FONT, SEND_WITHOUT_BACKUP) + 8.0);
    }

    /// Every chip label fits its chip (the pill's debug assertion) and the chips stay apart and
    /// inside the toolbar: each effort level, set or a model's default, each permission mode and
    /// Context after a compaction, from the minimum window width up, at several display scales.
    #[test]
    fn toolbar_chips_fit_their_longest_labels_at_every_width_and_scale() {
        use crate::view::chat::commands::EFFORT;
        use crate::view::chat::effort::Start;
        let mut gfx = Gfx::new();
        let app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        let pal = app.pal();
        // (how the effort is known, the model): every level set, and the defaults with "(default)".
        let mut efforts: Vec<(Start, &str)> = EFFORT.iter().map(|&e| (Start::Set(e), "claude-sonnet-5-5")).collect();
        for model in ["claude-opus-5-5", "claude-opus-4-7", "claude-sonnet-4-6"] {
            efforts.push((Start::Default, model));
        }
        let modes = [
            None,
            Some("Default"),
            Some("Accept edits"),
            Some("Plan"),
            Some("Auto"),
            Some("Don't ask"),
            Some("Bypass"),
            Some("Manual"),
        ];
        let mut cases = Vec::new();
        for (start, model) in &efforts {
            cases.push((start.clone(), *model, Some("Don't ask")));
        }
        for mode in modes {
            cases.push((Start::Default, "claude-opus-4-7", mode));
        }
        {
            // The layout's reserve for the short labels holds what they measure.
            let mut bitmap = Bitmap::new(8, 8);
            let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
            for level in EFFORT.iter().chain(&["—"]) {
                let w = p.measure(Face::Semibold, PILL_FONT, &format!("Effort {level} ▾")) + 10.0;
                assert!(w <= EFFORT_CHIP_MAX, "Effort {level}: {w}");
            }
            for n in [0, 999, 99_999, 999_949, 9_999_999, 999_999_999_999] {
                let w = p.measure(Face::Semibold, PILL_FONT, &format!("Context {}", tokens(n))) + 10.0;
                assert!(w <= CONTEXT_CHIP_MAX, "Context {n}: {w}");
            }
        }
        // The Compact chip says what it runs, in its one width, at every scale.
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let mut bitmap = Bitmap::new(8, 8);
            let mut p = Painter::new(&mut bitmap, &mut gfx, scale);
            for (control, label) in [(Control::Handover, HANDOVER_LABEL), (Control::Compact, COMPACT_LABEL)] {
                let w = p.measure(Face::Semibold, PILL_FONT, label) + 8.0;
                assert!(w <= chip_width(control), "{label} at {scale}x: {w}");
            }
        }
        assert_eq!(chip_width(Control::Handover), chip_width(Control::Compact), "either choice lays out the same");
        // The chips as Settings gives them by default: the Compact chip is the handover.
        let chips = chips_of(&claude_switch_core::config::ChatPrefs::default());
        assert!(chips.contains(&Control::Handover));
        // Every 20 px, and around where the Details panel appears and the measure reaches its cap.
        let widths =
            (760..=1600).step_by(20).chain([480, 500, 520, 899, 900, 901, 1010, 1019, 1020, 1021, 1047, 1048, 1049]);
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for width in widths.clone() {
                let area = Rect::new(0.0, 0.0, width as f32, 480.0);
                let mut bitmap = Bitmap::new((width as f32 * scale) as u32, (480.0 * scale) as u32);
                let mut p = Painter::new(&mut bitmap, &mut gfx, scale);
                for panel in [false, true] {
                    let layout = Layout::new(area, panel, false, None, false, false);
                    for compacted in [false, true] {
                        let mut info = ChatInfo::default();
                        info.context = Some(987_654);
                        info.compacted = compacted;
                        info.compacted_size = Some(987_654);
                        for (start, model, mode) in &cases {
                            info.model = Some((*model).into());
                            let mut chat = Chat { layout, last_gate: Some(Gate::Ready), ..Default::default() };
                            chat.set_starting_effort(start.clone());
                            chat.mode_shown = *mode;
                            let mut hits = Vec::new();
                            let wide = area.w >= 900.0 || layout.side.w > 0.0;
                            Draw {
                                pal,
                                focused: true,
                                wide,
                                hover: None,
                                hits: &mut hits,
                                pins: &[],
                                chips: &chips,
                                own: &[],
                                stop: None,
                                welcome: false,
                                agent: None,
                                handover_override: None,
                            }
                            .toolbar(&mut p, &chat, &info, false);
                            let what = format!("{width} px at {scale}x, panel {panel}, {start:?} {model} {mode:?}");
                            for (i, (a, _)) in hits.iter().enumerate() {
                                assert!(a.x >= layout.toolbar.x && a.right() <= layout.toolbar.right() + 0.5, "{what}");
                                for (b, _) in hits.iter().skip(i + 1) {
                                    let apart =
                                        a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y;
                                    assert!(apart, "{what}: {a:?} overlaps {b:?}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Settings › Chat: the chips in the chosen order, hidden ones absent, own commands after them
    /// only where they fit whole, and fewer chips keep the row on one line at a narrower width.
    #[test]
    fn a_revealed_details_panel_does_not_push_toolbar_hits_out_of_view() {
        let size = super::super::readme_shots::Size { w: 500.0, h: 720.0, scale: 1.0 };
        let demo = crate::demo::Transcript::new_chat().unwrap();
        let (mut st, id) = super::super::readme_shots::chat_window(true, &demo);
        let chat = &mut super::super::readme_shots::tab(&mut st, id).pane.as_mut().unwrap().chat;
        chat.side_choice = Some(true);
        chat.side = super::super::Side::Shells;
        chat.side_reveal = true;
        let mut animator = mdshared_ui::anim::Animator::new();
        super::super::readme_shots::frame_at(&mut st, &mut animator, std::time::Instant::now(), size);
        let l = super::super::readme_shots::tab(&mut st, id).pane.as_ref().unwrap().chat.layout;
        assert!(l.side.w > 0.0);
        for control in [Control::Panel, Control::Drawer, Control::Attach] {
            let r = st.hits.iter().find(|(_, t)| *t == Target::Chat(control)).unwrap().0;
            assert!(r.x >= l.toolbar.x && r.right() <= l.toolbar.right(), "{control:?} {r:?} vs {:?}", l.toolbar);
        }
    }

    #[test]
    fn configured_chips_follow_their_order_and_own_commands_fit_or_stay_away() {
        let mut gfx = Gfx::new();
        let app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        let mut bitmap = Bitmap::new(1400, 480);
        let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
        let chips = [Control::Clear, Control::Model];
        let own = ["/review --strict".to_owned(), String::new(), format!("/{}", "x".repeat(90))];
        let area = Rect::new(0.0, 0.0, 1100.0, 480.0);
        let left = left_group(&chips);
        assert!(left < left_group(&DEFAULT_CHIPS));
        let layout = Layout::with_shells(area, true, false, None, false, 0.0, false, false, 1, left, None, false);
        assert!(!layout.stacked);
        let chat = Chat { layout, ..Default::default() };
        let mut hits = Vec::new();
        Draw {
            pal: app.pal(),
            focused: false,
            wide: true,
            hover: None,
            hits: &mut hits,
            pins: &[],
            chips: &chips,
            own: &own,
            stop: None,
            welcome: false,
            agent: None,
            handover_override: None,
        }
        .toolbar(&mut p, &chat, &ChatInfo::default(), false);
        let order: Vec<_> = hits.iter().map(|(_, t)| *t).collect();
        assert_eq!(
            order[..3],
            [Target::Chat(Control::Clear), Target::Chat(Control::Model), Target::Chat(Control::Own(0))],
            "{order:?}"
        );
        assert!(!order.contains(&Target::Chat(Control::Own(2))), "a name too long for a chip is left out");
        assert!(!order.contains(&Target::Chat(Control::Compact)));
        let own_chip = hits.iter().find(|(_, t)| *t == Target::Chat(Control::Own(0))).unwrap().0;
        let attach = hits.iter().find(|(_, t)| *t == Target::Chat(Control::Attach)).unwrap().0;
        assert!(own_chip.right() <= attach.x);
        // On a narrow toolbar an own command that does not fit is not drawn over the right group.
        let narrow = Layout::with_shells(
            Rect::new(0.0, 0.0, 760.0, 480.0),
            false,
            false,
            None,
            false,
            0.0,
            false,
            false,
            1,
            left_group(&DEFAULT_CHIPS),
            None,
            false,
        );
        let chat = Chat { layout: narrow, ..Default::default() };
        let mut hits = Vec::new();
        Draw {
            pal: app.pal(),
            focused: false,
            wide: false,
            hover: None,
            hits: &mut hits,
            pins: &[],
            chips: &DEFAULT_CHIPS,
            own: &own,
            stop: None,
            welcome: false,
            agent: None,
            handover_override: None,
        }
        .toolbar(&mut p, &chat, &ChatInfo::default(), false);
        for (r, t) in &hits {
            assert!(r.right() <= narrow.toolbar.right() + 0.5, "{t:?} leaves the toolbar");
        }
        let settings = claude_switch_core::config::ChatPrefs {
            chips: vec!["clear".into(), "from-a-newer-version".into(), "model".into()],
            ..Default::default()
        };
        assert_eq!(chips_of(&settings), chips);
    }

    /// While a turn runs, Stop is a small button in its own slot beside Send, with a draft or
    /// without: the round button stays Send, so a click on it after a send into the running turn
    /// never meets Stop. Dimmed, Stop takes no click. Either way the click is `Control::Stop`.
    #[test]
    fn stop_stays_in_its_own_slot_while_a_turn_runs_and_the_round_button_stays_send() {
        let mut gfx = Gfx::new();
        let app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        let mut bitmap = Bitmap::new(1100, 480);
        let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
        let layout = Layout::new(Rect::new(0.0, 0.0, 1100.0, 480.0), true, false, None, false, false);
        let (send, stop) = (Target::Chat(Control::Send), Target::Chat(Control::Stop(1, 2)));
        let mut hits_for = |draft: &str, turn: Option<bool>| {
            let mut chat = Chat { layout, last_gate: Some(Gate::Running), ..Default::default() };
            chat.stop_turn = Some(crate::view::working::Turn(1, 2));
            chat.editor.set(draft.into());
            let mut hits = Vec::new();
            Draw {
                pal: app.pal(),
                focused: true,
                wide: true,
                hover: None,
                hits: &mut hits,
                pins: &[],
                chips: &DEFAULT_CHIPS,
                own: &[],
                stop: turn,
                welcome: false,
                agent: None,
                handover_override: None,
            }
            .composer(&mut p, &mut chat, &ChatInfo::default(), None, None, false);
            let find = |t: Target| hits.iter().find_map(|(r, hit)| (*hit == t).then_some(*r));
            (find(send), find(stop))
        };
        let (idle_send, none) = hits_for("", None);
        let idle_send = idle_send.expect("Send when no turn runs");
        assert_eq!(none, None);
        // Nothing to send: the round button is still Send; Stop is the small one beside it.
        let (round, small) = hits_for("", Some(true));
        assert_eq!(round, Some(idle_send));
        let small = small.expect("Stop beside Send");
        assert!(
            small.right() <= idle_send.x && small.w < idle_send.w && layout.toolbar.contains(small.cx(), small.cy())
        );
        // A draft: the same places.
        assert_eq!(hits_for("next", Some(true)), (Some(idle_send), Some(small)));
        // Its checks fail: dimmed, and no click.
        assert_eq!(hits_for("", Some(false)), (Some(idle_send), None));
        assert_eq!(hits_for("next", Some(false)), (Some(idle_send), None));
    }

    #[test]
    fn send_reads_queue_only_while_a_send_would_queue() {
        let mut chat = Chat { last_gate: Some(Gate::Running), ..Default::default() };
        assert!(queues(&chat));
        chat.editor.set("/model".into());
        assert!(!queues(&chat), "a command is refused during a turn, not queued");
        chat.editor.set("next".into());
        chat.last_gate = Some(Gate::Ready);
        assert!(!queues(&chat));
        const { assert!(QUEUE_W > SEND) };
    }

    #[test]
    fn changing_session_values_does_not_move_toolbar_controls() {
        use crate::view::chat::effort::Start;
        let mut gfx = Gfx::new();
        let app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        let mut bitmap = Bitmap::new(1400, 480);
        let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
        for width in [760.0, 1400.0] {
            let layout = Layout::new(Rect::new(0.0, 0.0, width, 480.0), true, false, None, false, false);
            let mut positions = Vec::new();
            for (level, context) in [("low", 1), ("medium", 999_999), ("max", u64::MAX)] {
                let mut chat = Chat { layout, ..Default::default() };
                chat.set_starting_effort(Start::Set(level));
                let mut info = ChatInfo::default();
                info.context = Some(context);
                let mut hits = Vec::new();
                Draw {
                    pal: app.pal(),
                    focused: false,
                    wide: width >= 900.0,
                    hover: None,
                    hits: &mut hits,
                    pins: &[],
                    chips: &DEFAULT_CHIPS,
                    own: &[],
                    stop: None,
                    welcome: false,
                    agent: None,
                    handover_override: None,
                }
                .toolbar(&mut p, &chat, &info, false);
                positions.push(hits);
            }
            assert_eq!(positions[0], positions[1]);
            assert_eq!(positions[1], positions[2]);
        }
    }

    #[test]
    fn narrow_and_wide_composers_rasterize_inside_box_and_toolbar_hits_do_not_overlap() {
        let mut gfx = Gfx::new();
        let app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        let pal = app.pal();
        let mut info = ChatInfo::default();
        info.model = Some("Demo Sonnet 5.5 (default)".into());
        info.context = Some(12_321);
        for width in [760, 900, 987, 988, 999, 1100] {
            let area = Rect::new(0.0, 0.0, width as f32, 480.0);
            let layout = Layout::new(area, true, false, None, true, true);
            let mut chat =
                Chat { layout, last_gate: Some(Gate::Check), error: Some(submission::CHECK), ..Default::default() };
            chat.chips.push(Chip::Clipboard(clipboard::Picture::sample(161)));
            chat.chips.push(Chip::Clipboard(clipboard::Picture::sample(84)));
            chat.chips.push(Chip::Path("fixture.txt".into()));
            chat.editor.set("/model".into());
            chat.commands.open = true;
            let pins = ["model".into()];
            let mut hits = Vec::new();
            let mut bitmap = Bitmap::new(width, 480);
            let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
            // The frame measures the notice and lays the composer out again with its height;
            // the command list is planned on that layout.
            let measured = notice_height(&mut p, &chat, &info, chat.layout.notice.w);
            chat.layout = Layout::measured(area, true, false, true, measured);
            let layout = chat.layout;
            let suggestions = chat.suggestion_plan(&pins);
            let popup = suggestions.as_ref().unwrap();
            assert_eq!(popup.pointer_behind((popup.bounds.cx(), popup.bounds.cy())), (-1.0, -1.0));
            let above = (popup.bounds.cx(), popup.bounds.y - 1.0);
            assert_eq!(popup.pointer_behind(above), above);
            assert_eq!(model_label(&mut p, info.model.as_deref().unwrap()), "Sonnet 5.5 ▾");
            assert_eq!(model_label(&mut p, "claude-sonnet-5-5"), "Sonnet 5.5 ▾");
            // The banner's row over a new chat names the model with its effort and plan.
            assert_eq!(model_label(&mut p, "Opus 5.5 with medium effort · Claude Max"), "Opus 5.5 ▾");
            p.fill(area, pal.page);
            Draw {
                pal,
                focused: true,
                wide: width >= 900,
                hover: None,
                hits: &mut hits,
                pins: &pins,
                chips: &DEFAULT_CHIPS,
                own: &[],
                stop: None,
                welcome: false,
                agent: None,
                handover_override: None,
            }
            .composer(&mut p, &mut chat, &info, suggestions, None, false);
            let tool = hits.iter().filter(|(r, _)| layout.toolbar.contains(r.cx(), r.cy())).collect::<Vec<_>>();
            // The mode chip shows only where the row has room for it.
            let mode = tool.iter().filter(|(_, t)| *t == Target::Chat(Control::Mode)).count();
            assert_eq!(tool.len() - mode, if width >= 900 { 10 } else { 9 });
            for (i, (a, _)) in tool.iter().enumerate() {
                assert!(layout.box_frame.contains(a.x, a.y));
                for (b, _) in tool.iter().skip(i + 1).copied() {
                    assert!(a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y);
                }
            }
            assert!(hits.iter().any(|(r, t)| *t == Target::Chat(Control::Remove(0))
                && layout.attachments.contains(r.cx(), r.cy())));
            assert!(hits.iter().any(|(r, t)| *t == Target::Chat(Control::Remove(1))
                && layout.attachments.contains(r.cx(), r.cy())));
            assert!(hits.iter().any(|(_, t)| *t == Target::Chat(Control::Override)));
            assert_eq!(hits.iter().filter(|(_, t)| matches!(t, Target::Chat(Control::Argument(_, _)))).count(), 6);
            let pixel =
                ((layout.attachments.y + 21.0) as usize * width as usize + (layout.attachments.x + 36.0) as usize) * 4;
            assert_eq!(&bitmap.pixels[pixel..pixel + 4], &[0, 0, 161, 255]);
            assert_eq!(&bitmap.pixels[pixel + 71 * 4..pixel + 72 * 4], &[0, 0, 84, 255]);
            if width == 1100
                && let Some(root) = std::env::var_os("CS_COMPOSER_SHOTS")
            {
                bitmap.write_png(&std::path::Path::new(&root).join("chat-composer-dark.png")).unwrap();
            }
        }
    }

    #[test]
    fn overridden_context_chip_fits_all_point_kinds() {
        use claude_switch_core::compact::HardPoint;
        let mut gfx = Gfx::new();
        let app = crate::state::AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        let pal = app.pal();
        let chat = Chat {
            layout: Layout::new(Rect::new(0.0, 0.0, 960.0, 480.0), false, false, None, false, false),
            ..Default::default()
        };
        let mut bitmap = Bitmap::new(960, 480);
        let mut p = Painter::new(&mut bitmap, &mut gfx, 1.0);
        for point in [HardPoint::Tokens(400_000), HardPoint::Percent(40), HardPoint::Claude] {
            for (context, compacted) in [(None, false), (Some(180_000), false), (Some(999_949), true)] {
                let mut info = ChatInfo::default();
                info.context = context;
                info.compacted = compacted;
                info.compacted_size = compacted.then_some(12_000);
                let mut hits = Vec::new();
                Draw {
                    pal,
                    focused: true,
                    wide: true,
                    hover: None,
                    hits: &mut hits,
                    pins: &[],
                    chips: &DEFAULT_CHIPS,
                    own: &[],
                    stop: None,
                    welcome: false,
                    agent: None,
                    handover_override: Some(point),
                }
                .toolbar(&mut p, &chat, &info, false);
                assert!(hits.iter().any(|(_, t)| *t == Target::Chat(Control::Context)));
            }
        }
    }
}
