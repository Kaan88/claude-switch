//! A command typed in the native composer is one explicit Bash call. Keep it on the same
//! approval and execution path as a model request, including across a permission pause.
use super::{ActionError, Arc, Budget, Caller, End, Event, Inner, Message, Session, Turn, event, panics};
use crate::panics::Held as _;
use crate::store::{Effect, Loaded};
use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::operation::{Emitter, Operation, OperationResult, messages_since_kickoff, not_applicable, yielded};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

pub(super) fn command_prompt(message: &Message) -> bool {
    message.metadata.operation_note("native", "local_bash").and_then(|v| v.as_bool()) == Some(true)
}

/// Older native journals marked only the command prompt. Recover the binding before
/// projecting or merging messages, and only for an exact prompt/request pair.
pub(crate) fn restore_local_call(previous: Option<&Message>, message: &mut Message) {
    let [block] = message.content.as_slice() else { return };
    let Some(request) = block.as_tool_request() else { return };
    if message.role != rmcp::model::Role::Assistant
        || message.metadata.operation_note("native", "local_bash").is_some()
        || message.metadata.inference.is_some()
        || request.metadata.is_some()
        || request.tool_meta.is_some()
    {
        return;
    }
    let Some(prompt) = previous.filter(|m| m.role == rmcp::model::Role::User && command_prompt(m)) else { return };
    let text = prompt.as_concat_text();
    let Some(command) = text.strip_prefix('!') else { return };
    let Some(id) = request.id.strip_prefix("cmd_") else { return };
    if id.len() == 32
        && id.bytes().all(|c| c.is_ascii_hexdigit())
        && let Ok(call) = &request.tool_call
        && call.name == "Bash"
        && let Some(args) = &call.arguments
        && args.len() == 1
        && args.get("command").and_then(serde_json::Value::as_str) == Some(command.trim_start())
    {
        message.metadata.set_operation_note("native", "local_bash", json!(request.id));
    }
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
        self.inner.bash_approvals().held().clear_turn_refusals();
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
        let mut request = Message::assistant().with_tool_request(&call_id, Ok(call)).with_generated_id_if_missing();
        // This message survives merging consecutive user prompts. Provider call IDs and
        // provider-defined tool metadata cannot set the assistant's local operation note.
        request.metadata.set_operation_note("native", "local_bash", json!(call_id));
        let mut prompt = Message::user().with_text(text);
        prompt.id = Some(id.to_owned());
        prompt.metadata.set_operation_note("native", "local_bash", json!(true));
        self.store.append(prompt).map_err(|e| format!("Could not save the command: {e}"))?;
        self.events.push([Event::Taken(id.to_owned())]);
        let mut events = Vec::new();
        event::from_message(&request, &mut events);
        self.store.append(request).map_err(|e| format!("Could not save the Bash call: {e}"))?;
        *self.turn.lock().unwrap() = Turn {
            budget: Arc::new(Budget::new(self.events.clone(), self.state.clone(), self.config.call_gate.clone())),
            verified: None,
        };
        self.events.push(events);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_provider_types::conversation::merge_consecutive_messages_for_request;
    use oi_kit_provider_types::{formats::openai::format_messages, images::ImageFormat};

    #[test]
    fn a_provider_cannot_claim_a_local_command_by_copying_its_id() {
        let id = format!("cmd_{}", uuid::Uuid::new_v4().simple());
        let call = rmcp::model::CallToolRequestParams::new("Bash")
            .with_arguments(serde_json::Map::from_iter([("command".into(), json!("echo hello"))]));
        let extra = serde_json::Map::from_iter([("local_bash".into(), json!(id))]);
        let provider = Message::assistant().with_tool_request_with_metadata(&id, Ok(call.clone()), Some(&extra), None);
        let mut prompt = Message::user().with_text("!echo hello");
        prompt.metadata.set_operation_note("native", "local_bash", json!(true));
        let mut different = Message::user().with_text("!echo different");
        different.metadata.set_operation_note("native", "local_bash", json!(true));
        let bare = Message::assistant().with_tool_request(&id, Ok(call));
        for (user, mut request) in
            [(Message::user().with_text("!echo hello"), bare.clone()), (different, bare), (prompt, provider)]
        {
            restore_local_call(Some(&user), &mut request);
            let wire = format_messages(&[user, request], &ImageFormat::OpenAi);
            let replay = wire.last().unwrap();
            assert_eq!(replay["tool_calls"][0]["id"], id);
            assert!(replay.get("reasoning_content").is_none());
        }
    }

    #[test]
    fn an_older_local_command_survives_merging_the_previous_user_prompt() {
        use crate::history::History;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.jsonl");
        let open = || History::open(&path, "old", dir.path(), "test", Default::default()).unwrap();
        let (file, _) = open();
        file.message(&Message::user().with_text("interrupted"), None).unwrap();
        let mut prompt = Message::user().with_text("!echo old");
        prompt.metadata.set_operation_note("native", "local_bash", json!(true));
        file.message(&prompt, None).unwrap();
        let call = rmcp::model::CallToolRequestParams::new("Bash")
            .with_arguments(serde_json::Map::from_iter([("command".into(), json!("echo old"))]));
        let id = format!("cmd_{}", uuid::Uuid::new_v4().simple());
        file.message(&Message::assistant().with_tool_request(&id, Ok(call)), None).unwrap();
        file.close_writer();
        let (_, loaded) = open();
        let merged = merge_consecutive_messages_for_request(loaded.messages().to_vec());
        let wire = format_messages(&merged, &ImageFormat::OpenAi);
        assert_eq!(wire.last().unwrap()["tool_calls"][0]["id"], id);
        assert!(wire.last().unwrap()["reasoning_content"].as_str().is_some_and(|s| !s.is_empty()));
    }
}
