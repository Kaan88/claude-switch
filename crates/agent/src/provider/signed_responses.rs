//! Signed-in Responses transport. The turn token follows Codex's first-token-per-turn rule
//! (openai/codex 07dbaa63, Apache-2.0). oi-kit supplies the typed request items and SSE decoder.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::StreamExt;
use oi_kit_provider_types::base::MessageStream;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::formats::openai_responses::{
    create_responses_request, is_encrypted_reasoning_error, strip_reasoning_items,
};
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_provider_types::retry::{ProviderRetry, RetryConfig};
use oi_kit_providers::base::Provider;
use oi_kit_providers::http_status::{
    extract_retry_after, map_http_error, read_json_response, sanitize_url, send_bounded,
};
use oi_kit_providers::openai_compatible::stream_responses_compat;
use reqwest::header::HeaderValue;
use ring::digest::{SHA256, digest};
use rmcp::model::Tool;
use serde_json::{Value, json};

use super::OpenAiStream;
use crate::chatgpt::{Reservation, Signed, UsageSample};

const SESSION_HEADERS: [&str; 3] = ["session-id", "thread-id", "x-client-request-id"];
const TURN_STATE: &str = "x-codex-turn-state";
const CACHE_FIELDS: [&str; 3] = ["prompt_cache_key", "include", "tool_choice"];

pub(super) struct SignedResponses {
    endpoint: String,
    http: reqwest::Client,
    instructions: OpenAiStream,
    signed: Arc<Signed>,
    cache_id: String,
    turn: Arc<TurnRouting>,
    use_instructions: AtomicBool,
    skip_reasoning: AtomicBool,
}

struct TurnState {
    owner: ring::digest::Digest,
    token: HeaderValue,
}

#[derive(Default)]
pub(crate) struct TurnRouting(Mutex<Option<TurnState>>);

impl std::fmt::Debug for TurnRouting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TurnRouting")
    }
}

impl TurnRouting {
    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap() = None;
    }
}

enum Reply {
    Stream(reqwest::Response, Option<Reservation>, Vec<HeaderValue>),
    RoleRefused,
    RoutingRefused,
}

fn cache_id(session: Option<&str>) -> String {
    match session {
        Some(id) => {
            let input = format!("claude-switch responses session\0{id}");
            URL_SAFE_NO_PAD.encode(digest(&SHA256, input.as_bytes()).as_ref())
        }
        None => uuid::Uuid::new_v4().simple().to_string(),
    }
}

impl SignedResponses {
    pub(super) fn new(
        endpoint: String,
        instructions: OpenAiStream,
        signed: Arc<Signed>,
        session: Option<&str>,
        turn: Arc<TurnRouting>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            endpoint,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()?,
            instructions,
            signed,
            cache_id: cache_id(session),
            turn,
            use_instructions: AtomicBool::new(false),
            skip_reasoning: AtomicBool::new(false),
        })
    }

    fn routing(&self) -> bool {
        !self.signed.plain_responses.lock().unwrap().contains(&self.endpoint)
    }

    async fn send(&self, body: &Value, leading: bool, routing: bool) -> Result<Reply, ProviderError> {
        self.with_retry(|| async {
            if let Some(budget) = &self.signed.budget
                && !budget.pause.is_zero()
            {
                tokio::time::sleep(budget.pause).await;
            }
            let access = self.signed.access().await.map_err(ProviderError::Authentication)?;
            let owner = digest(&SHA256, access.as_bytes());
            let token = {
                let mut turn = self.turn.0.lock().unwrap();
                if turn.as_ref().is_some_and(|previous| previous.owner.as_ref() != owner.as_ref()) {
                    *turn = None;
                }
                if routing { turn.as_ref().map(|state| state.token.clone()) } else { None }
            };
            let reservation = self
                .signed
                .budget
                .as_ref()
                .map(|budget| budget.reserve_body(body).map_err(|message| ProviderError::InvalidValue(message.into())))
                .transpose()?;
            let mut request = self.http.post(&self.endpoint).bearer_auth(access).json(body);
            if routing {
                for header in SESSION_HEADERS {
                    request = request.header(header, &self.cache_id);
                }
                if let Some(token) = &token {
                    request = request.header(TURN_STATE, token.clone());
                }
            }
            let timeout = if reservation.is_some() { Duration::from_secs(120) } else { super::READ_TIMEOUT };
            let response = send_bounded(request, timeout).await?;
            let status = response.status();
            let received =
                response.headers().get(TURN_STATE).cloned().filter(|token| !token.is_empty()).map(|mut token| {
                    token.set_sensitive(true);
                    token
                });
            if status.is_success() {
                if routing && let Some(token) = &received {
                    self.turn.0.lock().unwrap().get_or_insert_with(|| TurnState { owner, token: token.clone() });
                }
                return Ok(Reply::Stream(response, reservation, token.into_iter().chain(received).collect()));
            }
            let headers = response.headers().clone();
            let url = sanitize_url(response.url().as_str());
            let mut error = read_json_response::<Value>(response).await.ok();
            if matches!(status.as_u16(), 400 | 422) {
                if routing && error.as_ref().is_some_and(refused_routing) {
                    return Ok(Reply::RoutingRefused);
                }
                if leading && error.as_ref().is_some_and(|error| super::refused_prompt_form(error, false)) {
                    return Ok(Reply::RoleRefused);
                }
            }
            let tokens: Vec<_> = token.into_iter().chain(received).collect();
            if let Some(value) = &mut error {
                redact_value(value, &tokens);
            }
            let retry_delay = extract_retry_after(&headers, error.as_ref());
            let mut error = map_http_error(status, error, &url, None);
            if matches!(status.as_u16(), 400 | 422)
                && let ProviderError::RequestFailed(message) = &error
                && !is_encrypted_reasoning_error(message)
            {
                return Err(ProviderError::InvalidValue(message.clone()));
            }
            if let ProviderError::RateLimitExceeded { retry_delay: delay, .. } = &mut error {
                *delay = retry_delay;
            }
            Err(error)
        })
        .await
    }
}

