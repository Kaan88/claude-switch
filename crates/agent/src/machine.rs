//! The pieces of the step list that are Switch's own.

use crate::panics::Held as _;
use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::{InferenceRequestPreparer, PreparedInferenceRequest};
use oi_kit_agent::machine::MachineSession;
use oi_kit_agent::operation::InferenceInput;
use oi_kit_provider_types::conversation::Conversation;

use crate::store::Loaded;

/// Works out what the request of a model call holds, part by part ([`crate::config::Parts`]): the
/// instructions and the tools, then the conversation so far. Asked only where somebody counts by
/// it.
pub(crate) type RequestParts<'a> = &'a dyn Fn() -> crate::config::Parts;

/// Told that a model call is about to be made; an error ends the turn before anything is sent.
pub(crate) type Calling = Box<dyn Fn(RequestParts<'_>) -> Result<()> + Send + Sync>;

/// A mark of what `of` holds: the same for the same content, within this process.
fn mark(of: &impl serde::Serialize) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(of).unwrap_or_default().hash(&mut hasher);
    hasher.finish()
}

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
        let parts = || {
            let fixed = crate::compaction::fixed_tokens(&self.system, &input.tools);
            let mut parts = vec![(mark(&(&self.system, &input.tools)), fixed)];
            let messages = conversation.messages().iter();
            parts.extend(messages.map(|m| (mark(&(&m.role, &m.content)), crate::compaction::message_tokens(m))));
            parts
        };
        (self.calling)(&parts)?;
        Ok(PreparedInferenceRequest {
            system_prompt: self.system.clone(),
            tools: input.tools,
            additional_messages: Vec::new(),
        })
    }
}
