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
use oi_kit_providers::http_status::{
    extract_request_id, handle_status, map_http_error, read_json_response, sanitize_url,
};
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

    /// A missing response means the server rejected the leading developer message.
    async fn send(&self, model: &ModelConfig, body: &Value) -> Result<Option<reqwest::Response>, ProviderError> {
        self.with_retry(|| async {
            let response =
                self.client.request("responses").model_headers(model)?.streaming(true).response_post(body).await?;
            let status = response.status();
            if !matches!(status.as_u16(), 400 | 422) {
                return handle_status(response).await.map(Some);
            }
            let request_id = extract_request_id(response.headers());
            let url = sanitize_url(response.url().as_str());
            let error = read_json_response::<Value>(response).await.ok();
            if error.as_ref().is_some_and(refused_developer_role) {
                return Ok(None);
            }
            Err(map_http_error(status, error, &url, request_id.as_deref()))
        })
        .await
    }
}

/// Retry only a rejection of the role or a demand for top-level instructions.
fn refused_developer_role(payload: &Value) -> bool {
    let error = payload.get("error").unwrap_or(payload);
    let param = error["param"].as_str().unwrap_or_default();
    let message = error["message"].as_str().unwrap_or_default().to_ascii_lowercase();
    let refusal = ["unsupported", "not supported", "invalid", "not allowed", "not permitted", "must be one of"]
        .iter()
        .any(|phrase| message.contains(phrase));
    let developer =
        message.contains("developer") && (message.contains("role") || message.contains("developer message"));
    let first_role = matches!(param, "input[0].role" | "input.0.role");
    (refusal && (first_role || developer))
        || (param == "instructions" && error["code"] == "missing_required_parameter")
        || (message.contains("instructions") && message.contains("required"))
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
        match response? {
            None => {
                self.use_instructions.store(true, Ordering::Relaxed);
                self.instructions.stream(model, system, messages, tools).await
            }
            Some(response) => stream_responses_compat(response, None),
        }
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        self.instructions.get_context_limit(model, override_limit).await
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        self.client.refresh_credentials().await.map_err(|error| ProviderError::Authentication(error.to_string()))
    }

    fn retry_config(&self) -> RetryConfig {
        Provider::retry_config(&self.instructions)
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.instructions.fetch_supported_models().await
    }
}
