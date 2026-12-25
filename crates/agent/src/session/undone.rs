//! What an undo gives back to the message box: the words the user wrote in the undone prompt, with
//! its pasted cards and pictures, as the history keeps them. What the program wrote (a goal's
//! prompt, a handover's summary, another tab's message, a plan's decision) is nobody's draft.

use std::ops::Range;

use oi_kit_provider_types::conversation::message::Message;
use serde_json::{Value, json};

use super::Session;
use crate::shown::ShownKind;

const NOTE: &str = "message-box";

/// What the message box knows of a prompt beside its text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Typed {
    /// Byte ranges that came from pasted-text cards: of `command` when there is one, else of the
    /// prompt's text.
    pub pastes: Vec<Range<usize>>,
    /// The line the user typed for a custom command, whose own text is the prompt.
    pub command: Option<String>,
}

impl From<Vec<Range<usize>>> for Typed {
    fn from(pastes: Vec<Range<usize>>) -> Typed {
        Typed { pastes, command: None }
    }
}

/// An undone prompt as the user wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndonePrompt {
    pub text: String,
    pub pastes: Vec<Range<usize>>,
    /// Each its media type and base64 data.
    pub pictures: Vec<(String, String)>,
    /// A key stood in it: the history keeps only a mark in its place.
    pub masked: bool,
}

/// Whether the window's message box gave the message its id (`msg_` and 24 hex digits). The
/// program's own messages have other ids, but for a handover's.
fn from_the_box(id: &str) -> bool {
    id.strip_prefix("msg_").is_some_and(|id| id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Notes on `message` what [`Session::undone_prompt`] needs of how it was sent.
pub(super) fn note(message: &mut Message, own: bool, typed: &Typed) {
    if !own && message.id.as_deref().is_some_and(from_the_box) {
        message.metadata.set_operation_note(NOTE, "handover", json!(true));
    }
    if let Some(line) = &typed.command {
        let pastes: Vec<_> = typed.pastes.iter().map(|r| [r.start, r.end]).collect();
        message.metadata.set_operation_note(NOTE, "command", json!({"line": line, "pastes": pastes}));
    }
}

fn command(message: &Message) -> Option<Typed> {
    let note = message.metadata.operation_note(NOTE, "command")?;
    let pastes: Vec<[usize; 2]> = serde_json::from_value(note["pastes"].clone()).unwrap_or_default();
    let line = note["line"].as_str()?.to_owned();
    Some(Typed { pastes: pastes.into_iter().map(|[a, b]| a..b).collect(), command: Some(line) })
}

/// Whether the user wrote it. `first`: no prompt comes before it.
fn users(message: &Message, first: bool) -> bool {
    let id = message.id.as_deref().unwrap_or_default();
    if message.metadata.operation_note(NOTE, "handover").and_then(Value::as_bool) == Some(true)
        || id.starts_with("plan-")
    {
        return false;
    }
    // Versions before the marks left the box's id, which a handover's first message has too.
    crate::news::own(message) || super::command::command_prompt(message) || (from_the_box(id) && !first)
}

impl Session {
    /// The prompt `message_id` as the user wrote it, a staged undo's too. `None`: the user did not
    /// write it, or it is not in the conversation.
    pub fn undone_prompt(&self, message_id: &str) -> Option<UndonePrompt> {
        let conversation = self.conversation();
        let mut prompts = self.masked_shown(&conversation, true);
        prompts.retain(|s| matches!(s.kind, ShownKind::Prompt(_)));
        let at = prompts.iter().position(|s| s.message_id.as_deref() == Some(message_id))?;
        let row = prompts.swap_remove(at);
        let message = &conversation.messages()[row.message];
        if !users(message, at == 0) {
            return None;
        }
        let ShownKind::Prompt(mut text) = row.kind else { return None };
        let mut pastes = row.pastes;
        if let Some(typed) = command(message) {
            let line = typed.command.unwrap_or_default();
            text = self.mask_text(&line);
            pastes = if text == line { typed.pastes } else { Vec::new() };
        }
        let masked = text.contains(crate::redact::GONE);
        Some(UndonePrompt { text, pastes, pictures: row.pictures, masked })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_from_before_the_marks_counts_by_its_id() {
        let message = |id: &str| {
            let mut message = Message::user().with_text("Text");
            message.id = Some(id.to_owned());
            message
        };
        let boxed = "msg_0123456789abcdef01234567";
        assert!(users(&message(boxed), false));
        // It may be a handover's summary.
        assert!(!users(&message(boxed), true));
        for id in ["msg_6c0f7a3e-21d4-4a57-9f0e-0c5d5b1f2a3b", "tab-message-1", "plan-accept-1", ""] {
            assert!(!users(&message(id), false), "{id}");
        }
        let mut handover = message(boxed);
        note(&mut handover, false, &Typed::default());
        assert!(!users(&handover, false));
        let mut own = message("msg_1");
        own.metadata.set_operation_note("background", "own", json!(true));
        assert!(users(&own, true));
        own.id = Some("plan-reject-1".into());
        assert!(!users(&own, true), "a plan's decision is worded by the program");
    }
}
