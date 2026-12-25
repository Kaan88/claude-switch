//! oi-kit's client for a provider of the list, made from what the user entered and nothing else.
//!
//! - No client reads the environment, a config file or a keyring: the definitions' variables are
//!   filled in by [`Preset::address`], the key comes from the caller, and Databricks gets its token
//!   as it is (no OAuth, no refresh hook).
//! - The key stays at the address shown: a redirect to another origin is an error, not followed.
//!   reqwest drops `Authorization` on such a redirect but not `x-api-key` or `x-goog-api-key`.
//! - None of the gateway's own header or values go out ([`crate::provider`] adds those only for
//!   the user's own endpoints). The session's request guard is asked before every request, as
//!   for those.

use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use futures::StreamExt;
use oi_kit_provider_types::base::MessageStream;
use oi_kit_provider_types::base::ModelInfo;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_provider_types::retry::RetryConfig;
use oi_kit_provider_types::thinking::ThinkingEffort;
use oi_kit_providers::anthropic::{ANTHROPIC_API_VERSION, AnthropicFormatOptions, AnthropicProviderBuilder};
use oi_kit_providers::api_client::{ApiClient, AuthMethod, RequestBuilderDecorator};
use oi_kit_providers::azure_foundry::{AzureFoundryProvider, EndpointKind, endpoint_kind};
use oi_kit_providers::base::Provider;
use oi_kit_providers::databricks::DatabricksProvider;
use oi_kit_providers::databricks_auth::DatabricksAuth;
use oi_kit_providers::databricks_v2::DatabricksV2Provider;
use oi_kit_providers::declarative::{KeyResolver, ProviderEngine};
use oi_kit_providers::google::GoogleProvider;
use oi_kit_providers::ollama::{OllamaOptions, OllamaProviderBuilder};
use oi_kit_providers::openai::OpenAiProviderBuilder;
use oi_kit_providers::openrouter::OpenRouterProvider;
use oi_kit_providers::snowflake::SnowflakeProvider;
use oi_kit_providers::{anthropic, ollama, openai};
use rmcp::model::Tool;

use super::{API_VERSION, Choice, Family, Key, Preset};
use crate::config::{Config, Effort, MIN_MAX_TOKENS, Secret};
use crate::provider::{Client, READ_TIMEOUT};

/// The answer's limit for a model nobody has data on, where the format must name one (oi-kit
/// would say 4096, which cuts a long file short).
const UNKNOWN_MAX_TOKENS: i32 = 8_192;

/// Read the model inventory without turning a fallback into a reported window.
pub(super) async fn inventory(config: &Config, preset: &Preset) -> Result<serde_json::Value> {
    let choice = config.provider.as_ref().ok_or_else(|| anyhow!("No provider selected"))?;
    let address = preset.address(&choice.values).map_err(|why| anyhow!(why))?;
    let url = url::Url::parse(&address)?;
    let path = match preset.family {
        Family::OpenRouter => "api/v1/models".to_owned(),
        _ => {
            let chat = preset
                .definition
                .as_ref()
                .and_then(|d| d.base_path.clone())
                .unwrap_or_else(|| openai::derive_base_path(url.path()));
            chat.trim_start_matches('/')
                .strip_suffix("chat/completions")
                .map_or_else(|| "v1/models".to_owned(), |prefix| format!("{prefix}models"))
        }
    };
    let key = config.api_key.expose();
    let auth = if key.is_empty() { AuthMethod::NoAuth } else { AuthMethod::BearerToken(key.to_owned()) };
    let mut client = ApiClient::with_timeout_and_tls(
        url[..url::Position::BeforePath].to_owned(),
        auth,
        std::time::Duration::from_secs(6),
        None,
    )?
    .with_same_origin_redirects()?;
    for (name, value) in &preset.headers {
        client = client.with_header(name, value)?;
    }
    if let Some(reroute) = rerouted(config) {
        client = client.with_request_builder(reroute);
    }
    Ok(client.request(&path).response_get().await?.error_for_status()?.json().await?)
}

/// The client of `choice` for `config`'s model; `session` is the conversation's id, for the
/// providers that take one.
pub(crate) fn build(config: &Config, choice: &Choice, session: Option<&str>) -> Result<Client> {
    build_inner(config, choice, session, false)
}

/// Like [`build`], configured for model-list probing so static catalogue fallbacks inside oi-kit
/// can be distinguished from live inventory responses.
pub(crate) fn build_for_models(config: &Config, choice: &Choice) -> Result<Client> {
    build_inner(config, choice, None, true)
}

