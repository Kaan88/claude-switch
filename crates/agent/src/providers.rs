//! Every model provider oi-kit brings, as a list Settings can show and a session can run on.
//!
//! The presets are oi-kit's own definitions (`fixed_provider_configs`), read at run time, so the
//! list follows the pinned version; the providers with a client of their own (Google, Azure,
//! Databricks, Snowflake, OpenRouter, Ollama) and the two first-party APIs are described here.
//! oi-kit fills a definition's `${VARIABLE}`s from the process's environment by itself
//! (`declarative::from_json`); Switch never calls that. [`Preset::address`] fills them from what
//! the user typed, so nothing the user did not enter is read or sent.
//!
//! Left out: live voice (no chat) and local inference (a large native build).
//!
//! A preset is named by its definition's `name`, which oi-kit's clients also go by for the
//! provider's own ways, such as `max_tokens` in place of `max_completion_tokens`.

mod client;
pub(crate) use client::redacted;
mod models;

use std::collections::HashMap;
use std::sync::LazyLock;

use oi_kit_providers::declarative::{DeclarativeProviderConfig, EnvVarConfig, ProviderEngine};

pub(crate) use client::{build, build_for_models};
pub(crate) use models::{list, price, takes_pictures};

/// What a session needs to know of the provider it runs on ([`crate::Config::provider`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Choice {
    pub id: String,
    /// What the user typed for the preset's [`Field`]s, by field id.
    pub values: Vec<(String, String)>,
}

/// Which of oi-kit's clients talks to a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    OpenAi,
    /// OpenAI itself: every model through the Responses API.
    OpenAiOwn,
    Anthropic,
    /// Anthropic itself.
    AnthropicOwn,
    Ollama,
    Google,
    Azure,
    Databricks,
    DatabricksGateway,
    Snowflake,
    OpenRouter,
}

impl Family {
    /// The format, as Settings shows it.
    pub fn label(self) -> &'static str {
        match self {
            Family::OpenAi => "OpenAI-compatible",
            Family::OpenAiOwn => "OpenAI Responses",
            Family::Anthropic | Family::AnthropicOwn => "Anthropic",
            Family::Ollama => "Ollama",
            Family::Google => "Google Gemini",
            Family::Azure => "Azure AI Foundry",
            Family::Databricks => "Databricks",
            Family::DatabricksGateway => "Databricks AI Gateway",
            Family::Snowflake => "Snowflake Cortex",
            Family::OpenRouter => "OpenRouter",
        }
    }

    /// Whether the provider keeps a conversation's cache by marks in the request, as Anthropic's
    /// format does: worth waiting for it to go cold before an early summary.
    pub fn marks_cache(self) -> bool {
        matches!(self, Family::Anthropic | Family::AnthropicOwn)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Needed,
    /// A local server that takes one only if it was started with one.
    Optional,
    /// Never sent.
    None,
}

/// Something besides the key that the user fills in: a host, a region's address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub id: String,
    pub label: String,
    pub placeholder: String,
    pub default: Option<String>,
    /// On or off (`true` / `false`) instead of text.
    pub switch: bool,
}

#[derive(Debug, Clone)]
pub struct Preset {
    pub id: String,
    pub name: String,
    pub family: Family,
    pub key: Key,
    /// The variable other programs read this key from: kept from the commands a tab runs.
    pub key_env: String,
    /// The page that gives a key, or the provider's documentation when oi-kit names no such page.
    pub page: Option<String>,
    pub fields: Vec<Field>,
    /// Headers the definition adds to every request.
    pub headers: Vec<(String, String)>,
    /// The header that carries the conversation's id, when the definition names one.
    pub session_header: Option<String>,
    /// The base address, with `${FIELD}` where the user's values go.
    template: String,
    /// oi-kit's definition; none for a client of its own.
    definition: Option<DeclarativeProviderConfig>,
    /// The definition's `max_tokens` by model, which oi-kit's own type leaves out.
    max_tokens: HashMap<String, i32>,
}

/// Every provider, by name.
pub fn all() -> &'static [Preset] {
    static ALL: LazyLock<Vec<Preset>> = LazyLock::new(|| {
        let mut all = own();
        for (_, json) in oi_kit_providers::declarative::fixed_provider_config_entries() {
            // One that does not read is left out; a test finds it when the pin moves.
            if let Ok(definition) = oi_kit_providers::declarative::deserialize_provider_config(json) {
                all.push(preset(definition, json));
            }
        }
        all.sort_by_key(|p| p.name.to_lowercase());
        all
    });
    &ALL
}

