//! Stop before inference when the shared call budget is spent (after oi-kit's max_turns, Apache-2.0).

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::max_turns::MAX_TURNS_MESSAGE;
use oi_kit_agent::operation::{Emitter, Operation, OperationResult, ends_turn, not_applicable, yielded, yielded_with};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageErrorKind};
use rmcp::model::Role;

/// What a conversation records where the limit ended a turn.
pub fn is_limit(text: &str) -> bool {
    text == MAX_TURNS_MESSAGE
}

pub(crate) struct Budget {
    pub calls: std::sync::Arc<crate::session::Calls>,
}

#[async_trait]
impl<S, E> Operation<S, E> for Budget
where
    S: Send + Sync + 'static,
    E: From<Message> + Send + 'static,
{
    fn name(&self) -> &'static str {
        "budget"
    }

    async fn run(&self, _session: &S, conversation: &Conversation, emit: &Emitter) -> Result<OperationResult<E>> {
        let messages = conversation.messages();
        if messages.last().and_then(Message::error_kind) == Some(MessageErrorKind::ResourceExhausted) {
            return yielded();
        }
        // The last message that starts a turn: the user's, or a notice of background work.
        let start = messages.iter().rposition(|m| {
            m.role == Role::User && !m.is_tool_response() && m.is_user_visible() && !crate::news::steered(m)
        });
        let Some(start) = start else { return not_applicable() };
        if ends_turn(&messages[start..]) || !self.calls.exhausted() {
            return not_applicable();
        }
        let message = Message::assistant().with_error(MessageErrorKind::ResourceExhausted, MAX_TURNS_MESSAGE);
        let message = emit.message(message);
        yielded_with([message.into()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice() -> Message {
        let mut m = Message::user().with_text("a notice");
        m.metadata.set_operation_note("background", "ids", serde_json::json!(["bash_1"]));
        m
    }

    /// What a turn may still do, as [`Budget::run`] decides it from a conversation.
    fn stops(used: u32, max: u32, messages: &[Message]) -> bool {
        let runtime = crate::runtime::get();
        runtime.block_on(async {
            let calls = crate::session::Calls::new(max, None, None);
            for _ in 0..used {
                calls.calling(crate::session::Caller::Parent).unwrap();
            }
            let budget = Budget { calls };
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let emitter = Emitter::new(tx, tokio_util::sync::CancellationToken::new());
            let result: OperationResult<Message> =
                budget.run(&(), &Conversation::new_unvalidated(messages.to_vec()), &emitter).await.unwrap();
            !matches!(result, OperationResult::NotApplicable)
        })
    }

    fn call(id: &str) -> Message {
        Message::assistant().with_tool_request(id, Ok(rmcp::model::CallToolRequestParams::new("Read")))
    }

    fn result(id: &str) -> Message {
        Message::user().with_tool_response(id, Ok(rmcp::model::CallToolResult::success(vec![])))
    }

    /// The tab's own count decides, also in a turn that a notice started.
    #[test]
    fn only_the_shared_count_ends_a_turn() {
        let mut m = vec![Message::user().with_text("build"), call("a"), result("a")];
        assert!(stops(2, 2, &m));
        assert!(!stops(2, 3, &m));
        m.push(Message::assistant().with_text("It runs."));
        m.push(notice());
        for i in 0..60 {
            m.extend([call(&format!("w{i}")), result(&format!("w{i}"))]);
        }
        assert!(!stops(62, 1000, &m), "a wake has no smaller limit of its own");
        assert!(stops(1000, 1000, &m));
        // A finished turn is left alone.
        m.push(Message::assistant().with_text("Done."));
        assert!(!stops(1000, 1000, &m));
    }
}