fn build_inner(config: &Config, choice: &Choice, session: Option<&str>, detect_fallback: bool) -> Result<Client> {
    let preset = super::find(&choice.id)
        .ok_or_else(|| anyhow!("This version of Claude Switch does not know the provider {}.", choice.id))?;
    let address = preset.address(&choice.values).map_err(|why| anyhow!(why))?;
    if preset.key == Key::Needed && config.api_key.is_empty() {
        bail!("No API key is saved for {}.", preset.name);
    }
    let inner = connect(config, preset, choice, &address, session, detect_fallback)?;
    let model = model(config, preset);
    // Named by its connection, whatever client it has: signed reasoning stays with that one.
    let named = Arc::new(crate::provider::Identified::new(
        inner,
        crate::provider::responses_identity(&preset.id, config.endpoint_name.as_deref(), &address, &[]),
    ));
    Ok(Client { provider: redacted(named, config.api_key.clone()), model })
}

pub(crate) fn redacted(inner: Arc<dyn Provider>, key: Secret) -> Arc<dyn Provider> {
    Arc::new(Outside { inner, key })
}

fn model(config: &Config, preset: &Preset) -> ModelConfig {
    let mut model = ModelConfig::new(&config.model).with_context_limit(config.context_window.map(|w| w as usize));
    if preset.family == Family::Azure {
        // Azure uses deployment names verbatim, even when they end in an effort level.
        model.model_name.clone_from(&config.model);
    }
    for name in preset.catalogues() {
        model = model.with_canonical_limits(name);
    }
    // The catalogue's limit, at most what the gateway is asked for: some providers count the
    // whole of it against the account before the answer starts.
    let known = model.max_tokens.or_else(|| preset.max_tokens.get(&config.model).copied());
    let must_name = matches!(
        preset.family,
        Family::Anthropic
            | Family::AnthropicOwn
            | Family::Google
            | Family::Snowflake
            | Family::Databricks
            | Family::DatabricksGateway
    );
    model.max_tokens = known.map(|n| n.min(MIN_MAX_TOKENS)).or(must_name.then_some(UNKNOWN_MAX_TOKENS));
    // oi-kit sends an explicit effort as each provider takes it, and only to models that reason.
    // On Default (`config.effort == None`) none is set (a level in the model id apart), so the
    // provider applies its own.
    let to_thinking = |e: Effort| match e {
        Effort::Low => ThinkingEffort::Low,
        Effort::Medium => ThinkingEffort::Medium,
        Effort::High => ThinkingEffort::High,
        Effort::XHigh | Effort::Max => ThinkingEffort::Max,
    };
    if let Some(effort) = config.effort {
        model = model.with_thinking_effort(to_thinking(effort));
    }
    let pictures = config
        .model_images
        .get(&config.model)
        .copied()
        .or_else(|| crate::probe::picture_support(&preset.id, &config.model, false))
        .unwrap_or(false);
    model.with_vision_support(pictures)
}

/// Gives a definition's client the key the user entered, whatever variable it asks for.
struct Entered(String);

#[derive(Debug)]
struct NoKey;
impl std::fmt::Display for NoKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no key was entered")
    }
}
impl std::error::Error for NoKey {}

impl KeyResolver for Entered {
    type Error = NoKey;
    fn resolve_key(&self, _: &str) -> Result<String, NoKey> {
        if self.0.is_empty() { Err(NoKey) } else { Ok(self.0.clone()) }
    }
}