pub fn find(id: &str) -> Option<&'static Preset> {
    all().iter().find(|p| p.id == id)
}

fn preset(d: DeclarativeProviderConfig, json: &str) -> Preset {
    let raw: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let max_tokens = raw["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| Some((m["name"].as_str()?.to_owned(), i32::try_from(m["max_tokens"].as_i64()?).ok()?)))
        .collect();
    let mut headers: Vec<(String, String)> = d.headers.clone().unwrap_or_default().into_iter().collect();
    headers.sort();
    Preset {
        id: d.name.clone(),
        name: d.display_name.clone(),
        family: match d.engine {
            ProviderEngine::OpenAI => Family::OpenAi,
            ProviderEngine::Anthropic => Family::Anthropic,
            ProviderEngine::Ollama => Family::Ollama,
        },
        key: match (d.api_key_env.is_empty(), d.requires_auth) {
            (true, _) => Key::None,
            (false, true) => Key::Needed,
            (false, false) => Key::Optional,
        },
        key_env: d.api_key_env.clone(),
        page: page(&d),
        fields: d.env_vars.iter().flatten().filter(|v| !v.secret).map(|v| field(&d, v)).collect(),
        headers,
        session_header: d.session_id_header_override.clone(),
        template: d.base_url.clone(),
        max_tokens,
        definition: Some(d),
    }
}

/// The setup's own link, else the last one its steps name (the first is often the front page),
/// else the model page.
fn page(d: &DeclarativeProviderConfig) -> Option<String> {
    let in_steps = d.setup_steps.iter().rev().filter(|s| !s.contains("base URL")).find_map(|s| {
        let at = s.find("https://")?;
        let url = s[at..].split(|c: char| c.is_whitespace() || matches!(c, ')' | ',')).next()?;
        Some(url.trim_end_matches('.').to_owned())
    });
    let docs = d.setup.as_ref().and_then(|s| s.docs_url.clone());
    docs.or(in_steps).or_else(|| d.model_doc_link.clone()).filter(|u| u.starts_with("https://"))
}

fn field(d: &DeclarativeProviderConfig, v: &EnvVarConfig) -> Field {
    let switch = v.name.ends_with("_STREAMING");
    let named = d.setup.iter().flat_map(|s| &s.field_overrides).find(|o| o.key == v.name);
    let label = match named {
        Some(o) => o.label.clone(),
        None if switch => "Stream answers".to_owned(),
        None if v.name.ends_with("_HOST") => "Host URL".to_owned(),
        None => "Base URL".to_owned(),
    };
    let placeholder = v.default.clone().or_else(|| {
        let text = v.description.as_deref()?;
        let at = text.find("https://")?;
        text[at..].split_whitespace().next().map(str::to_owned)
    });
    Field {
        id: v.name.clone(),
        label,
        placeholder: placeholder.unwrap_or_else(|| "https://…".to_owned()),
        default: v.default.clone(),
        switch,
    }
}

/// The host of a Databricks workspace or a Snowflake account, an Azure resource's endpoint, …
pub(crate) const HOST: &str = "HOST";
/// Azure's `api-version`, for the list of deployments.
pub(crate) const API_VERSION: &str = "API_VERSION";

fn own() -> Vec<Preset> {
    use oi_kit_providers as kit;
    let one = |id: &str, name: &str, family, key, key_env: &str, page: &str, template: &str, fields| Preset {
        id: id.into(),
        name: name.into(),
        family,
        key,
        key_env: key_env.into(),
        page: Some(page.into()),
        fields,
        headers: Vec::new(),
        session_header: None,
        template: template.into(),
        definition: None,
        max_tokens: HashMap::new(),
    };
    let host = |label: &str, placeholder: &str, default: Option<&str>| Field {
        id: HOST.into(),
        label: label.into(),
        placeholder: placeholder.into(),
        default: default.map(str::to_owned),
        switch: false,
    };
    let version = Field {
        id: API_VERSION.into(),
        label: "API version".into(),
        placeholder: "default".into(),
        default: Some(String::new()),
        switch: false,
    };
    let workspace = || vec![host("Workspace URL", "https://name.cloud.databricks.com", None)];
    vec![
        one(
            kit::openai::OPEN_AI_PROVIDER_NAME,
            "OpenAI",
            Family::OpenAiOwn,
            Key::Needed,
            "OPENAI_API_KEY",
            "https://platform.openai.com/api-keys",
            "https://api.openai.com",
            Vec::new(),
        ),
        one(
            "anthropic",
            "Anthropic",
            Family::AnthropicOwn,
            Key::Needed,
            "ANTHROPIC_API_KEY",
            "https://platform.claude.com/settings/keys",
            "https://api.anthropic.com",
            Vec::new(),
        ),
        one(
            kit::google::GOOGLE_PROVIDER_NAME,
            "Google Gemini",
            Family::Google,
            Key::Needed,
            "GOOGLE_API_KEY",
            "https://aistudio.google.com/apikey",
            kit::google::GOOGLE_API_HOST,
            Vec::new(),
        ),
        one(
            kit::openrouter::OPENROUTER_PROVIDER_NAME,
            "OpenRouter",
            Family::OpenRouter,
            Key::Needed,
            "OPENROUTER_API_KEY",
            "https://openrouter.ai/settings/keys",
            "https://openrouter.ai",
            Vec::new(),
        ),
        one(
            kit::ollama::OLLAMA_PROVIDER_NAME,
            "Ollama",
            Family::Ollama,
            Key::None,
            "",
            kit::ollama::OLLAMA_DOC_URL,
            "${HOST}",
            vec![host("Host URL", "http://localhost:11434", Some("http://localhost:11434"))],
        ),
        one(
            kit::azure_foundry::AZURE_FOUNDRY_PROVIDER_NAME,
            "Azure AI Foundry",
            Family::Azure,
            Key::Needed,
            "AZURE_FOUNDRY_API_KEY",
            kit::azure_foundry::AZURE_FOUNDRY_DOC_URL,
            "${HOST}",
            vec![host("Endpoint", "https://name.services.ai.azure.com/api/projects/project", None), version],
        ),
        one(
            kit::databricks::DATABRICKS_PROVIDER_NAME,
            "Databricks",
            Family::Databricks,
            Key::Needed,
            "DATABRICKS_TOKEN",
            kit::databricks::DATABRICKS_DOC_URL,
            "${HOST}",
            workspace(),
        ),
        one(
            "databricks_v2",
            "Databricks AI Gateway",
            Family::DatabricksGateway,
            Key::Needed,
            "DATABRICKS_TOKEN",
            kit::databricks_v2::DATABRICKS_V2_DOC_URL,
            "${HOST}",
            workspace(),
        ),
        one(
            "snowflake",
            "Snowflake Cortex",
            Family::Snowflake,
            Key::Needed,
            "SNOWFLAKE_TOKEN",
            kit::snowflake::SNOWFLAKE_DOC_URL,
            "${HOST}",
            vec![host("Account", "organisation-account", None)],
        ),
    ]
}

impl Preset {
    /// What `field` holds: the user's text, else the preset's own value.
    pub fn value<'a>(&'a self, values: &'a [(String, String)], field: &'a Field) -> &'a str {
        let typed = values.iter().find(|(id, _)| *id == field.id).map(|(_, v)| v.trim()).filter(|v| !v.is_empty());
        typed.or(field.default.as_deref()).unwrap_or_default()
    }

    fn value_of<'a>(&'a self, values: &'a [(String, String)], id: &str) -> &'a str {
        self.fields.iter().find(|f| f.id == id).map(|f| self.value(values, f)).unwrap_or_default()
    }

    /// The base address requests go to, with the user's values in it; an error names the field to
    /// fill in. This is what Settings shows and what the client is made with.
    pub fn address(&self, values: &[(String, String)]) -> Result<String, String> {
        let mut out = self.template.clone();
        for f in &self.fields {
            let hole = format!("${{{}}}", f.id);
            let Some(at) = out.find(&hole) else { continue };
            let mut value = self.value(values, f).trim_end_matches('/').to_owned();
            if value.is_empty() {
                return Err(format!("{} needs its {}.", self.name, f.label));
            }
            // `http://localhost:1234/v1` is how many servers give their address, and the
            // definition adds its own `/v1`.
            let tail = &out[at + hole.len()..];
            if tail == "/v1" || tail.starts_with("/v1/") {
                value = value.strip_suffix("/v1").unwrap_or(&value).to_owned();
            }
            out.replace_range(at..at + hole.len(), &value);
        }
        let out = match self.family {
            Family::Snowflake => snowflake_host(&out),
            // A bare host is Ollama's own plain HTTP on its own port.
            Family::Ollama if !out.contains("://") => match out.contains(':') {
                true => format!("http://{out}"),
                false => format!("http://{out}:{}", oi_kit_providers::ollama::OLLAMA_DEFAULT_PORT),
            },
            _ => oi_kit_providers::openai::ensure_url_scheme(&out),
        };
        let wrong = || format!("{} is not an address {} can use.", out, self.name);
        let url = url::Url::parse(&out).map_err(|_| wrong())?;
        let secure =
            !matches!(self.family, Family::Azure | Family::Databricks | Family::DatabricksGateway | Family::Snowflake)
                || url.scheme() == "https";
        if !matches!(url.scheme(), "http" | "https")
            || !secure
            || url.host_str().is_none_or(str::is_empty)
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(wrong());
        }
        Ok(out)
    }

    /// The names its models go by in oi-kit's catalogue, the most exact first.
    pub(crate) fn catalogues(&self) -> impl Iterator<Item = &str> {
        let given = self.definition.as_ref().and_then(|d| d.catalog_provider_id.as_deref());
        given.into_iter().chain(std::iter::once(self.id.as_str()))
    }
}

