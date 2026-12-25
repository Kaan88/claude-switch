//! The model client for a [`Config`]: one of oi-kit's two providers against the gateway's address,
//! or a provider of oi-kit's list ([`crate::providers`]).

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use oi_kit_provider_types::base::ModelInfo;
use oi_kit_provider_types::canonical::maybe_get_canonical_model;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_providers::anthropic::{ANTHROPIC_API_VERSION, AnthropicProviderBuilder};
use oi_kit_providers::api_client::{ApiClient, AuthMethod, DEFAULT_CONNECT_TIMEOUT_SECS, RequestBuilderDecorator};
use oi_kit_providers::base::Provider;
use oi_kit_providers::openai::OpenAiProviderBuilder;
use serde_json::json;

use async_trait::async_trait;
use futures::StreamExt as _;
use oi_kit_provider_types::base::MessageStream;
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::errors::ProviderError;
use rmcp::model::Tool;

use crate::config::{Config, Format, MIN_MAX_TOKENS};

mod call_ids;
mod signed_responses;
pub(crate) use call_ids::{Asker, detached};
pub(crate) use signed_responses::{RefusedReasoning, TurnRouting};

/// The identity of a connection that can replay signed or encrypted reasoning: the name of its
/// provider, which is what oi-kit's runner and [`responses_history`] keep such reasoning for, and
/// what each answer's inference says it came from. Opaque, made of the kind of provider, the
/// endpoint's name and the address it resolved to, so that two connections never share one (two
/// saved under one address, or one provider saved for two addresses) and one connection keeps
/// its own under whatever key it uses: nothing here is made of a key. `account` is what tells two
/// sign-ins of one endpoint apart.
pub(crate) fn responses_identity(kind: &str, endpoint: Option<&str>, address: &str, account: &[u8]) -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let input = serde_json::to_vec(&(kind, endpoint, address, account)).expect("strings serialize");
    format!("responses-{}", URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, &input).as_ref()))
}

/// A provider under the identity of its connection ([`responses_identity`]): signed reasoning
/// stays with that connection. Everything else is the provider's own, its models' knowledge by
/// its own name included.
pub(crate) struct Identified {
    inner: Arc<dyn Provider>,
    identity: String,
    /// The gateway can be behind the endpoint: calls of another connection or model go out under
    /// other names ([`call_ids`]).
    gateway: bool,
}

impl Identified {
    pub(crate) fn new(inner: Arc<dyn Provider>, identity: String) -> Self {
        Self { inner, identity, gateway: false }
    }

    fn gateway(inner: Arc<dyn Provider>, identity: String) -> Self {
        Self { inner, identity, gateway: true }
    }
}

#[async_trait]
impl Provider for Identified {
    fn get_name(&self) -> &str {
        &self.identity
    }

    fn provider_session_id(&self) -> Option<String> {
        self.inner.provider_session_id()
    }

    async fn resume(&self, session_id: &str) -> Result<(), ProviderError> {
        self.inner.resume(session_id).await
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        if !self.gateway {
            return self.inner.stream(model_config, system, messages, tools).await;
        }
        let named = |model| detached(messages, Asker::Conversation { provider: &self.identity, model });
        let sent = named(Some(&model_config.model_name));
        let answer = self.inner.stream(model_config, system, &sent, tools).await;
        if !answer.as_ref().is_err_and(|e| e.to_string().contains(crate::retry::STILL_ANSWERS)) {
            return answer;
        }
        // claude-workers up to 0.8.6 ends a run that waits for a stopped call only for a request that
        // names the call. Without the name, the conversation is refused until the run times out.
        let own = named(None);
        if own == sent {
            return answer;
        }
        self.inner.stream(model_config, system, &own, tools).await
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        self.inner.get_context_limit(model, override_limit).await
    }

    fn retry_config(&self) -> oi_kit_provider_types::retry::RetryConfig {
        self.inner.retry_config()
    }

    fn skip_canonical_filtering(&self) -> bool {
        self.inner.skip_canonical_filtering()
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.inner.fetch_supported_models().await
    }

    async fn fetch_model_info(&self, name: &str) -> Result<ModelInfo, ProviderError> {
        self.inner.fetch_model_info(name).await
    }

    async fn fetch_recommended_models(&self, toolshim: bool) -> Result<Vec<String>, ProviderError> {
        self.inner.fetch_recommended_models(toolshim).await
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        self.inner.refresh_credentials().await
    }
}

