//! Compaction of a native session (roadmap M5 L1, decision E2): the conversation goes on in the
//! same session from a summary that Switch's handover writer made. Every earlier message stays in
//! the history and on screen, but the model no longer reads it: it reads the summary, then a short
//! note that the context was compacted. Undo still sees the earlier messages, so a prompt from
//! before the compaction can be taken back.

mod running;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageMetadata};
pub(crate) use running::Running;
pub use running::{Policy, running_point, threshold};

/// What the model reads after the summary.
pub const CONTINUATION: &str = "Your context was compacted. The previous message is a summary of the conversation so \
     far. Do not mention that you read a summary or that the conversation was compacted. Continue from it naturally.";

/// The conversation after compaction: `messages`, hidden from the model, then `summary` and
/// [`CONTINUATION`], which only the model reads.
pub fn compacted(messages: &[Message], summary: &str) -> Conversation {
    let mut out: Vec<Message> =
        messages.iter().map(|m| m.clone().with_metadata(m.metadata.clone().with_agent_invisible())).collect();
    let at = messages.iter().map(|m| m.created).max().unwrap_or(0);
    let mut note =
        Message::user().with_text(summary).with_metadata(MessageMetadata::agent_only().with_compaction_summary());
    // Ordered after everything before it, even when the clock moved back.
    note.created = note.created.max(at);
    let mut go_on = Message::assistant().with_text(CONTINUATION).with_metadata(MessageMetadata::agent_only());
    go_on.created = go_on.created.max(note.created);
    out.push(note);
    out.push(go_on);
    Conversation::new_unvalidated(out)
}