/// An account's name as its host, the way oi-kit's client makes it.
fn snowflake_host(account: &str) -> String {
    const HOST: &str = ".snowflakecomputing.com";
    let lower = account.to_lowercase();
    let host = lower.strip_prefix("https://").unwrap_or(&lower).trim_end_matches('/');
    if host.contains("://") {
        return host.to_owned();
    }
    if host.ends_with(HOST) { format!("https://{host}") } else { format!("https://{host}{HOST}") }
}

/// Resolve a model's current window without copying catalogue or inherited
/// values into settings. During initial setup there may be no saved settings.
pub fn model_window(
    settings: Option<&claude_switch_core::config::NativeAgent>,
    endpoint: &claude_switch_core::config::Endpoint,
    model: &str,
) -> Option<u64> {
    // A faster version is the same model.
    let model = endpoint.base_of(model);
    let catalogue = match (&endpoint.provider, endpoint.format) {
        (Some(p), _) => &p.id,
        (None, claude_switch_core::config::NativeFormat::Anthropic) => "anthropic",
        _ => "openai",
    };
    let base = if catalogue == "openrouter" {
        oi_kit_provider_types::canonical::strip_openrouter_variant(model)
    } else {
        None
    };
    endpoint.resolve_window(model, settings, base, |name| models::window(find(catalogue)?, name))
}

