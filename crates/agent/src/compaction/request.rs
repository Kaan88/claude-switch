//! Keep the request after oi-kit's message and tool preparation.
use std::sync::Arc;

use async_trait::async_trait;
use oi_kit_provider_types::base::{MessageStream, ModelInfo};
use oi_kit_provider_types::conversation::{Conversation, message::Message};
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_providers::base::Provider;
use rmcp::model::Tool;

use crate::panics::{Held as _, Mutex};
use crate::provider::Client;

#[derive(Clone)]
struct Boundary {
    len: usize,
    id: Option<String>,
}

pub(super) struct Request {
    boundary: Boundary,
    pub model: ModelConfig,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
}

#[derive(Default)]
struct State {
    boundary: Option<Boundary>,
    last: Option<Arc<Request>>,
}

pub(crate) struct Capture {
    /// The client each request goes through, and the summary written from what it kept.
    pub client: Arc<Client>,
    pub(super) used: Arc<std::sync::Mutex<crate::redact::Redactor>>,
    images: Arc<std::sync::atomic::AtomicBool>,
    state: Mutex<State>,
}

impl Capture {
    pub fn new(
        client: Arc<Client>,
        used: Arc<std::sync::Mutex<crate::redact::Redactor>>,
        images: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self { client, used, images, state: Mutex::default() }
    }

    pub(crate) fn current_model(&self, model: &ModelConfig) -> ModelConfig {
        model.clone().with_vision_support(self.images.load(std::sync::atomic::Ordering::Acquire))
    }

    pub fn begin(&self, c: &Conversation) {
        let boundary = Boundary { len: c.len(), id: c.last().and_then(|m| m.id.clone()) };
        self.state.lock().unwrap().boundary = Some(boundary);
    }

    pub(super) fn latest<'a>(&self, history: &'a [Message]) -> Option<(Arc<Request>, &'a [Message])> {
        let last = self.state.lock().unwrap().last.clone()?;
        let Boundary { len, id } = &last.boundary;
        if id.is_none() || history.get(len.checked_sub(1)?)?.id != *id {
            return None;
        }
        let suffix = &history[*len..];
        (!suffix.iter().any(Message::is_compaction_summary)).then_some((last, suffix))
    }
}

#[async_trait]
impl Provider for Capture {
    fn get_name(&self) -> &str {
        self.client.provider.get_name()
    }

    async fn stream(
        &self,
        model: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let model = &self.current_model(model);
        {
            let mut state = self.state.lock().unwrap();
            if let Some(boundary) = state.boundary.take() {
                // Keep only a masked copy. If it cannot be represented, use fallback parts.
                let redact = self.used.held().clone();
                state.last = (|| {
                    Some(Arc::new(Request {
                        boundary,
                        model: model.clone(),
                        system: redact.text(system).into_owned(),
                        messages: if redact.is_empty() {
                            messages.to_vec()
                        } else {
                            super::evidence::clean(&redact, messages).ok()?
                        },
                        tools: if redact.is_empty() {
                            tools.to_vec()
                        } else {
                            super::evidence::clean(&redact, tools).ok()?
                        },
                    }))
                })();
            }
        }
        // Pinned handovers bypass Reloading. Apply all current masks here
        // for both paths, without replacing the verified client.
        let keys = self.used.held().clone();
        if keys.is_empty() {
            return self.client.provider.stream(model, system, messages, tools).await;
        }
        let mut safe = messages.to_vec();
        keys.messages(&mut safe).map_err(ProviderError::Authentication)?;
        let tools = super::evidence::clean(&keys, tools)?;
        self.client.provider.stream(model, &keys.text(system), &safe, &tools).await
    }

    async fn fetch_model_info(&self, model_name: &str) -> Result<ModelInfo, ProviderError> {
        self.client.provider.fetch_model_info(model_name).await
    }

    async fn resume(&self, session_id: &str) -> Result<(), ProviderError> {
        self.client.provider.resume(session_id).await
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        self.client.provider.get_context_limit(model, override_limit).await
    }

    fn retry_config(&self) -> oi_kit_provider_types::retry::RetryConfig {
        self.client.provider.retry_config()
    }
}
