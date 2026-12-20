//! Wire-only system prompt for ChatGPT sign-in. The first input item follows OpenCode PR #64542
//! (MIT). Message, tool, reasoning and SSE handling reuse oi-kit.

use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use oi_kit_provider_types::base::MessageStream;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::formats::openai_responses::{
    create_responses_request, is_encrypted_reasoning_error, strip_reasoning_items,
};
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_provider_types::retry::{ProviderRetry, RetryConfig};
use oi_kit_providers::api_client::ApiClient;
use oi_kit_providers::base::Provider;
use oi_kit_providers::http_status::handle_status;
use oi_kit_providers::openai_compatible::stream_responses_compat;
use rmcp::model::Tool;
use serde_json::{Value, json};

use super::Instructions;

pub(super) struct SignedResponses {
    client: ApiClient,
    instructions: Instructions,
    // The provider is built for one session. A new session can try the leading message again.
    use_instructions: AtomicBool,
}

impl SignedResponses {
    pub(super) fn new(client: ApiClient, instructions: Instructions) -> Self {
        Self { client, instructions, use_instructions: AtomicBool::new(false) }
    }

    async fn send(&self, model: &ModelConfig, body: &Value) -> Result<reqwest::Response, ProviderError> {
        self.with_retry(|| async {
            let response =
                self.client.request("responses").model_headers(model)?.streaming(true).response_post(body).await?;
            handle_status(response).await
        })
        .await
    }
}

/// oi-kit gives us the HTTP failure and OpenAI's message. Retry only a rejection of the role
/// or a demand for top-level instructions, leaving unrelated bad requests alone.
fn refused_developer_role(error: &ProviderError) -> bool {
    let ProviderError::RequestFailed(message) = error else { return false };
    if !message.starts_with("Bad request (400):") && !message.starts_with("Request failed with status 422 ") {
        return false;
    }
    let message = message.to_ascii_lowercase();
    let refusal = ["unsupported", "not supported", "invalid", "not allowed", "not permitted", "must be one of"]
        .iter()
        .any(|phrase| message.contains(phrase));
    let developer =
        message.contains("developer") && (message.contains("role") || message.contains("developer message"));
    (refusal && developer) || (message.contains("instructions") && message.contains("required"))
}

#[async_trait]
impl Provider for SignedResponses {
    fn get_name(&self) -> &str {
        self.instructions.get_name()
    }

    async fn stream(
        &self,
        model: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        if system.is_empty() || self.use_instructions.load(Ordering::Relaxed) {
            return self.instructions.stream(model, system, messages, tools).await;
        }
        let mut body = create_responses_request(model, system, messages, tools)?;
        // The formatter emits a leading system item for a nonempty prompt. Change only its role.
        body["input"][0]["role"] = json!("developer");
        body["stream"] = json!(true);
        let response = match self.send(model, &body).await {
            Err(ProviderError::RequestFailed(message)) if is_encrypted_reasoning_error(&message) => {
                strip_reasoning_items(&mut body);
                self.send(model, &body).await
            }
            result => result,
        };
        match response {
            Err(error) if refused_developer_role(&error) => {
                self.use_instructions.store(true, Ordering::Relaxed);
                self.instructions.stream(model, system, messages, tools).await
            }
            result => stream_responses_compat(result?, None),
        }
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        self.instructions.get_context_limit(model, override_limit).await
    }

    fn retry_config(&self) -> RetryConfig {
        self.instructions.retry_config()
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.instructions.fetch_supported_models().await
    }
}
