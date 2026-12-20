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
    /// The endpoint confirmed the value for this model.
    pub live_window: bool,
    /// The effort levels it lists as supported (the Models API's `capabilities.effort`), in the
    /// order low to max.
    pub efforts: Vec<String>,
}

/// The models the endpoint lists at `/v1/models`, in its order. `config.model` is not used.
pub fn models(config: &Config) -> Result<Vec<Listed>, String> {
    models_named(config, &[])
}

pub fn models_named(config: &Config, named: &[String]) -> Result<Vec<Listed>, String> {
    if let Some(choice) = &config.provider {
        let client = crate::provider::build(config).map_err(|e| clean(config, &e.to_string()))?;
        let preset = crate::providers::find(&choice.id).ok_or("The provider is not known.")?;
        let listed = crate::runtime::get().block_on(crate::providers::list(&client, preset, config, named));
        return listed.map_err(|e| clean(config, &e.to_string()));
    }
    crate::runtime::install_crypto();
    let url = format!("{}/v1/models", crate::provider::root(&config.base_url));
    // A ChatGPT sign-in's token, refreshed first when it ends soon.
    let signed = match &config.signed {
        Some(s) => Some(crate::runtime::get().block_on(s.access()).map_err(|e| clean(config, &e))?),
        None => None,
    };
    let key = signed.as_deref().unwrap_or(config.api_key.expose());
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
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
    let catalogue = config.catalogue();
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
        out.push(Listed { id: id.to_owned(), window, live_window: given.is_some(), efforts });
    }
    Ok(out)
}

/// Whether the model takes pictures, by the provider's data or oi-kit's catalogue
/// ([`Config::catalogue`] names where to look); `None` when neither knows the model.
pub fn takes_pictures(catalogue: &str, model: &str) -> Option<bool> {
    crate::providers::takes_pictures(catalogue, model)
}

/// Picture support for this endpoint after lookup. Custom gateways may expose names the
/// catalogue has never seen; presets require evidence of vision support.
pub fn picture_support(catalogue: &str, model: &str, custom: bool) -> Option<bool> {
    takes_pictures(catalogue, model).or(custom.then_some(true))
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
    let client = crate::provider::build(config).map_err(|e| clean(config, &e.to_string()))?;
    crate::runtime::get().block_on(async {
        let ask = Message::user().with_text(prompt);
        let (reply, _) = client
            .provider
            .complete(&client.model, system, &[ask], &[])
            .await
            .map_err(|e| clean(config, &e.to_string()))?;
        Ok(reply.as_concat_text())
    })
}

/// An error's text without the key, in case a server echoed it.
fn clean(config: &Config, text: &str) -> String {
    let text = redact(config.api_key.expose(), text);
    text.chars().take(300).collect()
}

pub(crate) fn redact(key: &str, text: &str) -> String {
    match key.chars().take(4).count() {
        0 => text.to_owned(),
        1..=3 => "The endpoint returned an error.".to_owned(),
        _ => text.replace(key, "<key>"),
    }
}

#[cfg(test)]
mod picture_tests {
    use super::*;

    #[test]
    fn the_catalogue_says_which_models_take_pictures() {
        assert_eq!(takes_pictures("anthropic", "claude-sonnet-4-5"), Some(true));
        assert_eq!(takes_pictures("openai", "no-such-model-xyz"), None);
    }
}

/// A call's cost in US dollars, estimated from the prices oi-kit has for the model (long context
/// rates included); `None` when it has none (decision E9: shown as an estimate).
pub fn estimate_cost(catalogue: &str, model: &str, usage: &crate::Usage) -> Option<f64> {
    crate::providers::price(catalogue, model, usage)
}

#[cfg(test)]
mod cost_tests {
    use super::*;

    #[test]
    fn a_known_model_has_a_cost_and_an_unknown_one_none() {
        let usage = crate::Usage { input: 1_000_000, output: 100_000, cache_read: 0, cache_write: 0 };
        let cost = estimate_cost("anthropic", "claude-sonnet-4-5", &usage).unwrap();
        assert!(cost > 0.5 && cost < 50.0, "{cost}");
        assert_eq!(estimate_cost("openai", "gateway-only-name", &usage), None);
    }
}
