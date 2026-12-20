//! What Settings › Native agent asks of an endpoint, off the window thread: its models
//! (`/v1/models`) and one tiny request (Test). Both block; call them from a worker thread.

use std::time::Duration;

use oi_kit_provider_types::base::model_info_for_provider_model;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_providers::anthropic::ANTHROPIC_API_VERSION;
use serde_json::Value;

use crate::config::{Config, Format};

/// A model the endpoint lists, with the context window the endpoint gives it (when it says) or
/// else oi-kit's catalogue (when it knows the id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub window: Option<u64>,
    /// The effort levels it lists as supported (the Models API's `capabilities.effort`), in the
    /// order low to max.
    pub efforts: Vec<String>,
}

/// The models the endpoint lists at `/v1/models`, in its order. `config.model` is not used.
pub fn models(config: &Config) -> Result<Vec<Listed>, String> {
    crate::runtime::install_crypto();
    let url = format!("{}/v1/models", crate::provider::root(&config.base_url));
    // A ChatGPT sign-in's token, refreshed first when it ends soon.
    let signed = match &config.signed {
        Some(s) => Some(crate::runtime::get().block_on(s.access()).map_err(|e| clean(config, &e))?),
        None => None,
    };
    let key = signed.as_deref().unwrap_or(config.api_key.expose());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| clean(config, &e.to_string()))?;
    let mut request = client.get(&url);
    match config.format {
        Format::Anthropic => {
            request = request.header("anthropic-version", ANTHROPIC_API_VERSION);
            if !key.is_empty() {
                request = request.header("x-api-key", key);
            }
        }
        Format::OpenAi | Format::Responses if !key.is_empty() => request = request.bearer_auth(key),
        Format::OpenAi | Format::Responses => {}
    }
    let body = crate::runtime::get().block_on(async {
        let response = request.send().await.map_err(|e| clean(config, &e.to_string()))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| clean(config, &e.to_string()))?;
        if status.is_success() { Ok(text) } else { Err(clean(config, &format!("{status}: {}", text.trim()))) }
    })?;
    let value: Value = serde_json::from_str(&body).map_err(|_| "The endpoint's model list is not JSON.".to_owned())?;
    let Some(data) = value["data"].as_array() else {
        return Err("The endpoint's answer has no model list (`data`).".to_owned());
    };
    let catalogue = match config.format {
        Format::Anthropic => "anthropic",
        Format::OpenAi | Format::Responses => "openai",
    };
    let mut out: Vec<Listed> = Vec::new();
    for m in data {
        let Some(id) = m["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
        if out.iter().any(|x| x.id == id) {
            continue;
        }
        // The gateway may give the window itself (claude-workers issue #47); several names are in use.
        let given = ["context_window", "context_length", "max_context_length", "max_input_tokens"]
            .iter()
            .find_map(|k| m[*k].as_u64())
            .filter(|w| *w >= 1_000);
        let window = given.or_else(|| model_info_for_provider_model(catalogue, id).context_limit.map(|w| w as u64));
        let efforts = ["low", "medium", "high", "xhigh", "max"]
            .iter()
            .filter(|level| m["capabilities"]["effort"][**level]["supported"] == true)
            .map(|level| (*level).to_owned())
            .collect();
        out.push(Listed { id: id.to_owned(), window, efforts });
    }
    Ok(out)
}

/// Whether the model takes pictures, by oi-kit's catalogue; `None` when it does not know the
/// model (the gateway's own names often are not in it), so the window lets the user try.
pub fn takes_pictures(format: Format, model: &str) -> Option<bool> {
    use oi_kit_provider_types::canonical::{CanonicalModelRegistry, Modality, map_to_canonical_model};
    let catalogue = match format {
        Format::Anthropic => "anthropic",
        Format::OpenAi | Format::Responses => "openai",
    };
    let registry = CanonicalModelRegistry::bundled().ok()?;
    let id = map_to_canonical_model(catalogue, model, &registry)?;
    let (provider, name) = id.split_once('/')?;
    Some(registry.get(provider, name)?.modalities.input.contains(&Modality::Image))
}