/// The agent runner also filters by provider name. Enforce the same boundary for direct callers.
fn responses_history<'a>(messages: &'a [Message], name: &str) -> Cow<'a, [Message]> {
    let foreign = |m: &Message| m.metadata.inference.as_ref().is_none_or(|i| i.provider != name);
    let reasoning = |c: &MessageContent| matches!(c, MessageContent::Thinking(_) | MessageContent::RedactedThinking(_));
    if !messages.iter().any(|m| foreign(m) && m.content.iter().any(reasoning)) {
        return Cow::Borrowed(messages);
    }
    let mut filtered = messages.to_vec();
    for message in filtered.iter_mut().filter(|m| foreign(m)) {
        message.content.retain(|c| !reasoning(c));
    }
    Cow::Owned(filtered)
}

/// A structured rejection of the prompt form sent to Responses.
pub fn refused_prompt_form(payload: &serde_json::Value, used_instructions: bool) -> bool {
    let error = payload.get("error").unwrap_or(payload);
    let param = error["param"].as_str();
    let code = error["code"].as_str();
    let message = error["message"].as_str().unwrap_or_default().to_ascii_lowercase();
    if used_instructions {
        return param == Some("instructions") && matches!(code, Some("unsupported_parameter" | "unknown_parameter"));
    }
    match param {
        Some("instructions") => code == Some("missing_required_parameter"),
        Some("input[0].role" | "input.0.role") if code.is_none() => true,
        Some("input[0].role" | "input.0.role" | "input[0]" | "input.0") => {
            matches!(code, Some("unsupported_value" | "invalid_value"))
                && (matches!(param, Some("input[0].role" | "input.0.role")) || message.contains("developer"))
        }
        None => matches!(
            message.trim_end_matches('.'),
            "the developer role is not supported by this model"
                | "developer messages are not supported with this model"
                | "unsupported role: developer"
        ),
        _ => false,
    }
}

#[cfg(test)]
#[test]
fn tools_that_require_an_instructions_property_do_not_trigger_a_fallback() {
    let error = json!({"error": {"param": "tools[0].parameters", "code": "invalid_function_parameters",
        "message": "Invalid schema: required must include instructions"}});
    assert!(!refused_prompt_form(&error, false));
}

/// The gateway keeps one process per conversation that sends this, so the history stays cached
/// from one user turn to the next: a Claude Code one (claude-workers #53), and a Codex one since
/// claude-workers #57, which resumes the conversation sent with it for 30 minutes. The gateway
/// ignores it for other models.
pub const SESSION_HEADER: &str = "model-gateway-session";

/// Asks the gateway for the usage of each answer of a Codex model: without it an answer that ends in
/// tool calls has zeros, and the turn's last answer the sum of them all (claude-workers #51).
pub const USAGE_HEADER: &str = "model-gateway-usage";

/// A session id as the gateway takes it: 1 to 128 of letters, digits, `.`, `_` and `-`.
pub fn session_value(id: &str) -> String {
    let v: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .take(128)
        .collect();
    if v.is_empty() { "native".into() } else { v }
}

/// A model call may take long: the gateway holds a Claude Code run behind it.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(600);

/// The address without a trailing `/` or `/v1`: the paths below add their own.
pub(crate) fn root(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string()
}

/// The name of the client of an Anthropic endpoint of the user's own: what oi-kit looks a model up by.
const ANTHROPIC_GATEWAY: &str = "gateway-anthropic";

/// The request field a faster version of a model is asked for with. Codex sends the id its model
/// list gives (`service_tier` of `ResponsesApiRequest`, codex-rs/codex-api/src/common.rs).
pub(crate) const SERVICE_TIER: &str = "service_tier";

/// `model` without the tier of a faster version: for a request Switch makes by itself through the
/// conversation's own client.
pub(crate) fn at_standard_speed(mut model: ModelConfig) -> ModelConfig {
    if let Some(params) = &mut model.request_params {
        params.remove(SERVICE_TIER);
    }
    model
}

/// The provider and the model settings every request of a session is made with.
pub struct Client {
    pub provider: Arc<dyn Provider>,
    pub model: ModelConfig,
}

pub fn build(config: &Config) -> anyhow::Result<Client> {
    build_with(config, None)
}

/// The client of conversation `session`: every request names it to the gateway, which keeps the
/// conversation's process (and its cache) while the history it is sent stays the same.
pub fn build_for_session(config: &Config, session: &str) -> anyhow::Result<Client> {
    build_with(config, Some(session))
}

