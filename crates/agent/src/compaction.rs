//! A compaction is a marker in the original history. Only the provider
//! sees the recent messages after that marker, with large results shortened.

mod running;
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageContent, MessageMetadata};
pub use running::{Policy, running_point, threshold};
pub(crate) use running::{Progress, Running};

/// What the model reads after the summary.
pub const CONTINUATION: &str = "Your context was compacted. Here is a summary of the conversation so \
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

pub(crate) fn with_history(summary: &str, end: usize, config: &crate::Config) -> String {
    use crate::tools::recall;
    let has = |names: &Vec<String>| names.iter().any(|name| name == recall::NAME);
    if end > 0 && config.tools_only.as_ref().is_none_or(has) && !has(&config.tools_without) {
        format!("{}\n\n{summary}", recall::hint(end))
    } else {
        summary.into()
    }
}

fn shorten(m: &mut Message) {
    use claude_switch_core::compact::excerpt;
    for block in &mut m.content {
        if let MessageContent::ToolResponse(response) = block
            && let Ok(result) = &mut response.tool_result
        {
            let limit = 12_000;
            if serde_json::to_vec(result).is_ok_and(|data| data.len() > limit) {
                let text = result
                    .content
                    .iter()
                    .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n");
                let shortened = if text.is_empty() {
                    "[Large non-text result omitted]".into()
                } else {
                    excerpt(&text, limit).into_owned()
                };
                result.content = vec![rmcp::model::ContentBlock::text(shortened)];
                result.structured_content = None;
            }
        }
    }
}

/// Walk backwards only as far as the budget. An assistant may request
/// several tools, whose results can arrive in separate user messages.
fn tail(before: &[Message], tokens: usize) -> Vec<Message> {
    let mut messages = before.iter().rev().filter(|m| m.is_user_visible() && m.error_kind().is_none());
    let batches = std::iter::from_fn(|| {
        let mut batch = Vec::new();
        let mut pending = std::collections::HashSet::new();
        let mut size = 0;
        loop {
            let m = messages.next()?;
            pending.extend(m.get_tool_response_ids());
            for id in m.get_tool_request_ids() {
                if !pending.remove(id) {
                    return None;
                }
            }
            let mut copy = m.agent_visible_content();
            if !copy.content.is_empty() {
                copy.metadata.agent_visible = true;
                shorten(&mut copy);
                size += serde_json::to_vec(&copy.content).ok()?.len();
                batch.push(copy);
            }
            if pending.is_empty() {
                batch.reverse();
                return Some((batch, size));
            }
        }
    });
    claude_switch_core::compact::recent(batches, tokens).into_iter().flatten().collect()
}

pub(crate) fn projected(c: &Conversation, window: Option<u64>) -> Option<Conversation> {
    let messages = c.messages();
    let at = messages.iter().rposition(Message::is_compaction_summary)?;
    let tokens = window.map_or(15_000, |n| (n / 5).min(15_000) as usize);
    let mut note = messages[at].clone();
    // A long single turn can make the writer's verbatim appendix larger
    // than the window even after it has summarized the work.
    for part in &mut note.content {
        if let MessageContent::Text(t) = part {
            t.text = claude_switch_core::compact::excerpt(&t.text, tokens.max(512) * 4).into_owned();
        }
    }
    let mut out = vec![note];
    out.extend(tail(&messages[..at], tokens));
    out.extend_from_slice(&messages[at + 1..]);
    Some(Conversation::new_unvalidated(out))
}
