//! Select the current saved-key client at each inference request, so one made for a replaced key
//! is never used again (`session::keys`). The request goes through the client's own
//! `compaction::Capture`, so the request a summary is written from is the one the client in use
//! made.

use std::sync::Arc;

use crate::compaction::Capture;
use async_trait::async_trait;
use oi_kit_provider_types::base::{MessageStream, ModelInfo};
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_providers::base::Provider;
use rmcp::model::Tool;

pub(super) struct Reloading {
    pub(super) session: Arc<super::Inner>,
    /// The client the turn began with, for what a turn does not send again (a model's details).
    pub(super) original: Arc<Capture>,
}

#[async_trait]
impl Provider for Reloading {
    fn get_name(&self) -> &str {
        self.original.get_name()
    }

    async fn stream(
        &self,
        model: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let capture = self.session.capture().map_err(ProviderError::Authentication)?;
        capture.stream(model, system, messages, tools).await
    }

    async fn fetch_model_info(&self, name: &str) -> Result<ModelInfo, ProviderError> {
        let client = self.session.keys.lock().unwrap().client.clone();
        let provider = client.as_ref().map_or(&self.original.client, |c| c);
        provider.provider.fetch_model_info(name).await
    }
}
