//! The model client for a [`Config`]: one of oi-kit's two providers against the gateway's address.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use oi_kit_provider_types::base::ModelInfo;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_providers::anthropic::{ANTHROPIC_API_VERSION, AnthropicProviderBuilder};
use oi_kit_providers::api_client::{ApiClient, AuthMethod};
use oi_kit_providers::base::Provider;
use oi_kit_providers::openai::OpenAiProviderBuilder;
use serde_json::json;

use async_trait::async_trait;
use futures::StreamExt as _;
use oi_kit_provider_types::base::MessageStream;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::errors::ProviderError;
use rmcp::model::Tool;

use crate::config::{Config, Format, MIN_MAX_TOKENS};

/// The gateway keeps one process per conversation that sends this, so the history stays cached
/// from one user turn to the next: a Claude Code one (claude-workers #53), and a Codex one since
/// claude-workers #57, which resumes the conversation sent with it for 30 minutes. The gateway
/// ignores it for other models.
pub const SESSION_HEADER: &str = "model-gateway-session";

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
const READ_TIMEOUT: Duration = Duration::from_secs(600);

/// The address without a trailing `/` or `/v1`: the paths below add their own.
pub(crate) fn root(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string()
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
    build_with(config, Some(&session_value(session)))
}

fn build_with(config: &Config, session: Option<&str>) -> anyhow::Result<Client> {
    crate::runtime::install_crypto();
    let root = root(&config.base_url);
    let key = config.api_key.expose().to_string();
    let effort = config.effort.wire();
    let vision = crate::probe::takes_pictures(config.format, &config.model);
    let mut model = ModelConfig::new(&config.model)
        .with_context_limit(config.context_window.map(|w| w as usize))
        .with_vision_support(vision.unwrap_or(true));
    let provider: Arc<dyn Provider> = match config.format {
        Format::OpenAi => {
            let auth = if key.is_empty() { AuthMethod::NoAuth } else { AuthMethod::BearerToken(key) };
            let mut client = ApiClient::with_timeout_and_tls(format!("{root}/v1"), auth, READ_TIMEOUT, None)?;
            if let Some(s) = session {
                client = client.with_header(SESSION_HEADER, s)?;
            }
            // A path of its own, not oi-kit's default: with the default, model names like gpt-6
            // are sent to the Responses API, and the gateway's Chat Completions route is wanted (D10).
            model = model.with_merged_request_params(HashMap::from([("reasoning_effort".to_string(), json!(effort))]));
            let inner = OpenAiProviderBuilder::new(client).base_path("chat/completions").name("gateway-openai").build();
            Arc::new(OpenAiStream { inner: Arc::new(inner), responses: false })
        }
        Format::Responses => {
            let auth = match &config.signed {
                Some(signed) => AuthMethod::Custom(Box::new(crate::chatgpt::Auth(signed.clone()))),
                None if key.is_empty() => AuthMethod::NoAuth,
                None => AuthMethod::BearerToken(key),
            };
            let client = ApiClient::with_timeout_and_tls(format!("{root}/v1"), auth, READ_TIMEOUT, None)?;
            model = model.with_merged_request_params(HashMap::from([
                ("reasoning_effort".to_string(), json!(effort)),
                ("store".to_string(), json!(false)),
            ]));
            let inner = OpenAiProviderBuilder::new(client).base_path("responses").name("chatgpt-responses").build();
            Arc::new(OpenAiStream { inner: Arc::new(inner), responses: true })
        }
        Format::Anthropic => {
            let auth = if key.is_empty() {
                AuthMethod::NoAuth
            } else {
                AuthMethod::ApiKey { header_name: "x-api-key".into(), key }
            };
            let mut client = ApiClient::with_timeout_and_tls(root, auth, READ_TIMEOUT, None)?
                .with_header("anthropic-version", ANTHROPIC_API_VERSION)?;
            if let Some(s) = session {
                client = client.with_header(SESSION_HEADER, s)?;
            }
            // The effort goes as a declared request parameter: oi-kit sends its own only for models
            // its catalogue knows to reason, and the gateway's ids (`sonnet[1m]`) are often not there.
            let mut info = ModelInfo::new(&config.model);
            info.context_limit = config.context_window.map(|w| w as usize);
            info.request_params = Some(HashMap::from([("output_config".to_string(), json!({ "effort": effort }))]));
            model = model.with_max_tokens(Some(MIN_MAX_TOKENS));
            Arc::new(
                AnthropicProviderBuilder::new(client).name("gateway-anthropic").custom_models(Some(vec![info])).build(),
            )
        }
    };
    let provider = Arc::new(RequestView { inner: provider, vision });
    Ok(Client { provider, model })
}

/// Project request-only details while keeping the conversation and its pictures intact.
struct RequestView {
    inner: Arc<dyn Provider>,
    vision: Option<bool>,
}

#[async_trait]
impl Provider for RequestView {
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
        let projected;
        let messages = if self.vision != Some(true) {
            projected = crate::pictures::without_pictures(messages, self.vision.is_none());
            &projected
        } else {
            messages
        };
        self.inner.stream(model_config, system, messages, tools).await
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

struct OpenAiStream {
    inner: Arc<dyn Provider>,
    responses: bool,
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
        if self.responses {
            let config = if system.is_empty() {
                model_config.clone()
            } else {
                model_config
                    .clone()
                    .with_merged_request_params(HashMap::from([("instructions".to_string(), json!(system))]))
            };
            return self.inner.stream(&config, "", messages, tools).await;
        }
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
}
