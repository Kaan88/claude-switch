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
    /// A message sent while an effort was ahead. Released with the ordinary send's checks for
    /// the screen at that time, never with the Send now or Send anyway judged on an earlier one
    /// (review D3, 2026-12-03).
    Message,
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

    /// Every draft and command in the queue, as the user's unsent drafts (effort choices are no
    /// text): what the saved tab and a relaunch keep of the queue, each apart (`Draft::unsent`).
    pub(in crate::view::chat) fn unsent(&self) -> Vec<crate::view::chat::Draft> {
        let draft = |text: &str, chips: &[Chip], shell: bool| crate::view::chat::Draft {
            // A queued draft keeps its cards as text, where they stood.
            text: text.to_owned(),
            files: chips
                .iter()
                .filter_map(|chip| match chip {
                    Chip::Path(path) => Some(path.clone()),
                    _ => None,
                })
                .collect(),
            shell,
            unsent: Vec::new(),
        };
        self.items
            .iter()
            .filter_map(|(_, request)| match request {
                Request::Effort(_) => None,
                Request::Shortcut(line) => Some(draft(line, &[], false)),
                Request::Draft { text, chips, shell, .. } => Some(draft(text, chips, *shell)),
            })
            .filter(|d| !d.text.is_empty() || !d.files.is_empty() || d.shell)
            .collect()
    }

    /// Saved drafts waiting apart, back at the end of the queue as unsent drafts: each comes into
    /// the box once it is empty, never sent by itself.
    pub(in crate::view::chat) fn restore_unsent(&mut self, drafts: Vec<crate::view::chat::Draft>) {
        for draft in drafts {
            let chips = draft.files.into_iter().map(Chip::Path).collect();
            self.push(Request::Draft { text: draft.text, chips, shell: draft.shell, action: Action::Restore });
        }
    }

    pub(in crate::view::chat) fn take_unsent_from(&mut self, previous: &mut Self) {
        for (_, request) in previous.items.drain(..) {
            let (text, chips, shell) = match request {
                Request::Draft { text, chips, shell, .. } => (text, chips, shell),
                Request::Shortcut(line) => (line, Vec::new(), false),
                Request::Effort(_) => continue,
            };
            self.push(Request::Draft { text, chips, shell, action: Action::Restore });
        }
    }

    /// A queued draft holds a picture that lives in memory only (`Chat::holds_pictures`).
    pub(in crate::view::chat) fn holds_pictures(&self) -> bool {
        self.items.iter().any(|(_, request)| {
            matches!(request, Request::Draft { chips, .. }
                if chips.iter().any(|chip| matches!(chip, Chip::Clipboard(_) | Chip::Loading(_))))
        })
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
    /// Nothing will send from the outbox now (the effort failed, the queue was interrupted, the
    /// terminal layout took over): everything the user can edit comes back unsent, each apart.
    /// Drafts and commands picked from a menu or typed in the box stay separate unsent drafts in
    /// queue order, never joined into one text (a `/model opus` joined to a draft would be sent
    /// as one slash line, review D4, 2026-12-03). The first goes into the box now if the box is
    /// empty; the rest wait, each with its own attachments and shell mode, and come into the box
    /// one at a time as it empties, as a cancelled draft does. The box's own draft is not touched.
    /// Effort choices are not kept: the caller's notice says the queue did not go.
    pub(super) fn restore_outbox(&mut self) {
        let items = std::mem::take(&mut self.outbox.items);
        self.outbox.blocked_since = None;
        self.outbox.generation = None;
        for (id, request) in items {
            let (text, chips, shell) = match request {
                Request::Effort(_) => continue,
                Request::Shortcut(line) => (line, Vec::new(), false),
                Request::Draft { text, chips, shell, .. } => (text, chips, shell),
            };
            if text.is_empty() && chips.is_empty() && !shell {
                continue;
            }
            self.outbox.items.push_back((id, Request::Draft { text, chips, shell, action: Action::Restore }));
        }
        if self.outbox.items.is_empty() {
            return;
        }
        // A prompt history is previewing is not the user's draft: the one from before Up is.
        self.cancel_recall();
        if !self.has_draft()
            && !self.locked()
            && let Some((_, Request::Draft { text, chips, shell, .. })) = self.outbox.items.pop_front()
        {
            let end = text.len();
            self.editor.set(text);
            self.editor.move_to(end, false);
            self.chips = chips;
            self.shell_mode = shell;
        }
    }

    pub(super) fn enqueue_draft(&mut self) {
        let text = self.draft_text();
        self.enqueue_text(text, Action::Message);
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
        if from_editor && chat.pasted() {
            return chat.refused(super::PASTE_IN_COMMAND, None);
        }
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
    // An unsent draft waits for the effort ahead of it (it would hold back the messages behind it
    // in the box meanwhile) and for a page history is loading (that page would preview over it).
    if chat.locked()
        || chat.has_draft()
        || restoring && (chat.effort_step.is_some() || chat.recall.waiting())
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
                // The checks for the screen now, as for any draft (D3).
                Action::Message => queue_send(tab, now, Intent::Draft, None),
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