fn build_with(config: &Config, session: Option<&str>) -> anyhow::Result<Client> {
    crate::runtime::install_crypto();
    if let Some(choice) = &config.provider {
        return crate::providers::build(config, choice, session);
    }
    let root = root(&config.base_url);
    let key = config.api_key.expose().to_string();
    let effort = config.effective_effort();
    let account: Vec<u8> = config.signed.as_ref().map_or_else(Vec::new, |signed| signed.registration.as_ref().to_vec());
    // Without it oi-kit puts a line of text in a picture's place. A model the catalogue does not
    // know gets the picture: the gateway's names often are not there, and its refusal says more
    // than an answer about a picture the model never saw.
    let pictures = config.supports_pictures();
    let mut model = ModelConfig::new(config.base_model())
        .with_context_limit(config.context_window.map(|w| w as usize))
        .with_vision_support(pictures);
    let provider: Arc<dyn Provider> = match config.format {
        Format::OpenAi => {
            let auth = if key.is_empty() { AuthMethod::NoAuth } else { AuthMethod::BearerToken(key) };
            let mut client = ApiClient::with_timeout_and_tls(format!("{root}/v1"), auth, READ_TIMEOUT, None)?
                .with_same_origin_redirects()?;
            if let Some(s) = session {
                client =
                    client.with_header(SESSION_HEADER, &session_value(s))?.with_header(USAGE_HEADER, "response")?;
            }
            // A path of its own, not oi-kit's default: with the default, model names like gpt-6
            // are sent to the Responses API, and the gateway's Chat Completions route is wanted (D10).
            if let Some(effort) = effort {
                model = model.with_merged_request_params(HashMap::from([(
                    "reasoning_effort".to_string(),
                    json!(effort.wire()),
                )]));
            }
            let inner = OpenAiProviderBuilder::new(guarded(config, client)?)
                .base_path("chat/completions")
                .name("gateway-openai")
                .build();
            Arc::new(Identified::gateway(
                Arc::new(OpenAiStream { inner: Arc::new(inner) }),
                responses_identity("chat-completions", config.endpoint_name.as_deref(), &root, &account),
            ))
        }
        Format::Responses => {
            let auth = match &config.signed {
                Some(signed) => AuthMethod::Custom(Box::new(crate::chatgpt::Auth(signed.clone()))),
                None if key.is_empty() => AuthMethod::NoAuth,
                None => AuthMethod::BearerToken(key),
            };
            let client = ApiClient::with_timeout_and_tls(format!("{root}/v1"), auth, READ_TIMEOUT, None)?
                .with_same_origin_redirects()?;
            let mut params = HashMap::from([("store".to_string(), json!(false))]);
            if let Some(effort) = effort {
                params.insert("reasoning_effort".to_string(), json!(effort.wire()));
            }
            if let Some((_, tier)) = config.split_version(&config.model) {
                params.insert(SERVICE_TIER.to_string(), json!(tier));
            }
            model = model.with_merged_request_params(params);
            let identity = responses_identity("responses", config.endpoint_name.as_deref(), &root, &account);
            let inner =
                OpenAiProviderBuilder::new(guarded(config, client)?).base_path("responses").name(identity).build();
            // A model the catalogue does not know takes pictures here too, as with a sign-in
            // (#175): the rule above is the session's for every format.
            let turn = session.and(config.chatgpt_turn.clone()).unwrap_or_default();
            Arc::new(signed_responses::Responses::new(
                format!("{root}/v1/responses"),
                Arc::new(inner),
                config,
                session,
                turn,
            )?)
        }
        Format::Anthropic => {
            let auth = if key.is_empty() {
                AuthMethod::NoAuth
            } else {
                AuthMethod::ApiKey { header_name: "x-api-key".into(), key }
            };
            let mut client = ApiClient::with_timeout_and_tls(root.clone(), auth, READ_TIMEOUT, None)?
                .with_same_origin_redirects()?
                .with_header("anthropic-version", ANTHROPIC_API_VERSION)?;
            if let Some(s) = session {
                client = client.with_header(SESSION_HEADER, &session_value(s))?;
            }
            // The effort goes as a declared request parameter: oi-kit sends its own only for models
            // its catalogue knows to reason, and the gateway's ids (`sonnet[1m]`) are often not there.
            // On Default no effort is named, so the provider applies its own. For a model the
            // catalogue knows, the formatter asks for thinking as that model takes it. A Claude
            // name it does not know is the gateway's (`sonnet[1m]`, `opus`), which runs thinking
            // off when a request names neither, so thinking is asked for. Any other unknown name
            // is sent nothing: a server may refuse the field.
            let gateways_own = crate::config::is_claude_model_name(&config.model)
                && maybe_get_canonical_model(ANTHROPIC_GATEWAY, &config.model).is_none();
            let field = match effort {
                Some(effort) => Some(("output_config", json!({ "effort": effort.wire() }))),
                None => gateways_own.then(|| ("thinking", json!({ "type": "adaptive", "display": "summarized" }))),
            };
            let mut info = ModelInfo::new(&config.model);
            info.context_limit = config.context_window.map(|w| w as usize);
            info.request_params = field.map(|(name, value)| HashMap::from([(name.to_string(), value)]));
            model = model.with_max_tokens(Some(if session.is_some() { answer_limit(config) } else { MIN_MAX_TOKENS }));
            Arc::new(Identified::gateway(
                Arc::new(
                    AnthropicProviderBuilder::new(guarded(config, client)?)
                        .name(ANTHROPIC_GATEWAY)
                        .custom_models(Some(vec![info]))
                        .build(),
                ),
                responses_identity("anthropic", config.endpoint_name.as_deref(), &root, &account),
            ))
        }
    };
    Ok(Client { provider: crate::providers::redacted(provider, config.api_key.clone()), model })
}

