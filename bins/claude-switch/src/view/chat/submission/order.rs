//! Work that hasn't reached Claude Code. A send already held in the box or parked by the gate
//! goes first. Once an effort is waiting, subsequent user submissions join it here in order.
use std::collections::VecDeque;
use std::time::Instant;

use super::{AppState, Chat, Chip, Intent, Tab, effort_step, queue_send};

enum Request {
    Effort(usize),
    Shortcut(String),
    Draft { text: String, chips: Vec<Chip>, shell: bool, action: Action },
}

enum Action {
    Message(Intent),
    Command,
    /// Return an interrupted submission to the empty box without sending it.
    Restore,
}

#[derive(Default)]
pub(in crate::view::chat) struct Outbox {
    items: VecDeque<(u64, Request)>,
    next_id: u64,
    /// Only time at the head with nothing ahead and an unreadable prompt counts.
    blocked_since: Option<Instant>,
    generation: Option<u64>,
}

impl Outbox {
    fn push(&mut self, request: Request) {
        self.insert(self.items.len(), request);
    }

    fn insert(&mut self, at: usize, request: Request) {
        self.next_id += 1;
        self.items.insert(at, (self.next_id, request));
    }

    pub(in crate::view::chat) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn has_pending_send(&self) -> bool {
        self.items.iter().any(|(_, request)| !matches!(request, Request::Draft { action: Action::Restore, .. }))
    }

    pub(in crate::view::chat) fn cancel(&mut self, id: u64) {
        let Some(index) = self.items.iter().position(|(key, _)| *key == id) else { return };
        if let Request::Draft { action, .. } = &mut self.items[index].1 {
            *action = Action::Restore;
        } else {
            self.items.remove(index);
        }
        if index == 0 {
            self.blocked_since = None;
        }
    }

    pub(in crate::view::chat) fn bubbles(&self) -> Vec<(u64, String, bool)> {
        self.items
            .iter()
            .map(|(id, request)| {
                let label = match request {
                    Request::Effort(i) => format!("Effort: {} (this session)", crate::view::chat::commands::EFFORT[*i]),
                    Request::Draft { text, action, .. } => {
                        let what = if matches!(action, Action::Restore) { "Unsent draft" } else { "Draft" };
                        format!(
                            "{what}: {}",
                            text.lines().next().unwrap_or("attachment").chars().take(60).collect::<String>()
                        )
                    }
                    Request::Shortcut(line) => line.chars().take(60).collect(),
                };
                (*id, label, !matches!(request, Request::Draft { action: Action::Restore, .. }))
            })
            .collect()
    }

    /// True if this is the first send. Cancelled drafts can return to the box after it.
    pub(super) fn effort(&mut self, level: usize, generation: Option<u64>) -> bool {
        if self.has_pending_send() {
            self.push(Request::Effort(level));
            return false;
        }
        self.generation = generation;
        self.insert(0, Request::Effort(level));
        true
    }
}

impl Chat {
    /// Nothing will tick the outbox in the terminal layout. Return everything the user can
    /// edit now, including cancelled drafts and commands picked from a menu.
    pub(super) fn restore_outbox(&mut self) {
        let mut parts = Vec::new();
        let mut attachments = Vec::new();
        for (_, request) in self.outbox.items.drain(..) {
            match request {
                Request::Effort(_) => {}
                Request::Shortcut(line) => parts.push((line, false)),
                Request::Draft { text, chips, shell, .. } => {
                    parts.push((text, shell));
                    attachments.extend(chips);
                }
            }
        }
        self.outbox.blocked_since = None;
        self.outbox.generation = None;
        if parts.is_empty() {
            return;
        }
        self.cancel_recall();
        if self.has_draft() {
            parts.push((self.editor.text.clone(), self.shell_mode));
        }
        self.shell_mode = matches!(parts.as_slice(), [(_, true)]);
        let mut restored = String::new();
        for (text, shell) in parts {
            if text.is_empty() && !shell {
                continue;
            }
            if !restored.is_empty() {
                restored.push_str("\n\n");
            }
            if shell && !self.shell_mode {
                restored.push('!');
            }
            restored.push_str(&text);
        }
        let end = restored.len();
        self.editor.set(restored);
        self.editor.move_to(end, false);
        attachments.append(&mut self.chips);
        self.chips = attachments;
    }

