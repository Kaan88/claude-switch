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

use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use ring::digest::{SHA256, digest};

/// Whose request it is.
#[derive(Clone, Copy)]
pub(crate) enum Asker<'a> {
    /// A conversation, on this connection (the name of its provider) and model. Without a model, the
    /// calls of every model on the connection are its own.
    Conversation { provider: &'a str, model: Option<&'a str> },
    /// A request beside the conversation, such as a side question. It is no part of it, so the calls
    /// of the last round are not its own. The rounds before are over, and keep the names the
    /// conversation's cache begins with.
    Aside,
}

/// Nine letters and digits: what the strictest service takes in an id (Mistral takes nothing else).
fn renamed(id: &str) -> String {
    const LETTERS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let hash = digest(&SHA256, id.as_bytes());
    let mut n = hash.as_ref()[..8].iter().fold(0u64, |n, byte| n << 8 | u64::from(*byte));
    let mut name = String::with_capacity(9);
    for _ in 0..9 {
        name.push(char::from(LETTERS[(n % 62) as usize]));
        n /= 62;
    }
    name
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
        Asker::Aside => false,
        Asker::Conversation { provider, model } => {
            let other = |made: &str| model.is_some_and(|model| made != model);
            m.metadata.inference.as_ref().is_some_and(|i| i.provider != provider || other(&i.requested_model))
        }
    };
    let mut others: HashSet<&str> = messages.iter().filter(|m| foreign(m)).flat_map(calls).collect();
    let aside = matches!(asker, Asker::Aside);
    let round = |m: &Message| (aside || crate::history::inherited(m)) && calls(m).next().is_some();
    if let Some(last) = messages.iter().rposition(round) {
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
