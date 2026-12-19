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

use crate::config::{Config, Format, MIN_MAX_TOKENS};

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
            let client = ApiClient::with_timeout_and_tls(format!("{root}/v1"), auth, READ_TIMEOUT, None)?;
            // A path of its own, not oi-kit's default: with the default, model names like gpt-6
            // are sent to the Responses API, and the gateway's Chat Completions route is wanted (D10).
            model = model.with_merged_request_params(HashMap::from([("reasoning_effort".to_string(), json!(effort))]));
            Arc::new(OpenAiProviderBuilder::new(client).base_path("chat/completions").name("gateway-openai").build())
        }
        Format::Anthropic => {
            let auth = if key.is_empty() {
                AuthMethod::NoAuth
            } else {
                AuthMethod::ApiKey { header_name: "x-api-key".into(), key }
            };
            let client = ApiClient::with_timeout_and_tls(root, auth, READ_TIMEOUT, None)?
                .with_header("anthropic-version", ANTHROPIC_API_VERSION)?;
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

#[cfg(test)]
mod tests {
    use super::root;

    #[test]
    fn the_root_drops_a_trailing_slash_and_v1() {
        assert_eq!(root("http://gw:8080/v1/"), "http://gw:8080");
        assert_eq!(root("http://gw:8080/v1"), "http://gw:8080");
        assert_eq!(root("http://gw:8080/"), "http://gw:8080");
        assert_eq!(root("https://gw.example/api"), "https://gw.example/api");
    }
}
