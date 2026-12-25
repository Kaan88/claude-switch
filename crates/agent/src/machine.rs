//! The pieces of the step list that are Switch's own.

use crate::panics::Held as _;
use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::{InferenceRequestPreparer, PreparedInferenceRequest};
use oi_kit_agent::machine::MachineSession;
use oi_kit_agent::operation::InferenceInput;
use oi_kit_provider_types::conversation::Conversation;

use crate::store::Loaded;

/// Works out the size in tokens of the request a model call sends: the instructions, the tools
/// and the conversation so far. Asked only where somebody counts by it.
pub(crate) type RequestSize<'a> = &'a dyn Fn() -> u64;

/// Told that a model call is about to be made; an error ends the turn before anything is sent.
pub(crate) type Calling = Box<dyn Fn(RequestSize<'_>) -> Result<()> + Send + Sync>;

/// Builds each request: our system prompt, the tools the steps offer, nothing else. The prompt is
/// the same text on every call of a session, so the provider can cache it.
pub(crate) struct Preparer {
    pub system: String,
    pub capture: std::sync::Arc<crate::compaction::Capture>,
    /// Every key the session used, kept out of the recent messages and of what the summary lists
    /// of the earlier ones (`session::keys`). Shared with the session: a key taken while the turn
    /// runs is hidden from the next request on.
    pub used: std::sync::Arc<std::sync::Mutex<crate::redact::Redactor>>,
    pub calling: Calling,
}

#[async_trait]
impl InferenceRequestPreparer<Loaded> for Preparer {
    // The plain runner (without automatic compaction) can reopen an
    // already compacted session or receive a manual compaction.
    async fn prepare_session(&self, session: &Loaded) -> Result<Option<Loaded>> {
        if let Some(conversation) = session.conversation() {
            self.capture.begin(conversation);
        }
        Ok(session.projected(&self.used.held()))
    }

    async fn prepare(
        &self,
        _session: &Loaded,
        conversation: &Conversation,
        input: InferenceInput,
    ) -> Result<PreparedInferenceRequest> {
        let size = || {
            let messages = conversation.messages().iter().map(crate::compaction::message_tokens).sum::<u64>();
            crate::compaction::fixed_tokens(&self.system, &input.tools) + messages
        };
        (self.calling)(&size)?;
        Ok(PreparedInferenceRequest {
            system_prompt: self.system.clone(),
            tools: input.tools,
            additional_messages: Vec::new(),
        })
    }
}
