//! The pieces of the step list that are Switch's own.

use crate::panics::Held as _;
use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::inference::{InferenceRequestPreparer, InferenceRunner, PreparedInferenceRequest};
use oi_kit_agent::machine::MachineSession;
use oi_kit_agent::operation::{ConversationEffect, Emitter, Inference, InferenceInput, Operation, OperationResult};
use oi_kit_provider_types::conversation::Conversation;

use crate::store::{Effect, Loaded};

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

/// Whether a model call that left `effects` came to no answer at all: the endpoint refused its
/// request (the key, a rate or usage limit, a busy service, a conversation too long) or was not
/// reached, so nothing but the error is there and no counts came. An answer that broke off after
/// it began left what had come before the error, and is none of these.
pub(crate) fn unanswered(effects: &[Effect]) -> bool {
    let mut appended = effects.iter().filter_map(|e| match e {
        Effect::Conversation(ConversationEffect::AppendMessage(m)) => Some(m),
        _ => None,
    });
    let alone = appended.next().is_some_and(|m| m.error_kind().is_some()) && appended.next().is_none();
    alone && !effects.iter().any(|e| matches!(e, Effect::Usage(u) if crate::event::counted(u)))
}

/// The model call of a workflow's agent whose session writes no summaries of its own: the plain
/// runner, and the agent's run hears of a request that came to no answer, which it does not
/// count. Where summaries are written, [`crate::compaction::Running`] tells it.
pub(crate) struct Counted {
    pub runner: InferenceRunner<'static, Loaded, Effect>,
    pub budget: std::sync::Arc<crate::session::Budget>,
}

#[async_trait]
impl Operation<Loaded, Effect> for Counted {
    fn name(&self) -> &'static str {
        "llm"
    }

    async fn finalize_cancellation(&self, s: &Loaded, c: &Conversation, e: &Emitter) -> Vec<Effect> {
        self.runner.finalize_cancellation(s, c, e).await
    }
}

#[async_trait]
impl Inference<Loaded, Effect> for Counted {
    fn applies(&self, c: &Conversation) -> bool {
        self.runner.applies(c)
    }

    async fn prepare_session(&self, s: &Loaded) -> Result<Option<Loaded>> {
        self.runner.prepare_session(s).await
    }

    async fn infer(
        &self,
        s: &Loaded,
        c: &Conversation,
        input: InferenceInput,
        emit: &Emitter,
    ) -> Result<OperationResult<Effect>> {
        let result = self.runner.infer(s, c, input, emit).await?;
        if let OperationResult::Applied(step) = &result
            && unanswered(&step.effects)
        {
            self.budget.refused();
        }
        Ok(result)
    }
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
