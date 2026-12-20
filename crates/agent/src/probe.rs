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
    crate::runtime::get().block_on(models_async(config))
}

pub async fn models_async(config: &Config) -> Result<Vec<Listed>, String> {
    crate::runtime::install_crypto();
    let url = format!("{}/v1/models", crate::provider::root(&config.base_url));
    // A ChatGPT sign-in's token, refreshed first when it ends soon.
    let signed = match &config.signed {
        Some(s) => Some(s.access().await.map_err(|e| clean(config, &e))?),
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
    let body = async {
        let response = request.send().await.map_err(|e| clean(config, &e.to_string()))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| clean(config, &e.to_string()))?;
        if status.is_success() { Ok(text) } else { Err(clean(config, &format!("{status}: {}", text.trim()))) }
    }
    .await?;
    let value: Value = serde_json::from_str(&body).map_err(|_| "The endpoint's model list is not JSON.".to_owned())?;
    // With a ChatGPT sign-in OpenAI answers `models`, each with a `slug`, not `data` with an `id`.
    let Some(data) = value["data"].as_array().or_else(|| value["models"].as_array()) else {
        return Err("The endpoint's answer has no model list (`data`).".to_owned());
    };
    let catalogue = match config.format {
        Format::Anthropic => "anthropic",
        Format::OpenAi | Format::Responses => "openai",
    };
    let mut out: Vec<Listed> = Vec::new();
    for m in data {
        if m["visibility"].as_str().is_some_and(|v| v != "list") {
            continue;
        }
        let Some(id) = m["id"].as_str().or(m["slug"].as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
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
    crate::runtime::get().block_on(test_async(config))
}

pub async fn test_async(config: &Config) -> Result<String, String> {
    let client = crate::provider::build(config).map_err(|e| clean(config, &e.to_string()))?;
    let ask = Message::user().with_text("Reply with the single word OK.");
    let (reply, _) = client
        .provider
        .complete(&client.model, "You are a connection test.", &[ask], &[])
        .await
        .map_err(|e| clean(config, &e.to_string()))?;
    let text: String = reply.as_concat_text().split_whitespace().take(8).collect::<Vec<_>>().join(" ");
    Ok(if text.is_empty() { "answered".to_owned() } else { text })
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
/// as an estimate). Counts that are the sum of several calls an endpoint did not count one by one
/// are priced as calls of equal size. Pricing the sum as one request could put every token
/// in a long-context tier that no call reached. If the individual calls crossed different
/// tiers, pricing the average can land above or below their actual combined cost.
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
    let price = |input: u64, output: u64, read: Option<u64>, write: Option<u64>| -> Option<f64> {
        let usage = Usage {
            input_tokens: n(input),
            output_tokens: n(output),
            total_tokens: n(input.saturating_add(output)),
            cache_read_input_tokens: read.and_then(n),
            cache_write_input_tokens: write.and_then(n),
        };
        registry.get(provider, name)?.cost.estimate_cost(&usage).filter(|c| c.is_finite() && *c >= 0.0)
    };
    let shares = u64::from(usage.calls.max(1));
    let shared = |c: Option<u64>| c.map(|c| c / shares);
    price(usage.input / shares, usage.output / shares, shared(usage.cache_read), shared(usage.cache_write))
        .map(|one| one * shares as f64)
}

#[cfg(test)]
mod cost_tests {
    use super::*;

    #[test]
    fn a_known_model_has_a_cost_and_an_unknown_one_none() {
        let usage = crate::Usage { input: 1_000_000, output: 100_000, ..Default::default() };
        let cost = estimate_cost(Format::Anthropic, "claude-sonnet-4-5", &usage).unwrap();
        assert!(cost > 0.5 && cost < 50.0, "{cost}");
        assert_eq!(estimate_cost(Format::OpenAi, "gateway-only-name", &usage), None);
    }

    /// Three 80K calls reported together are three calls at the usual rate, not one request past
    /// the long-context threshold; one request of that size costs more.
    #[test]
    fn a_sum_of_calls_is_priced_as_calls_and_not_as_one_long_request() {
        let cost = |usage: &crate::Usage| estimate_cost(Format::Anthropic, "claude-sonnet-4-5", usage).unwrap();
        let one = cost(&crate::Usage {
            input: 80_000,
            output: 1_000,
            cache_read: Some(60_000),
            calls: 1,
            ..Default::default()
        });
        let together = cost(&crate::Usage {
            input: 240_000,
            output: 3_000,
            cache_read: Some(180_000),
            calls: 3,
            ..Default::default()
        });
        assert!((together - 3.0 * one).abs() < 1e-9, "{together} against {}", 3.0 * one);
        let one_request = cost(&crate::Usage { input: 240_000, output: 3_000, calls: 1, ..Default::default() });
        assert!(one_request > together, "{one_request} against {together}: the sum crossed a threshold no call did");
    }

    #[test]
    fn an_average_across_price_tiers_can_overestimate_the_cost() {
        let cost = |input, calls| {
            estimate_cost(Format::Anthropic, "claude-sonnet-4-5", &crate::Usage { input, calls, ..Default::default() })
                .unwrap()
        };
        let separate = cost(190_000, 1) + cost(230_000, 1);
        let averaged = cost(420_000, 2);
        assert!(averaged > separate, "{averaged} against {separate}");
    }
}