    pub(super) fn enqueue_draft(&mut self, intent: Intent) {
        let text = std::mem::take(&mut self.editor.text);
        self.enqueue_text(text, Action::Message(intent));
    }

    fn enqueue_text(&mut self, text: String, action: Action) {
        let request = Request::Draft { text, chips: std::mem::take(&mut self.chips), shell: self.shell_mode, action };
        self.submitted();
        self.outbox.push(request);
    }

    pub(in crate::view::chat) fn submission_pending(&self) -> bool {
        self.locked() || self.command_in_flight() || self.outbox.has_pending_send()
    }
}

impl AppState {
    /// Only user commands enter the queue. A handover or rename keeps its own checks and timing.
    pub(in crate::view::chat) fn submit_user_slash(tab: &mut Tab, now: Instant, line: &str, from_editor: bool) {
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        if tab.stream.is_none()
            && (chat.outbox.has_pending_send() || chat.effort_step.is_some())
            && (!from_editor || !chat.editor_locked())
        {
            if from_editor {
                chat.enqueue_text(line.into(), Action::Command);
            } else {
                chat.outbox.push(Request::Shortcut(line.into()));
            }
        } else {
            Self::submit_slash(tab, now, line, from_editor);
        }
    }
}

pub(super) fn advance(tab: &mut Tab, now: Instant, may_write: bool) -> bool {
    let pane = tab.pane.as_mut().unwrap();
    let chat = &mut pane.chat;
    let Some((_, request)) = chat.outbox.items.front() else { return false };
    let restoring = matches!(request, Request::Draft { action: Action::Restore, .. });
    if !restoring
        && (tab.term.ended.is_some()
            || chat.identity_unverified
            || pane.model.error.is_some()
            || chat.outbox.generation.is_some_and(|generation| generation != pane.model.chat.generation))
    {
        chat.restore_outbox();
        chat.refused("The session changed or ended. The terminal queue was cancelled.", None);
        return true;
    }
    if !chat.awaiting_transcript {
        chat.outbox.generation.get_or_insert(pane.model.chat.generation);
    }
    if chat.locked()
        || chat.has_draft()
        || !restoring && (!may_write || chat.command_in_flight() || chat.cli_report.tracking)
    {
        chat.outbox.blocked_since = None;
        return false;
    }
    if matches!(request, Request::Effort(_) | Request::Shortcut(_) | Request::Draft { action: Action::Command, .. }) {
        let typed = chat.typed_at.max(chat.last_terminal_input);
        if chat.last_gate == Some(crate::view::chat::Gate::Running)
            || !chat.queued.is_empty()
            || matches!(request, Request::Effort(_))
                && typed.is_some_and(|at| now.saturating_duration_since(at) < crate::view::chat::goal::TYPING_HOLD)
        {
            chat.outbox.blocked_since = None;
            return false;
        }
        if let Some(why) = super::blocked(tab, now, Intent::Slash) {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            let since = chat.outbox.blocked_since.get_or_insert(now);
            if now.saturating_duration_since(*since) < effort_step::QUEUE_WAIT {
                return false;
            }
            chat.restore_outbox();
            chat.refused(why, None);
            return true;
        }
    }
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let (_, request) = chat.outbox.items.pop_front().unwrap();
    chat.outbox.blocked_since = None;
    match request {
        Request::Effort(level) => effort_step::start(tab, now, level),
        Request::Draft { text, chips, shell, action } => {
            chat.editor.set(text);
            chat.chips = chips;
            chat.shell_mode = shell;
            match action {
                Action::Message(intent) => queue_send(tab, now, intent, None),
                Action::Command => {
                    let line = chat.editor.text.clone();
                    AppState::submit_slash(tab, now, &line, true);
                }
                Action::Restore => {
                    let end = chat.editor.text.len();
                    chat.editor.move_to(end, false);
                }
            }
        }
        Request::Shortcut(line) => AppState::submit_slash(tab, now, &line, false),
    }
    true
}