/// One short request to `config.model`; its answer's first words on success.
pub fn test(config: &Config) -> Result<String, String> {
    let client = crate::provider::build(config).map_err(|e| clean(config, &e.to_string()))?;
    crate::runtime::get().block_on(async {
        let ask = Message::user().with_text("Reply with the single word OK.");
        let (reply, _) = client
            .provider
            .complete(&client.model, "You are a connection test.", &[ask], &[])
            .await
            .map_err(|e| clean(config, &e.to_string()))?;
        let text: String = reply.as_concat_text().split_whitespace().take(8).collect::<Vec<_>>().join(" ");
        Ok(if text.is_empty() { "answered".to_owned() } else { text })
    })
}

/// One request with no tools: `system` and `prompt` in, the answer's text out. For the
/// handover's summary (N8), which the tab's own endpoint and model write.
pub fn complete(config: &Config, system: &str, prompt: &str) -> Result<String, String> {
    request(config, system, prompt, false)
}

/// Only native summaries opt in to the shorter answer budget.
pub fn summarize(config: &Config, system: &str, prompt: &str) -> Result<String, String> {
    request(config, system, prompt, true)
}

fn request(config: &Config, system: &str, prompt: &str, summary: bool) -> Result<String, String> {
    let client = crate::provider::build(config).map_err(|e| clean(config, &e.to_string()))?;
    crate::runtime::get().block_on(async {
        let ask = Message::user().with_text(prompt);
        let model = if summary && config.format == crate::Format::Anthropic {
            client.model.with_max_tokens(Some(crate::provider::answer_limit(config).min(4096)))
        } else {
            client.model
        };
        let messages = [ask];
        let complete = client.provider.complete(&model, system, &messages, &[]);
        let (reply, usage) = if let Some((_, cancel)) = &config.summary {
            tokio::select! {
                _=cancel.cancelled()=>return Err("Stopped.".into()),
                result=complete=>result,
            }
        } else {
            complete.await
        }
        .map_err(|e| clean(config, &e.to_string()))?;
        if let Some((budget, _)) = &config.summary {
            budget.usage(&usage);
        }
        Ok(reply.as_concat_text())
    })
}

/// An error's text without the key, in case a server echoed it.
fn clean(config: &Config, text: &str) -> String {
    let key = config.api_key.expose();
    let text = if key.len() >= 4 { text.replace(key, "<key>") } else { text.to_owned() };
    text.chars().take(300).collect()
}

#[cfg(test)]
mod picture_tests {
    use super::*;

    #[test]
    fn the_catalogue_says_which_models_take_pictures() {
        assert_eq!(takes_pictures(Format::Anthropic, "claude-sonnet-4-5"), Some(true));
        assert_eq!(takes_pictures(Format::OpenAi, "no-such-model-xyz"), None);
    }
}

/// A call's cost in US dollars, estimated from oi-kit's catalogue prices for the model (long
/// context rates included); `None` when the catalogue has no price for it (decision E9: shown
/// as an estimate).
pub fn estimate_cost(format: Format, model: &str, usage: &crate::Usage) -> Option<f64> {
    use oi_kit_provider_types::canonical::{CanonicalModelRegistry, map_to_canonical_model};
    use oi_kit_provider_types::conversation::token_usage::Usage;
    let catalogue = match format {
        Format::Anthropic => "anthropic",
        Format::OpenAi | Format::Responses => "openai",
    };
    let registry = CanonicalModelRegistry::bundled().ok()?;
    let id = map_to_canonical_model(catalogue, model, &registry)?;
    let (provider, name) = id.split_once('/')?;
    let n = |v: u64| Some(i64::try_from(v).unwrap_or(i64::MAX));
    let usage = Usage {
        input_tokens: n(usage.input),
        output_tokens: n(usage.output),
        total_tokens: n(usage.input.saturating_add(usage.output)),
        cache_read_input_tokens: n(usage.cache_read),
        cache_write_input_tokens: n(usage.cache_write),
    };
    registry.get(provider, name)?.cost.estimate_cost(&usage).filter(|c| c.is_finite() && *c >= 0.0)
}

#[cfg(test)]
mod cost_tests {
    use super::*;

    #[test]
    fn a_known_model_has_a_cost_and_an_unknown_one_none() {
        let usage = crate::Usage { input: 1_000_000, output: 100_000, cache_read: 0, cache_write: 0 };
        let cost = estimate_cost(Format::Anthropic, "claude-sonnet-4-5", &usage).unwrap();
        assert!(cost > 0.5 && cost < 50.0, "{cost}");
        assert_eq!(estimate_cost(Format::OpenAi, "gateway-only-name", &usage), None);
    }
}
