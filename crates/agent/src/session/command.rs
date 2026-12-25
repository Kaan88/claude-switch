//! A command typed in the native composer is one explicit Bash call. Keep it on the same
//! approval and execution path as a model request, including across a permission pause.
use super::{ActionError, Arc, Budget, Caller, End, Event, Inner, Message, Session, Turn, event, panics};
use crate::store::{Effect, Loaded};
use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::operation::{Emitter, Operation, OperationResult, messages_since_kickoff, not_applicable, yielded};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

pub(super) fn command_prompt(message: &Message) -> bool {
    message.metadata.operation_note("native", "local_bash").and_then(|v| v.as_bool()) == Some(true)
}

pub(crate) fn command_turn(conversation: &Conversation) -> bool {
    messages_since_kickoff(conversation).ok().and_then(|messages| messages.first()).is_some_and(command_prompt)
}

/// The saved note only prevents inference. A command is never reconstructed from chat history.
pub(super) struct Finish;

#[async_trait]
impl Operation<Loaded, Effect> for Finish {
    fn name(&self) -> &'static str {
        "finish_box_command"
    }

    async fn run(&self, _: &Loaded, conversation: &Conversation, _: &Emitter) -> Result<OperationResult<Effect>> {
        if command_turn(conversation) { yielded() } else { not_applicable() }
    }
}

impl Session {
    /// Only the native composer's explicit Send invokes this. Other clients, messages,
    /// generated prompts and handovers are never parsed for an initial exclamation mark.
    pub fn try_box_command(&self, id: String, text: String) -> Result<bool, ActionError> {
        if text.strip_prefix('!').is_none_or(|cmd| cmd.trim().is_empty()) {
            return Err(ActionError::Changed("Type a command after !."));
        }
        if self.rules().read().unwrap().plan {
            return Err(ActionError::Changed("Commands cannot run in Plan mode."));
        }
        if self.inner.caller != Caller::Parent || !self.inner.tools.names().iter().any(|n| n == "Bash") {
            return Err(ActionError::Changed("Shell commands are unavailable here."));
        }
        let (mut state, _) = self.action_state()?;
        if self.has_submission(&id) {
            return Ok(false);
        }
        if state.running
            || state.closed
            || state.suspended()
            || state.handing_over
            || state.writes_summary()
            || !state.asking.is_empty()
            || !state.queue.is_empty()
            || state.pending_goals > 0
            || self.staged().is_some()
        {
            return Err(ActionError::Changed("Wait for the chat to be idle before running a command."));
        }
        let cancel = state.start();
        drop(state);
        let inner = self.inner.clone();
        crate::runtime::get().spawn(async move {
            // Preparing a command can load a saved key for the first time. Only construct
            // the returned message after preparation has updated the session's masks.
            let lost = || event::Unsent { id: id.clone(), text: inner.redactor().text(&text).into_owned() };
            match panics::caught_now(|| inner.prepare_command(&id, &text)) {
                Ok(Ok(())) => inner.run(cancel).await,
                Ok(Err(message)) => {
                    let lost = (!inner.store.has_submission(&id)).then(lost);
                    let message = inner.redactor().text(&message).into_owned();
                    inner.finish(End::Failed { kind: event::Failure::Other, message }, lost);
                }
                Err(fault) => inner.abandon(Some(lost()), &fault),
            }
        });
        Ok(true)
    }
}

impl Inner {
    fn prepare_command(&self, id: &str, text: &str) -> Result<(), String> {
        if self.key_loader.is_some() {
            self.own_config()?;
        }
        if self.redactor().text(text) != text || text.contains("[key removed]") {
            return Err("Remove the saved key from the command before running it.".into());
        }
        let command = text[1..].trim_start();
        let args = serde_json::Map::from_iter([("command".to_owned(), json!(command))]);
        let call = rmcp::model::CallToolRequestParams::new("Bash").with_arguments(args);
        let call_id = format!("cmd_{}", uuid::Uuid::new_v4().simple());
        let request = Message::assistant().with_tool_request(&call_id, Ok(call)).with_generated_id_if_missing();
        let mut prompt = Message::user().with_text(text);
        prompt.id = Some(id.to_owned());
        prompt.metadata.set_operation_note("native", "local_bash", json!(true));
        self.store.append(prompt).map_err(|e| format!("Could not save the command: {e}"))?;
        self.events.push([Event::Taken(id.to_owned())]);
        let mut events = Vec::new();
        event::from_message(&request, &mut events);
        self.store.append(request).map_err(|e| format!("Could not save the Bash call: {e}"))?;
        *self.turn.lock().unwrap() =
            Turn { budget: Arc::new(Budget::new(self.events.clone(), self.state.clone())), verified: None };
        self.events.push(events);
        Ok(())
    }
}
