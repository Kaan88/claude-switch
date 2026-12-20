//! Select the current saved-key client at each inference request, so one made for a replaced key
//! is never used again (`session::keys`).

use std::sync::Arc;

use async_trait::async_trait;
use oi_kit_provider_types::base::{MessageStream, ModelInfo};
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_providers::base::Provider;
use rmcp::model::Tool;

pub(super) struct Reloading {
    pub(super) session: Arc<super::Inner>,
    pub(super) original: Arc<dyn Provider>,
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
        let client = self.session.client().map_err(ProviderError::Authentication)?;
        let keys = self.session.redactor();
        if keys.is_empty() {
            return client.provider.stream(model, system, messages, tools).await;
        }
        let mut safe = messages.to_vec();
        keys.messages(&mut safe).map_err(ProviderError::Authentication)?;
        client.provider.stream(model, &keys.text(system), &safe, tools).await
    }

    async fn fetch_model_info(&self, name: &str) -> Result<ModelInfo, ProviderError> {
        let client = self.session.keys.lock().unwrap().client.clone();
        let provider = client.as_ref().map_or(&self.original, |c| &c.provider);
        provider.fetch_model_info(name).await
    }
}
