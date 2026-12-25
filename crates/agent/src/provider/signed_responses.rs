//! Responses transport. The signed-in turn token follows Codex's first-token-per-turn rule
//! (openai/codex 07dbaa63, Apache-2.0). oi-kit supplies the typed request items and SSE decoder.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
    extract_retry_after, hear_should_retry, map_http_error, parse_request_id_suffix, read_json_response, sanitize_url,
    send_bounded,
};
use oi_kit_providers::openai_compatible::stream_responses_compat;
use reqwest::header::HeaderValue;
use ring::digest::{SHA256, digest};
use rmcp::model::Tool;
use serde_json::{Value, json};

use crate::chatgpt::{Reservation, Signed, UsageSample};
use crate::config::{Config, Secret, Versions, not_listed};
use crate::panics::Mutex;

const SESSION_HEADERS: [&str; 3] = ["session-id", "thread-id", "x-client-request-id"];
const TURN_STATE: &str = "x-codex-turn-state";
const CACHE_FIELDS: [&str; 3] = ["prompt_cache_key", "include", "tool_choice"];

pub(super) struct Responses {
    endpoint: String,
    http: reqwest::Client,
    inner: Arc<dyn Provider>,
    signed: Option<Arc<Signed>>,
    key: Secret,
    cache_id: String,
    turn: Arc<TurnRouting>,
    use_instructions: AtomicBool,
    refused_reasoning: Arc<RefusedReasoning>,
    /// The faster version this client is for, asked for only while the list names it.
    version: Option<(String, Versions)>,
    /// What to do when it is not.
    without_version: &'static str,
    /// The session's request guard, asked before every request this transport sends itself.
    guard: Option<Arc<dyn Fn() -> anyhow::Result<()> + Send + Sync>>,
}

#[derive(Debug, Default)]
pub(crate) struct RefusedReasoning(Mutex<HashSet<String>>);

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
    ReasoningRefused,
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

impl Responses {
    pub(super) fn new(
        endpoint: String,
        inner: Arc<dyn Provider>,
        config: &Config,
        session: Option<&str>,
        turn: Arc<TurnRouting>,
    ) -> anyhow::Result<Self> {
        // As every other client: no redirect to another address, so the conversation goes where
        // the endpoint is and nowhere else. Signed in, or under the session's request guard:
        // no redirect at all and no try of the transport's own, since each request sent must be
        // one that was allowed.
        let guarded = config.signed.is_some() || config.request_guard.is_some();
        let mut builder = reqwest::Client::builder().redirect(super::redirects(Some(&endpoint), guarded));
        if config.signed.is_none() {
            // A sign-in bounds each request itself (`send_bounded`).
            builder = builder.read_timeout(super::READ_TIMEOUT);
        }
        let http = if guarded { builder.retry(reqwest::retry::never()) } else { builder };
        Ok(Self {
            endpoint,
            http: http.build()?,
            inner,
            signed: config.signed.clone(),
            key: config.api_key.clone(),
            cache_id: cache_id(session),
            turn,
            use_instructions: AtomicBool::new(false),
            refused_reasoning: config.refused_reasoning.clone().unwrap_or_default(),
            version: config.split_version(&config.model).map(|_| (config.model.clone(), config.versions.clone())),
            without_version: if config.child {
                crate::subagents::NEW_SUBAGENT
            } else {
                "Choose another model to go on."
            },
            guard: super::guard(config),
        })
    }

    fn routing(&self) -> bool {
        self.signed.as_ref().is_some_and(|signed| !signed.plain_responses.lock().unwrap().contains(&self.endpoint))
    }

    fn omit_reasoning(&self) {
        self.refused_reasoning.0.lock().unwrap().insert(self.get_name().to_owned());
    }

