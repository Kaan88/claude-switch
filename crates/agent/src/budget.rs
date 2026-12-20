//! The model-call budget of a turn (after oi-kit's `max_turns`, Apache-2.0): after
//! `Config::max_turns` model answers since the last message the user wrote, the turn stops and
//! asks. A notice of background work is the program's, not the user's, so it does not start the
//! count over, also when it comes between two steps; a turn that only a notice starts (the
//! session woke) has a budget of its own, `Config::wake_turns`, inside the same count.

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::max_turns::MAX_TURNS_MESSAGE;
use oi_kit_agent::operation::{
    Emitter, Operation, OperationResult, assistant_turn_count, ends_turn, not_applicable, yielded, yielded_with,
};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{Message, MessageErrorKind};
use rmcp::model::Role;

pub(crate) struct Budget {
    pub max_turns: u32,
    pub wake_turns: u32,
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
        let kickoff = |notices: bool| {
            messages.iter().rposition(|m| {
                m.role == Role::User
                    && !m.is_tool_response()
                    && m.is_user_visible()
                    && !crate::news::steered(m)
                    && (notices || !crate::news::is_news(m))
            })
        };
        let Some(start) = kickoff(true) else { return not_applicable() };
        let turn = &messages[start..];
        if ends_turn(turn) || self.max_turns == 0 {
            return not_applicable();
        }
        let woke = crate::news::is_news(&messages[start]);
        let since_user = kickoff(false).unwrap_or(start);
        // A wake starts after a turn that ended with an answer of the model's own (nothing starts
        // by itself after a stopped or failed one); notices that come into the wake do not start
        // its count over, as the user's message would.
        let since_wake = if woke {
            (since_user + 1..start).rev().find(|&i| ends_turn(&messages[i..i + 1])).map(|i| i + 1)
        } else {
            None
        };
        let over = assistant_turn_count(&messages[since_user..]) >= self.max_turns
            || since_wake
                .is_some_and(|at| assistant_turn_count(&messages[at..]) >= self.wake_turns.min(self.max_turns));
        if !over {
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
    fn stops(max: u32, wake: u32, messages: &[Message]) -> bool {
        let runtime = crate::runtime::get();
        runtime.block_on(async {
            let budget = Budget { max_turns: max, wake_turns: wake };
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let emitter = Emitter::new(tx, tokio_util::sync::CancellationToken::new());
            !matches!(
                <Budget as Operation<(), Message>>::run(
                    &budget,
                    &(),
                    &Conversation::new_unvalidated(messages.to_vec()),
                    &emitter,
                )
                .await
                .unwrap(),
                OperationResult::NotApplicable
            )
        })
    }

    fn call(id: &str) -> Message {
        Message::assistant().with_tool_request(id, Ok(rmcp::model::CallToolRequestParams::new("Read")))
    }

    fn result(id: &str) -> Message {
        Message::user().with_tool_response(id, Ok(rmcp::model::CallToolResult::success(vec![])))
    }

    /// A notice between two steps does not start the count over; the user's words do.
    #[test]
    fn a_notice_does_not_start_the_budget_over() {
        let mut m = vec![Message::user().with_text("build"), call("a"), result("a"), call("b"), result("b"), notice()];
        assert!(stops(2, 40, &m), "two answers since the user wrote");
        assert!(!stops(3, 40, &m));
        assert!(!stops(6, 1, &m), "a notice inside a user turn is not a wake");
        m.last_mut().unwrap().metadata.set_operation_note("background", "steered", serde_json::json!(true));
        m.push(call("c"));
        m.push(result("c"));
        assert!(!stops(6, 1, &m), "a step after a steered notice keeps the user budget");
        assert!(stops(3, 40, &m), "a third answer since the user wrote");
        m.push(Message::user().with_text("and now?"));
        m.push(call("d"));
        m.push(result("d"));
        assert!(!stops(3, 40, &m), "the user's message starts the count over");
    }

    /// A turn a notice starts has a budget of its own, inside the count since the user wrote.
    #[test]
    fn a_wake_has_a_budget_of_its_own() {
        let mut m = vec![Message::user().with_text("build"), call("a"), result("a"), call("b"), result("b")];
        m.push(Message::assistant().with_text("They run."));
        m.push(notice());
        assert!(!stops(4, 2, &m), "nothing answered yet in the wake");
        m.extend([call("c"), result("c")]);
        // Another ending comes into the wake: it does not start the wake's count over either.
        m.push(notice());
        m.extend([call("d"), result("d")]);
        assert!(stops(4, 2, &m), "the wake's own limit is reached");
        assert!(!stops(6, 5, &m), "not the user's");
        m.extend([call("e"), result("e"), call("f"), result("f")]);
        assert!(stops(6, 5, &m), "six answers since the user wrote, whatever turn made them");
        // A finished turn is left alone.
        m.push(Message::assistant().with_text("Done."));
        assert!(!stops(4, 2, &m));
    }
}