fn connect(
    config: &Config,
    preset: &Preset,
    choice: &Choice,
    address: &str,
    session: Option<&str>,
    detect_fallback: bool,
) -> Result<Arc<dyn Provider>> {
    let key = config.api_key.expose().to_owned();
    // What every client made here has: the session's guard asks before every request, as for an
    // endpoint of the user's own.
    let finish = |client: ApiClient| -> Result<ApiClient> {
        let mut client = client.with_same_origin_redirects()?;
        if let (Some(name), Some(id)) = (&preset.session_header, session) {
            client = client.with_header(name, id)?;
        }
        crate::provider::asking(config, client, rerouted(config))
    };
    if let Some(definition) = &preset.definition {
        let mut d = definition.clone();
        d.base_url = address.to_owned();
        d.env_vars = None;
        d.timeout_seconds = d.timeout_seconds.or(Some(READ_TIMEOUT.as_secs()));
        if detect_fallback && d.dynamic_models != Some(false) && !d.models.is_empty() {
            let mut sentinel = d.models[0].clone();
            sentinel.name = super::models::FALLBACK_SENTINEL.to_owned();
            d.models = vec![sentinel];
        }
        if let Some(stream) = preset.fields.iter().find(|f| f.switch) {
            d.supports_streaming = Some(preset.value(&choice.values, stream) == "true");
        }
        let key = Entered(key);
        return Ok(match d.engine {
            ProviderEngine::OpenAI => {
                Arc::new(openai::from_declarative_config(d, None, key)?.try_map_api_client(finish)?.build())
            }
            ProviderEngine::Anthropic => {
                Arc::new(anthropic::from_declarative_config(d, None, key)?.try_map_api_client(finish)?.build())
            }
            ProviderEngine::Ollama => Arc::new(
                ollama::from_declarative_config(d, None, key)?
                    .try_map_api_client(finish)?
                    .options(ollama_options(config))
                    .build(),
            ),
        });
    }
    let plain =
        |auth: AuthMethod| finish(ApiClient::with_timeout_and_tls(address.to_owned(), auth, READ_TIMEOUT, None)?);
    let header = |name: &str| AuthMethod::ApiKey { header_name: name.to_owned(), key: key.clone() };
    Ok(match preset.family {
        Family::OpenAi | Family::OpenAiOwn => Arc::new(
            OpenAiProviderBuilder::new(plain(AuthMethod::BearerToken(key))?)
                .name(&preset.id)
                .native_openai(preset.family == Family::OpenAiOwn)
                .build(),
        ),
        Family::Anthropic | Family::AnthropicOwn => Arc::new(
            AnthropicProviderBuilder::new(
                plain(header("x-api-key"))?.with_header("anthropic-version", ANTHROPIC_API_VERSION)?,
            )
            .name(&preset.id)
            .format_options(AnthropicFormatOptions::native())
            .build(),
        ),
        Family::Ollama => {
            Arc::new(OllamaProviderBuilder::new(plain(AuthMethod::NoAuth)?).options(ollama_options(config)).build())
        }
        Family::OpenRouter => Arc::new(OpenRouterProvider::new(plain(AuthMethod::BearerToken(key))?, None, None)),
        Family::Google => {
            Arc::new(GoogleProvider::new(address.to_owned(), key, None, Some(own_client(config, address)?), None)?)
        }
        Family::Azure => {
            let version = preset.value_of(&choice.values, API_VERSION);
            // A serverless deployment's own address takes the key as a bearer token and serves one
            // model; a resource or project takes it in a header (and oi-kit follows no redirect
            // away from it).
            let serverless = endpoint_kind(address) == EndpointKind::Maas;
            if serverless && config.model.is_empty() {
                bail!("Type the deployment's name under Models by name.");
            }
            let auth = || if serverless { AuthMethod::BearerToken(key.clone()) } else { header("api-key") };
            Arc::new(AzureFoundryProvider::create(
                address.to_owned(),
                (!version.is_empty()).then(|| version.to_owned()),
                Some(config.model.clone()),
                auth(),
                auth(),
                header("x-api-key"),
                auth(),
                None,
                decorated(config),
            )?)
        }
        Family::Databricks => Arc::new(DatabricksProvider::new(
            address.to_owned(),
            DatabricksAuth::token(key),
            RetryConfig::default(),
            None,
            None,
            None,
            Some(own_client(config, address)?),
            None,
            None,
            None,
        )?),
        Family::DatabricksGateway => Arc::new(DatabricksV2Provider::new(
            address.to_owned(),
            DatabricksAuth::token(key),
            RetryConfig::default(),
            None,
            None,
            None,
            Some(own_client(config, address)?),
            None,
        )?),
        Family::Snowflake => {
            Arc::new(SnowflakeProvider::new(address.to_owned(), key, None, Some(own_client(config, address)?))?)
        }
    })
}

/// A window the user typed is asked of the server too: Ollama otherwise runs the model with its
/// own, often much smaller, and cuts the conversation without a word.
fn ollama_options(config: &Config) -> OllamaOptions {
    OllamaOptions { input_limit: config.context_window.map(|w| w as usize), ..OllamaOptions::default() }
}