fn refused_routing(payload: &Value) -> bool {
    let error = payload.get("error").unwrap_or(payload);
    let param = error["param"].as_str().unwrap_or_default().to_ascii_lowercase();
    let param = param.strip_prefix("headers.").unwrap_or(&param);
    let known = |name| CACHE_FIELDS.contains(&name) || SESSION_HEADERS.contains(&name) || name == TURN_STATE;
    if known(param) {
        return matches!(
            error["code"].as_str(),
            None | Some(
                "unsupported_parameter"
                    | "unknown_parameter"
                    | "unsupported_value"
                    | "invalid_value"
                    | "unsupported_header"
                    | "unknown_header"
                    | "invalid_header"
            )
        );
    }
    let message = error["message"].as_str().unwrap_or_default().to_ascii_lowercase();
    [
        "unsupported header: ",
        "unknown header: ",
        "unsupported parameter: ",
        "unknown parameter: ",
        "unrecognized request argument supplied: ",
    ]
    .iter()
    .any(|prefix| {
        message
            .strip_prefix(prefix)
            .is_some_and(|name| known(name.trim_end_matches('.').trim_matches(['\'', '"', '`'])))
    })
}

fn redact_text(text: &mut String, tokens: &[HeaderValue]) {
    for token in tokens.iter().filter_map(|t| t.to_str().ok()).filter(|t| !t.is_empty()) {
        *text = text.replace(token, "[routing token removed]");
    }
}

fn redact_value(value: &mut Value, tokens: &[HeaderValue]) {
    match value {
        Value::String(text) => redact_text(text, tokens),
        Value::Array(items) => items.iter_mut().for_each(|item| redact_value(item, tokens)),
        Value::Object(fields) => {
            for (mut key, mut item) in std::mem::take(fields) {
                redact_text(&mut key, tokens);
                redact_value(&mut item, tokens);
                fields.insert(key, item);
            }
        }
        _ => {}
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
        let messages = super::responses_history(messages, self.get_name());
        let mut tools = tools.to_vec();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        loop {
            let routing = self.routing();
            let leading = !system.is_empty() && !self.use_instructions.load(Ordering::Relaxed);
            let mut body = create_responses_request(model, if leading { system } else { "" }, &messages, &tools)?;
            if leading {
                body["input"][0]["role"] = json!("developer");
            } else if !system.is_empty() {
                body["instructions"] = json!(system);
            }
            body["stream"] = json!(true);
            if routing {
                body["prompt_cache_key"] = json!(self.cache_id);
                body["include"] = json!(["reasoning.encrypted_content"]);
                body["tool_choice"] = json!("auto");
            } else {
                let fields = body.as_object_mut().expect("Responses formatter builds an object");
                for field in CACHE_FIELDS {
                    fields.remove(field);
                }
            }
            let skip_reasoning = self.skip_reasoning.load(Ordering::Relaxed);
            if skip_reasoning {
                strip_reasoning_items(&mut body);
            }
            match self.send(&body, leading, routing).await {
                Ok(Reply::Stream(response, reservation, tokens)) => {
                    return metered_stream(response, reservation, tokens);
                }
                Ok(Reply::RoleRefused) => self.use_instructions.store(true, Ordering::Relaxed),
                Ok(Reply::RoutingRefused) => {
                    self.signed.plain_responses.lock().unwrap().insert(self.endpoint.clone());
                    self.turn.clear();
                }
                Err(ProviderError::RequestFailed(message))
                    if !skip_reasoning && is_encrypted_reasoning_error(&message) =>
                {
                    self.skip_reasoning.store(true, Ordering::Relaxed);
                }
                Err(error) => return Err(error),
            }
        }
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        self.instructions.get_context_limit(model, override_limit).await
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        self.turn.clear();
        self.signed.force().await.map_err(ProviderError::Authentication)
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
    tokens: Vec<HeaderValue>,
) -> Result<MessageStream, ProviderError> {
    let stream = stream_responses_compat(response, None)?;
    if let Some(reservation) = &mut reservation {
        reservation.completed_response();
    }
    Ok(Box::pin(stream.map(move |mut item| {
        if let Err(error) = &mut item
            && let Some(detail) = error.details_mut()
        {
            redact_text(detail, &tokens);
        }
        if let Ok((_, Some(usage))) = &mut item {
            if let Some(id) = &mut usage.request_id {
                redact_text(id, &tokens);
            }
            if let Some(reservation) = &mut reservation {
                let n = |value: Option<i64>| value.and_then(|n| u64::try_from(n).ok());
                reservation.report(UsageSample {
                    input: n(usage.usage.input_tokens),
                    cached: n(usage.usage.cache_read_input_tokens),
                });
            }
        }
        item
    })))
}
