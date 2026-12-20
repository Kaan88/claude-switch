//! Wire-only system prompt for ChatGPT sign-in. The first input item follows OpenCode PR #64542
//! (MIT). Message, tool, reasoning and SSE handling reuse oi-kit.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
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
    extract_request_id, handle_status, map_http_error, read_json_response, sanitize_url, send_bounded,
};
use oi_kit_providers::openai_compatible::stream_responses_compat;
use rmcp::model::Tool;
use serde_json::{Value, json};

use super::Instructions;
use crate::chatgpt::{Reservation, Signed};

pub(super) struct SignedResponses {
    client: ApiClient,
    instructions: Instructions,
    // The provider is built for one session. A new session can try the leading message again.
    use_instructions: AtomicBool,
    metered: Option<(Arc<Signed>, reqwest::Client)>,
}

impl SignedResponses {
    pub(super) fn new(client: ApiClient, instructions: Instructions, signed: &Arc<Signed>) -> anyhow::Result<Self> {
        let metered = if signed.budget.is_some() {
            Some((
                signed.clone(),
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .build()?,
            ))
        } else {
            None
        };
        Ok(Self { client, instructions, use_instructions: AtomicBool::new(false), metered })
    }

    /// A missing response means the server rejected the leading developer message.
    async fn send(
        &self,
        model: &ModelConfig,
        body: &Value,
        leading: bool,
    ) -> Result<(Option<reqwest::Response>, Option<Reservation>), ProviderError> {
        self.with_retry(|| async {
            let (response, reservation) = if let Some((signed, client)) = &self.metered {
                let token = signed.access().await.map_err(ProviderError::InvalidValue)?;
                // Reserve the serialized byte length for native requests, including tool schemas.
                let reservation = signed
                    .budget
                    .as_ref()
                    .unwrap()
                    .reserve(body.to_string().len() as u64)
                    .ok_or_else(|| ProviderError::InvalidValue("the input budget would be exceeded".into()))?;
                let request = client
                    .post(format!("{}/responses", self.client.host().trim_end_matches('/')))
                    .bearer_auth(token)
                    .json(body);
                (send_bounded(request, Duration::from_secs(120)).await?, Some(reservation))
            } else {
                (
                    self.client.request("responses").model_headers(model)?.streaming(true).response_post(body).await?,
                    None,
                )
            };
            let status = response.status();
            if !matches!(status.as_u16(), 400 | 422) {
                return handle_status(response).await.map(|response| (Some(response), reservation));
            }
            let request_id = extract_request_id(response.headers());
            let url = sanitize_url(response.url().as_str());
            let error = read_json_response::<Value>(response).await.ok();
            if leading && error.as_ref().is_some_and(|error| super::refused_prompt_form(error, false)) {
                return Ok((None, reservation));
            }
            Err(map_http_error(status, error, &url, request_id.as_deref()))
        })
        .await
    }

    async fn send_with_reasoning_retry(
        &self,
        model: &ModelConfig,
        mut body: Value,
        leading: bool,
    ) -> Result<(Option<reqwest::Response>, Option<Reservation>), ProviderError> {
        match self.send(model, &body, leading).await {
            Err(ProviderError::RequestFailed(message)) if is_encrypted_reasoning_error(&message) => {
                strip_reasoning_items(&mut body);
                self.send(model, &body, leading).await
            }
            result => result,
        }
    }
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
        if !system.is_empty() && !self.use_instructions.load(Ordering::Relaxed) {
            let mut body = create_responses_request(model, system, messages, tools)?;
            body["input"][0]["role"] = json!("developer");
            body["stream"] = json!(true);
            let (response, reservation) = self.send_with_reasoning_retry(model, body, true).await?;
            if let Some(response) = response {
                return metered_stream(response, reservation);
            } else {
                self.use_instructions.store(true, Ordering::Relaxed);
            }
        }
        if self.metered.is_none() {
            return self.instructions.stream(model, system, messages, tools).await;
        }
        let mut body = create_responses_request(model, "", messages, tools)?;
        if !system.is_empty() {
            body["instructions"] = json!(system);
        }
        body["stream"] = json!(true);
        let (response, reservation) = self.send_with_reasoning_retry(model, body, false).await?;
        metered_stream(response.expect("fallback sends no leading developer message"), reservation)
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

fn metered_stream(
    response: reqwest::Response,
    mut reservation: Option<Reservation>,
) -> Result<MessageStream, ProviderError> {
    let stream = stream_responses_compat(response, None)?;
    Ok(Box::pin(stream.map(move |item| {
        if let (Some(reservation), Ok((_, Some(usage)))) = (&mut reservation, &item)
            && let Some(input) = usage.usage.input_tokens.and_then(|n| u64::try_from(n).ok())
        {
            reservation.report(input);
        }
        item
    })))
}
