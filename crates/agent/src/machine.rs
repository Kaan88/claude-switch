//! The pieces of the step list that are Switch's own.

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::{InferenceRequestPreparer, PreparedInferenceRequest};
use oi_kit_agent::machine::MachineSession;
use oi_kit_agent::operation::InferenceInput;
use oi_kit_provider_types::conversation::Conversation;

use crate::store::Loaded;

/// Builds each request: our system prompt, the tools the steps offer, nothing else. The prompt is
/// the same text on every call of a session, so the provider can cache it.
pub(crate) struct Preparer {
    pub system: String,
    pub capture: std::sync::Arc<crate::compaction::Capture>,
    pub point: Option<u64>,
    pub destination: Option<String>,
    pub redact: crate::redact::Redactor,
    /// Told that a model call is about to be made.
    pub calling: Box<dyn Fn() -> Result<()> + Send + Sync>,
}

#[async_trait]
impl InferenceRequestPreparer<Loaded> for Preparer {
    // The plain runner (without automatic compaction) can reopen an
    // already compacted session or receive a manual compaction.
    async fn prepare_session(&self, session: &Loaded) -> Result<Option<Loaded>> {
        if let Some(conversation) = session.conversation() {
            self.capture.begin(conversation);
        }
        Ok(session.projected(self.point, &self.redact, self.destination.as_deref()))
    }

    async fn prepare(
        &self,
        _session: &Loaded,
        _conversation: &Conversation,
        input: InferenceInput,
    ) -> Result<PreparedInferenceRequest> {
        (self.calling)()?;
        Ok(PreparedInferenceRequest {
            system_prompt: self.system.clone(),
            tools: input.tools,
            additional_messages: Vec::new(),
        })
    }
}