/// Where a client made on its own may follow a redirect to: inside the origin of `address` (of
/// the request itself when none is given), never to another: the key, or the conversation,
/// stays where it was sent. With the session's request guard set, nowhere, and nothing is tried
/// again on its own, so every request sent is one the guard allowed.
pub(crate) fn redirects(address: Option<&str>, guarded: bool) -> reqwest::redirect::Policy {
    if guarded {
        return reqwest::redirect::Policy::none();
    }
    let fixed = address.and_then(|address| url::Url::parse(address).ok()).map(|url| url.origin());
    reqwest::redirect::Policy::custom(move |attempt| {
        let own = fixed.clone().or_else(|| attempt.previous().first().map(url::Url::origin));
        match own {
            _ if attempt.previous().len() >= 10 => attempt.error("too many redirects"),
            Some(own) if attempt.url().origin() == own => attempt.follow(),
            _ => attempt.error("the provider redirected to another address"),
        }
    })
}

/// The session's [`Config::request_guard`], to ask before a request goes out where no
/// [`ApiClient`] carries it (a provider that makes its own connection).
pub(crate) fn guard(config: &Config) -> Option<Arc<dyn Fn() -> anyhow::Result<()> + Send + Sync>> {
    config.request_guard.as_ref().map(|g| g.0.clone())
}

/// `client` with the session's [`Config::request_guard`] asked before every request it sends,
/// each of oi-kit's own tries of a failed one included: a refused one is never sent. `then` is the
/// client's own decorator (the test's reroute); it runs after the guard, on the same request.
/// Every path that makes a client goes through here ([`crate::providers`] too).
pub(crate) fn asking(
    config: &Config,
    client: ApiClient,
    then: Option<RequestBuilderDecorator>,
) -> anyhow::Result<ApiClient> {
    let Some(guard) = guard(config) else {
        return Ok(match then {
            Some(then) => client.with_request_builder(then),
            None => client,
        });
    };
    // oi-kit decorates the request before reqwest handles redirects. Bind it to a transport
    // that makes one attempt, keeping the provider's default headers and timeouts.
    let mut headers = reqwest::header::HeaderMap::new();
    for name in [SESSION_HEADER, USAGE_HEADER, "anthropic-version"] {
        if let Some(value) = client.default_header(name) {
            headers.insert(name, value.parse()?);
        }
    }
    let transport = reqwest::Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS))
        .read_timeout(client.timeout())
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()?;
    let through = move |request: reqwest::RequestBuilder| -> anyhow::Result<reqwest::RequestBuilder> {
        let request = request.build()?;
        guard()?;
        Ok(reqwest::RequestBuilder::from_parts(transport.clone(), request))
    };
    let decorator: RequestBuilderDecorator = match then {
        None => Arc::new(through),
        Some(then) => Arc::new(move |request| then(through(request)?)),
    };
    Ok(client.with_request_builder(decorator))
}

fn guarded(config: &Config, client: ApiClient) -> anyhow::Result<ApiClient> {
    asking(config, client, None)
}