    async fn send(
        &self,
        body: &Value,
        leading: bool,
        routing: bool,
        has_reasoning: bool,
    ) -> Result<Reply, ProviderError> {
        self.with_retry(|| async {
            // This transport makes its own connection: the guard is asked here, on every try.
            if let Some(guard) = &self.guard {
                guard().map_err(|error| ProviderError::InvalidValue(error.to_string()))?;
            }
            let budget = self.signed.as_ref().and_then(|signed| signed.budget.as_ref());
            if let Some(budget) = budget
                && !budget.pause.is_zero()
            {
                tokio::time::sleep(budget.pause).await;
            }
            let access = match &self.signed {
                Some(signed) => signed.access().await.map_err(ProviderError::Authentication)?,
                None => self.key.expose().to_owned(),
            };
            let owner = routing.then(|| digest(&SHA256, access.as_bytes()));
            let token = owner.as_ref().and_then(|owner| {
                let mut turn = self.turn.0.lock().unwrap();
                if turn.as_ref().is_some_and(|previous| previous.owner.as_ref() != owner.as_ref()) {
                    *turn = None;
                }
                turn.as_ref().map(|state| state.token.clone())
            });
            let reservation = budget
                .map(|budget| budget.reserve_body(body).map_err(|message| ProviderError::InvalidValue(message.into())))
                .transpose()?;
            let mut request = self.http.post(&self.endpoint).json(body);
            if !access.is_empty() {
                request = request.bearer_auth(access);
            }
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
            let mut tokens: Vec<_> = token.into_iter().chain(received.iter().cloned()).collect();
            if !self.key.is_empty()
                && let Ok(mut key) = HeaderValue::from_str(self.key.expose())
            {
                key.set_sensitive(true);
                tokens.push(key);
            }
            if status.is_success() {
                if let (Some(owner), Some(token)) = (owner, received) {
                    self.turn.0.lock().unwrap().get_or_insert(TurnState { owner, token });
                }
                return Ok(Reply::Stream(response, reservation, tokens));
            }
            let headers = response.headers().clone();
            hear_should_retry(&headers);
            let url = sanitize_url(response.url().as_str());
            let mut error = read_json_response::<Value>(response).await.ok();
            if matches!(status.as_u16(), 400 | 422) {
                if routing && error.as_ref().is_some_and(refused_routing) {
                    return Ok(Reply::RoutingRefused);
                }
                if leading && error.as_ref().is_some_and(|error| super::refused_prompt_form(error, false)) {
                    return Ok(Reply::RoleRefused);
                }
                if has_reasoning && error.as_ref().is_some_and(refused_reasoning) {
                    return Ok(Reply::ReasoningRefused);
                }
            }
            if let Some(value) = &mut error {
                redact_value(value, &tokens);
            }
            let retry_delay = extract_retry_after(&headers, error.as_ref());
            let mut error = map_http_error(status, error, &url, None);
            if matches!(status.as_u16(), 400 | 422)
                && let ProviderError::RequestFailed(message) = &error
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

fn refused_reasoning(payload: &Value) -> bool {
    let error = payload.get("error").unwrap_or(payload);
    error["code"] == "invalid_encrypted_content"
        || ((error["code"].is_null() || error["code"] == "invalid_request_error")
            && error["message"].as_str().is_some_and(|message| {
                let lower = message.trim().to_ascii_lowercase();
                let lower = lower.strip_prefix("the ").unwrap_or(&lower);
                lower.starts_with("encrypted content ") && is_encrypted_reasoning_error(lower)
            }))
}

fn streamed_reasoning_refusal(error: &ProviderError) -> bool {
    let ProviderError::RequestFailed(detail) = error else { return false };
    let detail = match (parse_request_id_suffix(detail), detail.rsplit_once(" (")) {
        (Some(_), Some((detail, _))) => detail,
        _ => detail,
    };
    detail
        .strip_prefix("Responses API error: ")
        .and_then(|json| serde_json::from_str::<Value>(json).ok())
        .is_some_and(|payload| refused_reasoning(&payload))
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
impl Provider for Responses {
    fn get_name(&self) -> &str {
        self.inner.get_name()
    }

    async fn stream(
        &self,
        model: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        // Neither the real model at its usual speed nor a tier the list does not name is sent in
        // the place of what the user chose.
        if let Some((id, versions)) = &self.version
            && model.request_params.as_ref().is_some_and(|params| params.contains_key(super::SERVICE_TIER))
            && !versions.offers(id)
        {
            let name = claude_switch_core::config::shown_model(id);
            return Err(ProviderError::InvalidValue(format!("{} {}", not_listed(&name), self.without_version)));
        }
        let history = super::responses_history(messages, self.get_name());
        // A sign-in is never the gateway, whose runs alone know a call by its id.
        let messages = if self.signed.is_some() {
            std::borrow::Cow::Borrowed(&*history)
        } else {
            super::detached(
                &history,
                super::Asker::Conversation { provider: self.get_name(), model: Some(&model.model_name) },
            )
        };
        let mut tools = tools.to_vec();
        if self.signed.is_some() {
            tools.sort_by(|a, b| a.name.cmp(&b.name));
        }
        loop {
            let routing = self.routing();
            let leading = self.signed.is_some() && !system.is_empty() && !self.use_instructions.load(Ordering::Relaxed);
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
            } else if self.signed.is_some() {
                let fields = body.as_object_mut().expect("Responses formatter builds an object");
                for field in CACHE_FIELDS {
                    fields.remove(field);
                }
            }
            let skip_reasoning = self.refused_reasoning.0.lock().unwrap().contains(self.get_name());
            if skip_reasoning {
                strip_reasoning_items(&mut body);
            }
            let has_reasoning =
                body["input"].as_array().is_some_and(|items| items.iter().any(|item| item["type"] == "reasoning"));
            match self.send(&body, leading, routing, has_reasoning).await {
                Ok(Reply::Stream(response, reservation, tokens)) => {
                    let mut stream = stream_responses_compat(response, None)?;
                    if has_reasoning {
                        // A rejection before any output can be retried without duplicating a turn.
                        let first = stream.next().await;
                        if matches!(&first, Some(Err(error)) if streamed_reasoning_refusal(error)) {
                            self.omit_reasoning();
                            continue;
                        }
                        stream = Box::pin(futures::stream::iter(first).chain(stream));
                    }
                    return Ok(metered_stream(stream, reservation, tokens));
                }
                Ok(Reply::RoleRefused) => self.use_instructions.store(true, Ordering::Relaxed),
                Ok(Reply::RoutingRefused) => {
                    if let Some(signed) = &self.signed {
                        signed.plain_responses.lock().unwrap().insert(self.endpoint.clone());
                    }
                    self.turn.clear();
                }
                Ok(Reply::ReasoningRefused) => self.omit_reasoning(),
                Err(error) => return Err(error),
            }
        }
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        self.inner.get_context_limit(model, override_limit).await
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        self.turn.clear();
        match &self.signed {
            Some(signed) => signed.force().await.map_err(ProviderError::Authentication),
            None => self.inner.refresh_credentials().await,
        }
    }

    fn retry_config(&self) -> RetryConfig {
        self.inner.retry_config()
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.inner.fetch_supported_models().await
    }
}

fn metered_stream(
    stream: MessageStream,
    mut reservation: Option<Reservation>,
    tokens: Vec<HeaderValue>,
) -> MessageStream {
    if let Some(reservation) = &mut reservation {
        reservation.completed_response();
    }
    Box::pin(stream.map(move |mut item| {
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
    }))
}
