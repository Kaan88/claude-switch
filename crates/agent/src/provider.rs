//! The model client for a [`Config`]: one of oi-kit's two providers against the gateway's address.

use std::borrow::Cow;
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
use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::errors::ProviderError;
use rmcp::model::Tool;

use crate::config::{Config, Format, MIN_MAX_TOKENS};

mod signed_responses;
pub(crate) use signed_responses::TurnRouting;

fn responses_identity(config: &Config, root: &str) -> String {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let (kind, account) = match &config.signed {
        Some(signed) => ("chatgpt", URL_SAFE_NO_PAD.encode(signed.registration.as_ref())),
        None => ("key", config.api_key.expose().to_owned()),
    };
    let input = serde_json::to_vec(&(root, &config.endpoint_name, kind, account)).expect("strings serialize");
    format!("responses-{}", URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, &input).as_ref()))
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
    build_with(config, Some(session))
}

fn build_with(config: &Config, session: Option<&str>) -> anyhow::Result<Client> {
    crate::runtime::install_crypto();
    let root = root(&config.base_url);
    let key = config.api_key.expose().to_string();
    let effort = config.effort.wire();
    let mut model = ModelConfig::new(&config.model)
        .with_context_limit(config.context_window.map(|w| w as usize))
        .with_vision_support(false);
    let provider: Arc<dyn Provider> = match config.format {
        Format::OpenAi => {
            let auth = if key.is_empty() { AuthMethod::NoAuth } else { AuthMethod::BearerToken(key) };
            let mut client = ApiClient::with_timeout_and_tls(format!("{root}/v1"), auth, READ_TIMEOUT, None)?;
            if let Some(s) = session {
                client = client.with_header(SESSION_HEADER, &session_value(s))?;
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
            let identity = responses_identity(config, &root);
            let inner = OpenAiProviderBuilder::new(client).base_path("responses").name(identity).build();
            let instructions = OpenAiStream { inner: Arc::new(inner), responses: true };
            match &config.signed {
                Some(signed) => {
                    model = model.with_vision_support(
                        crate::probe::takes_pictures(Format::Responses, &config.model).unwrap_or(true),
                    );
                    let turn = session.and(config.chatgpt_turn.clone()).unwrap_or_default();
                    Arc::new(signed_responses::SignedResponses::new(
                        format!("{root}/v1/responses"),
                        instructions,
                        signed.clone(),
                        session,
                        turn,
                    )?)
                }
                None => Arc::new(instructions),
            }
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
                client = client.with_header(SESSION_HEADER, &session_value(s))?;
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
    Ok(Client { provider, model })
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
            // ChatGPT sign-in takes the system prompt as instructions.
            let config = if system.is_empty() {
                model_config.clone()
            } else {
                model_config
                    .clone()
                    .with_merged_request_params(HashMap::from([("instructions".to_string(), json!(system))]))
            };
            let messages = responses_history(messages, self.get_name());
            return self.inner.stream(&config, "", &messages, tools).await;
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

    #[test]
    fn old_responses_reasoning_is_left_out_and_visible_text_is_kept() {
        use super::{Config, Format, Message, MessageContent, responses_history, responses_identity};
        use crate::Secret;
        use oi_kit_provider_types::conversation::message::InferenceMetadata;
        let mut config =
            Config::new(Format::Responses, "https://fixture.example/v1", Secret::new("fixture-key"), "gpt-6");
        config.endpoint_name = Some("first".into());
        let name = responses_identity(&config, "https://fixture.example");
        config.endpoint_name = Some("second".into());
        assert_ne!(responses_identity(&config, "https://fixture.example"), name);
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