/// Leave at least another sixth of a small window for tool output
/// when the mid-turn point is at half the window. The window is the one
/// Settings gives the model, else oi-kit's catalogue's, else the 64,000
/// of a window not known.
pub(crate) fn answer_limit(config: &Config) -> i32 {
    let window = config.context_window.or_else(|| crate::probe::catalogue_window(config));
    (crate::config::effective_window(window) / 3).clamp(1, MIN_MAX_TOKENS as u64) as i32
}

struct OpenAiStream {
    inner: Arc<dyn Provider>,
}

#[async_trait]
impl Provider for OpenAiStream {
    fn get_name(&self) -> &str {
        self.inner.get_name()
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let mut id = None;
        let stream = self.inner.stream(model_config, system, messages, tools).await?;
        // Give a Chat Completions response one id before oi-kit emits or stores its pieces.
        Ok(Box::pin(stream.map(move |result| {
            result.map(|(mut message, usage)| {
                if let Some(m) = &mut message
                    && m.role == rmcp::model::Role::Assistant
                {
                    let id = id.get_or_insert_with(|| {
                        m.id.take()
                            .filter(|id| !id.is_empty())
                            .unwrap_or_else(|| format!("msg_{}", uuid::Uuid::new_v4()))
                    });
                    m.id = Some(id.clone());
                }
                (message, usage)
            })
        })))
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        self.inner.get_context_limit(model, override_limit).await
    }

    fn retry_config(&self) -> oi_kit_provider_types::retry::RetryConfig {
        self.inner.retry_config()
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.inner.fetch_supported_models().await
    }
}

#[cfg(test)]
mod tests {
    use super::{root, session_value};

    #[test]
    fn a_session_id_is_made_what_the_gateway_takes() {
        assert_eq!(session_value("ses_01HDG.v-1"), "ses_01HDG.v-1");
        assert_eq!(session_value("a b/c"), "a-b-c");
        assert_eq!(session_value(&"x".repeat(200)).len(), 128);
        assert_eq!(session_value(""), "native");
    }

    #[test]
    fn the_root_drops_a_trailing_slash_and_v1() {
        assert_eq!(root("http://gw:8080/v1/"), "http://gw:8080");
        assert_eq!(root("http://gw:8080/v1"), "http://gw:8080");
        assert_eq!(root("http://gw:8080/"), "http://gw:8080");
        assert_eq!(root("https://gw.example/api"), "https://gw.example/api");
    }

    /// The identity is the connection's: two names under one address, one name under two
    /// addresses and two kinds of provider are told apart, and one connection keeps its own.
    #[test]
    fn the_identity_is_made_of_the_provider_the_name_and_the_address() {
        use super::responses_identity;
        let identity = |kind: &str, name: Option<&str>, address: &str| responses_identity(kind, name, address, &[]);
        let mine = identity("responses", Some("first"), "https://fixture.example");
        assert_eq!(mine, identity("responses", Some("first"), "https://fixture.example"));
        assert_ne!(mine, identity("responses", Some("second"), "https://fixture.example"), "two names");
        assert_ne!(mine, identity("responses", Some("first"), "https://other.example"), "two addresses");
        assert_ne!(mine, identity("anthropic", Some("first"), "https://fixture.example"), "two providers");
        assert_ne!(
            mine,
            responses_identity("responses", Some("first"), "https://fixture.example", b"account"),
            "two accounts"
        );
        for part in ["first", "fixture", "other"] {
            assert!(!mine.contains(part), "{part} can be read of {mine}");
        }
    }

    #[test]
    fn old_responses_reasoning_is_left_out_and_visible_text_is_kept() {
        use super::{Config, Format, Message, MessageContent, responses_history, responses_identity};
        use crate::Secret;
        use oi_kit_provider_types::conversation::message::InferenceMetadata;
        let config = Config::new(Format::Responses, "https://fixture.example/v1", Secret::new("fixture-key"), "gpt-6");
        let name = responses_identity("responses", config.endpoint_name.as_deref(), "https://fixture.example", &[]);
        let old = Message::assistant()
            .with_text("Visible fixture.")
            .with_content(MessageContent::thinking("Fixture summary.", "fixture-encrypted"))
            .with_inference(InferenceMetadata {
                provider: "chatgpt-responses".into(),
                requested_model: "gpt-6".into(),
                resolved_model: None,
                provider_session_id: None,
            });
        let messages = [old];
        let kept = responses_history(&messages, &name);
        assert_eq!(kept[0].as_concat_text(), "Visible fixture.");
        assert_eq!(kept[0].content.len(), 1);
        assert_eq!(messages[0].content.len(), 2);
    }
}