/// For the clients that make their connection themselves: each request goes out over one of ours,
/// which follows no redirect to another origin.
fn own_client(config: &Config, address: &str) -> Result<RequestBuilderDecorator> {
    let guarded = crate::provider::guard(config).is_some();
    let builder = reqwest::Client::builder()
        .user_agent("claude-switch")
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(READ_TIMEOUT)
        .redirect(crate::provider::redirects(Some(address), guarded));
    // Under a guard every request sent is one the guard allowed: none is tried again unseen.
    let client = if guarded { builder.retry(reqwest::retry::never()) } else { builder }.build()?;
    let then = rerouted(config);
    let guard = crate::provider::guard(config);
    Ok(Arc::new(move |request: reqwest::RequestBuilder| {
        if let Some(guard) = &guard {
            guard()?;
        }
        let (_, request) = request.build_split();
        let request = reqwest::RequestBuilder::from_parts(client.clone(), request?);
        match &then {
            Some(reroute) => reroute(request),
            None => Ok(request),
        }
    }))
}

/// What a client that takes a decorator gets: the session's guard, then in tests the reroute.
fn decorated(config: &Config) -> Option<RequestBuilderDecorator> {
    let guard = crate::provider::guard(config);
    let reroute = rerouted(config);
    match (guard, reroute) {
        (None, None) => None,
        (guard, reroute) => Some(Arc::new(move |request: reqwest::RequestBuilder| {
            if let Some(guard) = &guard {
                guard()?;
            }
            match &reroute {
                Some(reroute) => reroute(request),
                None => Ok(request),
            }
        })),
    }
}

/// In tests, every request goes to the fake server, its real address in `x-asked-for`.
#[cfg(any(test, feature = "fake"))]
fn rerouted(config: &Config) -> Option<RequestBuilderDecorator> {
    let to = url::Url::parse(config.reroute.as_deref()?).expect("the fake server's address");
    Some(Arc::new(move |request: reqwest::RequestBuilder| {
        let (client, request) = request.build_split();
        let mut request = request?;
        let asked = request.url().to_string();
        let url = request.url_mut();
        let fits = url.set_scheme(to.scheme()).is_ok()
            && url.set_host(to.host_str()).is_ok()
            && url.set_port(to.port()).is_ok();
        assert!(fits, "{asked} cannot be sent to the fake server");
        request.headers_mut().insert("x-asked-for", asked.parse()?);
        Ok(reqwest::RequestBuilder::from_parts(client, request))
    }))
}

#[cfg(not(any(test, feature = "fake")))]
fn rerouted(_: &Config) -> Option<RequestBuilderDecorator> {
    None
}

/// A provider outside: what it answers may repeat the key, which no error shown or kept may hold.
struct Outside {
    inner: Arc<dyn Provider>,
    key: Secret,
}

fn clean(key: &Secret, mut error: ProviderError) -> ProviderError {
    if let Some(text) = error.details_mut() {
        *text = crate::probe::redact(key.expose(), text);
    }
    error
}

#[async_trait]
impl Provider for Outside {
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
        let told;
        let messages = if model_config.supports_vision == Some(false) {
            told = crate::pictures::without_pictures(messages);
            &told
        } else {
            messages
        };
        let stream = self.inner.stream(model_config, system, messages, tools).await;
        let stream = stream.map_err(|e| clean(&self.key, e))?;
        let key = self.key.clone();
        Ok(Box::pin(stream.map(move |item| item.map_err(|e| clean(&key, e)))))
    }

    async fn get_context_limit(&self, model: &str, override_limit: Option<usize>) -> usize {
        self.inner.get_context_limit(model, override_limit).await
    }

    /// A ChatGPT sign-in's provider refreshes its token here; the rest say they cannot, as before.
    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        self.inner.refresh_credentials().await
    }

    fn retry_config(&self) -> RetryConfig {
        self.inner.retry_config()
    }

    fn skip_canonical_filtering(&self) -> bool {
        self.inner.skip_canonical_filtering()
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        self.inner.fetch_supported_models().await.map_err(|e| clean(&self.key, e))
    }

    async fn fetch_model_info(&self, name: &str) -> Result<ModelInfo, ProviderError> {
        self.inner.fetch_model_info(name).await.map_err(|e| clean(&self.key, e))
    }

    async fn fetch_recommended_models(&self, toolshim: bool) -> Result<Vec<String>, ProviderError> {
        self.inner.fetch_recommended_models(toolshim).await.map_err(|e| clean(&self.key, e))
    }
}