/// A resumed child can still use an unlisted model. The parent model uses
/// the live session window, including any refusal received during this turn.
pub fn other_model_windows(
    settings: Option<&claude_switch_core::config::NativeAgent>,
    endpoint: &claude_switch_core::config::Endpoint,
    model: &str,
) -> std::collections::HashMap<String, u64> {
    let identity = endpoint.window_identity();
    let unlisted = settings
        .into_iter()
        .flat_map(|cfg| &cfg.unlisted_windows)
        .filter(|w| w.endpoint_identity == identity)
        .map(|w| w.model.clone());
    let versions = endpoint.versions().into_iter().map(|v| v.id);
    endpoint
        .models
        .iter()
        .map(|m| m.id.clone())
        .chain(versions)
        .chain(unlisted)
        .filter(|id| *id != model)
        .filter_map(|id| Some((id.clone(), model_window(settings, endpoint, &id)?)))
        .collect()
}

/// What Settings keeps of a model the user named: what the provider's definition or oi-kit's
/// catalogue knows of it.
pub fn listed(id: &str, model: &str) -> crate::probe::Listed {
    match find(id) {
        Some(preset) => models::listed(preset, model.to_owned()),
        None => crate::probe::Listed {
            id: model.to_owned(),
            window: None,
            live_window: false,
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        },
    }
}

/// The scheme, host and port of an address: what a key is bound to.
pub fn origin(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    Some(url.origin().ascii_serialization())
}
