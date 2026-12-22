//! The names a request gives the tool calls of its history.
//!
//! The gateway knows a call by its id. Its run waits for the result under the conversation, the
//! route and the kind of model that made the call, for up to half an hour, also after Stop. While it
//! waits, a request of anything else that holds the call's result is refused (409
//! `tool_results_scope_mismatch`), or ends the run. So a call that is only history for a request goes
//! out under another name, the call and its result alike: nothing of the history is lost, and no run
//! is claimed. The name is made of the id, so the history stays the same from request to request.
//! What is stored keeps the id the model gave.

use std::borrow::Cow;
use std::collections::HashSet;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use ring::digest::{SHA256, digest};

/// Whose request it is.
#[derive(Clone, Copy)]
pub(crate) enum Asker<'a> {
    /// A conversation, on this connection (the name of its provider) and model.
    Conversation { provider: &'a str, model: &'a str },
    /// A request beside the conversation, such as a side question: no call is its own.
    Aside,
}

/// 32 characters of what every service takes in an id.
fn renamed(id: &str) -> String {
    format!("earlier_{}", &URL_SAFE_NO_PAD.encode(digest(&SHA256, id.as_bytes()))[..24])
}

fn calls(message: &Message) -> impl Iterator<Item = &str> {
    message.content.iter().filter_map(|c| match c {
        MessageContent::ToolRequest(call) => Some(call.id.as_str()),
        _ => None,
    })
}

/// `messages` with the calls that are not `asker`'s own under other names. Of a fork's history only
/// the last round before the fork can still be waited for in the source: what is before it keeps its
/// names, and so the start of the request its cache.
pub(crate) fn detached<'a>(messages: &'a [Message], asker: Asker) -> Cow<'a, [Message]> {
    let foreign = |m: &Message| match asker {
        Asker::Aside => true,
        Asker::Conversation { provider, model } => {
            m.metadata.inference.as_ref().is_some_and(|i| i.provider != provider || i.requested_model != model)
        }
    };
    let mut others: HashSet<&str> = messages.iter().filter(|m| foreign(m)).flat_map(calls).collect();
    let forked = |m: &Message| crate::history::inherited(m) && calls(m).next().is_some();
    if let Some(last) = messages.iter().rposition(forked) {
        // One answer can be stored in several pieces, one after the other.
        let answer = messages[..=last].iter().rev().take_while(|m| m.role == rmcp::model::Role::Assistant);
        others.extend(answer.flat_map(calls));
    }
    if others.is_empty() {
        return Cow::Borrowed(messages);
    }
    let others: HashSet<String> = others.into_iter().map(str::to_owned).collect();
    let mut messages = messages.to_vec();
    for content in messages.iter_mut().flat_map(|m| m.content.iter_mut()) {
        let id = match content {
            MessageContent::ToolRequest(call) => &mut call.id,
            MessageContent::ToolResponse(result) => &mut result.id,
            _ => continue,
        };
        if others.contains(id.as_str()) {
            *id = renamed(id);
        }
    }
    Cow::Owned(messages)
}
