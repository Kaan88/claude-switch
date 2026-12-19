//! N0 only: code that reaches every part the agent will use (both providers, the catalogue, the
//! machine with inference), so that linking it into the app shows the real size cost. Removed when
//! N1 brings the real front.

use std::sync::Arc;
use std::time::Duration;

use oi_kit_agent::inference::InferenceEffect;
use oi_kit_agent::inference::InferenceRunner;
use oi_kit_agent::machine::{MachineSession, StateMachine, Step};
use oi_kit_agent::operation::{ConversationEffect, Emitter, MachineEffect};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_providers::anthropic::AnthropicProviderBuilder;
use oi_kit_providers::api_client::{ApiClient, AuthMethod};
use oi_kit_providers::base::Provider;
use oi_kit_providers::openai::OpenAiProviderBuilder;

struct One(Conversation);

#[allow(dead_code)]
enum Effect {
    Conversation(ConversationEffect),
    Usage(Box<ProviderUsage>),
}

impl From<Message> for Effect {
    fn from(message: Message) -> Self {
        Effect::Conversation(ConversationEffect::AppendMessage(message))
    }
}

impl MachineEffect for Effect {
    fn ensure_message_ids(&mut self) {
        if let Effect::Conversation(effect) = self {
            effect.ensure_message_ids();
        }
    }
}

impl InferenceEffect for Effect {
    fn record_usage(usage: ProviderUsage) -> Self {
        Effect::Usage(Box::new(usage))
    }
}

impl MachineSession for One {
    fn id(&self) -> &str {
        "probe"
    }
    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.0)
    }
}

/// Runs one step against `base`, in the given format. Returns what happened as text.
#[doc(hidden)]
pub fn probe(base: &str, anthropic: bool, model: &str) -> String {
    let rt = crate::runtime::get();
    let base = base.to_string();
    let model = model.to_string();
    rt.block_on(async move {
        let client = ApiClient::with_timeout_and_tls(
            base,
            AuthMethod::BearerToken("probe".into()),
            Duration::from_secs(10),
            None,
        );
        let client = match client {
            Ok(c) => c,
            Err(e) => return e.to_string(),
        };
        let (provider, name): (Arc<dyn Provider>, &str) = if anthropic {
            (Arc::new(AnthropicProviderBuilder::new(client).build()), "anthropic")
        } else {
            (Arc::new(OpenAiProviderBuilder::new(client).build()), "openai")
        };
        let config = ModelConfig::new(&model).with_canonical_limits(name);
        let runner: InferenceRunner<'_, One, Effect> = InferenceRunner::new(provider, config);
        let cancel = tokio_util::sync::CancellationToken::new();
        let machine = StateMachine::new(vec![Step::Inference(Arc::new(runner))], cancel.clone());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel);
        let session = One(Conversation::new_unvalidated(vec![Message::user().with_text("hi")]));
        match machine.step(&session, &emit).await {
            Ok(r) => {
                let usage = r.effects.iter().filter(|e| matches!(e, Effect::Usage(_))).count();
                format!("{} effects, {usage} usage", r.effects.len())
            }
            Err(e) => e.to_string(),
        }
    })
}
