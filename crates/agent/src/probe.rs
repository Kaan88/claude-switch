//! What Settings › Native agent asks of an endpoint, off the window thread: its models
//! (`/v1/models`) and one tiny request (Test). Both block; call them from a worker thread.

use std::time::Duration;

use claude_switch_core::config::{GatewayProvider, SpeedTier, SpeedTiers, split_version};
use oi_kit_provider_types::base::model_info_for_provider_model;
use oi_kit_provider_types::conversation::message::Message;
use oi_kit_providers::anthropic::ANTHROPIC_API_VERSION;
use serde_json::Value;

use crate::config::{Config, Effort, Format};

/// A model the endpoint lists, with the context window the endpoint gives it (when it says) or
/// else oi-kit's catalogue (when it knows the id).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub gateway_provider: Option<GatewayProvider>,
    pub id: String,
    pub window: Option<u64>,
    /// The endpoint confirmed the value for this model.
    pub live_window: bool,
    /// The effort levels it lists as supported (the Models API's `capabilities.effort`), in the
    /// order low to max.
    pub efforts: Vec<String>,
    /// The level the endpoint reports as the model's own default (`default_effort`), when it
    /// publishes one. "Default" in the picker then sends no effort and shows this level.
    pub default_effort: Option<String>,
    /// Explicit input support for this exact endpoint and model. None keeps catalogue behavior.
    pub image_input: Option<bool>,
}

/// Result of reading an endpoint's model list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRead {
    pub models: Vec<Listed>,
    /// Those of `models` that the endpoint did not list: the user named them.
    pub kept: Vec<String>,
    /// Reports used by variants whose base might not be offered in the picker.
    pub base_windows: std::collections::BTreeMap<String, u64>,
    /// The faster versions a ChatGPT sign-in's list names, by model. Empty for every other endpoint.
    pub speed_tiers: SpeedTiers,
    /// True when the live inventory request failed and static catalogue/definition data was returned.
    pub fallback: bool,
}

/// Identify gateway routes by both fields, independently of picture support.
pub(crate) fn gateway_provider(entry: &Value) -> Option<GatewayProvider> {
    if entry["owned_by"] != "model-gateway" {
        return None;
    }
    GatewayProvider::from_wire(entry["gateway_provider"].as_str()?)
}

/// Read only explicit input declarations. Missing information keeps the catalogue fallback.
pub(crate) fn image_input(entry: &Value) -> Option<bool> {
    entry["capabilities"]["image_input"]["supported"].as_bool()
}

/// The models the endpoint lists at `/v1/models`, in its order. `config.model` is not used.
pub fn models(config: &Config) -> Result<Vec<Listed>, String> {
    models_named(config, &[])
}

pub fn models_named(config: &Config, named: &[String]) -> Result<Vec<Listed>, String> {
    models_named_checked(config, named).map(|read| read.models)
}

/// Like [`models_named`], also reporting whether static fallback data was returned after a live
/// discovery failure.
pub fn models_named_checked(config: &Config, named: &[String]) -> Result<ModelRead, String> {
    if let Some(choice) = &config.provider {
        // The client is built before the runtime is asked for, which would do this.
        crate::runtime::install_crypto();
        let client = crate::providers::build_for_models(config, choice).map_err(|e| clean(config, &e.to_string()))?;
        let preset = crate::providers::find(&choice.id).ok_or("The provider is not known.")?;
        let read = crate::runtime::get().block_on(crate::providers::list(&client, preset, config, named));
        return read.map_err(|e| clean(config, &e.to_string()));
    }
    crate::runtime::get().block_on(read_async(config)).map(|(models, speed_tiers)| ModelRead {
        models,
        kept: Vec::new(),
        base_windows: Default::default(),
        speed_tiers,
        fallback: false,
    })
}

/// Whether `model`, as OpenAI lists it for a ChatGPT sign-in, takes effort `level`:
/// `supported_reasoning_levels` holds `{"effort": "low", ...}` for each.
fn for_sign_in(model: &Value, level: &str) -> bool {
    model["supported_reasoning_levels"].as_array().is_some_and(|all| all.iter().any(|one| one["effort"] == level))
}

pub async fn models_async(config: &Config) -> Result<Vec<Listed>, String> {
    read_async(config).await.map(|(models, _)| models)
}

async fn read_async(config: &Config) -> Result<(Vec<Listed>, SpeedTiers), String> {
    crate::runtime::install_crypto();
    let query = if config.format == Format::Anthropic { "?limit=1000" } else { "" };
    let url = format!("{}/v1/models{query}", crate::provider::root(&config.base_url));
    // A ChatGPT sign-in's token, refreshed first when it ends soon.
    let signed = match &config.signed {
        Some(s) => Some(s.access().await.map_err(|e| clean(config, &e))?),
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
    let catalogue = config.catalogue();
    let mut out: Vec<Listed> = Vec::new();
    let mut speed_tiers = SpeedTiers::new();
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
        // Named by the list or not offered: a model's name says nothing of it.
        let tiers = if config.signed.is_some() { SpeedTier::read(&m["service_tiers"]) } else { Vec::new() };
        if !tiers.is_empty() {
            speed_tiers.insert(id.to_owned(), tiers);
        }
        // The gateway may give the window itself (claude-workers issue #47); several names are in use.
        let given = ["context_window", "context_length", "max_context_length", "max_input_tokens"]
            .iter()
            .find_map(|k| m[*k].as_u64())
            .filter(|w| *w >= 1_000);
        let window = given.or_else(|| model_info_for_provider_model(catalogue, id).context_limit.map(|w| w as u64));
        let efforts = ["low", "medium", "high", "xhigh", "max"]
            .iter()
            .filter(|level| m["capabilities"]["effort"][**level]["supported"] == true || for_sign_in(m, level))
            .map(|level| (*level).to_owned())
            .collect();
        // The gateway names the model's own default level, or null when it publishes none.
        // A sign-in's `default_reasoning_level` is not that: Codex sends it, and Switch sends nothing.
        let default_effort =
            m["default_effort"].as_str().and_then(Effort::from_wire).map(|effort| effort.wire().to_owned());
        out.push(Listed {
            gateway_provider: gateway_provider(m),
            id: id.to_owned(),
            window,
            live_window: given.is_some(),
            efforts,
            default_effort,
            image_input: image_input(m),
        });
    }
    // An id with an effort at its end has the window of the model it stands for. A listed one's is
    // read where it is used, so that one the user types there holds too.
    let listed: std::collections::HashSet<String> = out.iter().map(|m| m.id.clone()).collect();
    for m in out.iter_mut().filter(|m| m.window.is_none()) {
        if let Some(base) = claude_switch_core::config::effort_base(&m.id).filter(|base| !listed.contains(*base)) {
            m.window = model_info_for_provider_model(catalogue, base).context_limit.map(|w| w as u64);
        }
    }
    Ok((out, speed_tiers))
}

/// Whether the model takes pictures, by the provider's data or oi-kit's catalogue
/// ([`Config::catalogue`] names where to look); `None` when neither knows the model.
/// The window a request of the session's model has when Settings names none: oi-kit's
/// catalogue's ([`crate::probe::models`] reads the same).
pub(crate) fn catalogue_window(config: &Config) -> Option<u64> {
    model_info_for_provider_model(config.catalogue(), config.base_model())
        .context_limit
        .map(|w| w as u64)
        .filter(|w| *w > 0)
}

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
    complete_metered(config, system, prompt, |e| clean(config, e)).map(|(text, _)| text)
}

pub(crate) fn complete_metered(
    config: &Config,
    system: &str,
    prompt: &str,
    clean_error: impl Fn(&str) -> String,
) -> Result<(String, crate::Usage), String> {
    request(config, system, prompt, false, clean_error)
}

/// One tool-free permission observation. Never send the conversation, retry a bad verdict,
/// or keep an error body. Drop the provider future when the time budget runs out.
pub(crate) fn card_verdict(
    config: &Config,
    system: &str,
    prompt: &str,
    ready: impl FnOnce() -> bool,
) -> Option<(String, crate::Usage)> {
    let client = crate::provider::build(&config.standard_speed()).ok()?;
    crate::runtime::get().block_on(async {
        // Thinking consumes output tokens too. ChatGPT's sign-in route rejects an
        // explicit limit, so its only limit here is the same ten-second deadline.
        const REVIEW_OUTPUT: i32 = 2048;
        let model = client.model.with_max_tokens(config.signed.is_none().then_some(REVIEW_OUTPUT));
        let messages = [Message::user().with_text(prompt)];
        if !ready() {
            return None;
        }
        let request = client.provider.complete(&model, system, &messages, &[]);
        match tokio::time::timeout(Duration::from_secs(10), request).await {
            Ok(Ok((reply, usage))) => Some((reply.as_concat_text(), crate::Usage::from_provider(&usage, 1))),
            Ok(Err(_)) => None,
            Err(_) => {
                // No final usage arrived. For the estimated cost only, count the fixed
                // prompt at one token per byte and a full review allowance. This is
                // also an estimate for sign-ins, which have no explicit token limit.
                let estimate = crate::Usage {
                    input: system.len().saturating_add(prompt.len()) as u64,
                    output: REVIEW_OUTPUT as u64,
                    calls: 1,
                    ..Default::default()
                };
                // An empty reply has no verdict, but follows the normal review cost path.
                Some((String::new(), estimate))
            }
        }
    })
}

/// Only native summaries opt in to the shorter answer budget.
pub fn summarize(config: &Config, system: &str, prompt: &str) -> Result<String, String> {
    request(config, system, prompt, true, |e| clean(config, e)).map(|(text, _)| text)
}

fn request(
    config: &Config,
    system: &str,
    prompt: &str,
    summary: bool,
    clean_error: impl Fn(&str) -> String,
) -> Result<(String, crate::Usage), String> {
    // Every caller asks on Switch's own account: a summary, a review, a search.
    let client = crate::provider::build(&config.standard_speed()).map_err(|e| clean_error(&e.to_string()))?;
    crate::runtime::get().block_on(async {
        let ask = Message::user().with_text(prompt);
        let model = if summary && config.format == crate::Format::Anthropic {
            client.model.with_max_tokens(Some(crate::provider::answer_limit(config).min(4096)))
        } else {
            client.model
        };
        let messages = [ask];
        let complete = client.provider.complete(&model, system, &messages, &[]);
        let (reply, usage) = if let Some(cancel) = &config.summary_cancel {
            tokio::select! {
                _=cancel.cancelled()=>return Err("Stopped.".into()),
                result=complete=>result,
            }
        } else {
            complete.await
        }
        .map_err(|e| clean_error(&e.to_string()))?;
        if let Some(budget) = &config.summary_budget {
            budget.usage(&usage, || {
                crate::compaction::fixed_tokens(system, &[])
                    + messages.iter().map(crate::compaction::message_tokens).sum::<u64>()
            });
        }
        Ok((reply.as_concat_text(), crate::Usage::from_provider(&usage, 1)))
    })
}

/// An error's text without the key, in case a server echoed it.
fn clean(config: &Config, text: &str) -> String {
    use crate::compaction::REFUSED;
    let text = redact(config.api_key.expose(), text);
    let mut short: String = text.chars().take(300).collect();
    // It stands at the end, and says not to send the same again.
    if text.contains(REFUSED) && !short.contains(REFUSED) {
        short.push_str(&format!("... ({REFUSED})"));
    }
    short
}

#[cfg(test)]
#[test]
fn a_long_error_keeps_that_it_is_not_to_be_sent_again() {
    use crate::compaction::REFUSED;
    let config = Config::new(crate::Format::OpenAi, "http://127.0.0.1:1", crate::Secret::new("sk-test-key-0123"), "m");
    let long = "x".repeat(400);
    assert!(clean(&config, &format!("{long} ({REFUSED})")).ends_with(&format!("({REFUSED})")));
    assert_eq!(clean(&config, &long).len(), 300);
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
/// rates included); `None` when it has none (decision E9: shown as an estimate). Counts that are
/// the sum of several calls an endpoint did not count one by one are priced as calls of equal
/// size. Pricing the sum as one request could put every token in a long-context tier that no call
/// reached. If the individual calls crossed different tiers, pricing the average can land above or
/// below their actual combined cost. A faster version costs more than the catalogue says of its
/// model, and how much more is not known: it has no estimate.
pub fn estimate_cost(catalogue: &str, model: &str, usage: &crate::Usage) -> Option<f64> {
    if split_version(model).is_some() {
        return None;
    }
    let shares = u64::from(usage.calls.max(1));
    let shared = |count: Option<u64>| count.map(|count| count / shares);
    let one = crate::Usage {
        input: usage.input / shares,
        output: usage.output / shares,
        reasoning: None,
        cache_read: shared(usage.cache_read),
        cache_write: shared(usage.cache_write),
        calls: 1,
    };
    crate::providers::price(catalogue, model, &one).map(|one| one * shares as f64)
}

#[cfg(test)]
mod cost_tests {
    use super::*;

    #[test]
    fn a_known_model_has_a_cost_and_an_unknown_one_none() {
        let usage = crate::Usage { input: 1_000_000, output: 100_000, ..Default::default() };
        let cost = estimate_cost("anthropic", "claude-sonnet-4-5", &usage).unwrap();
        assert!(cost > 0.5 && cost < 50.0, "{cost}");
        assert_eq!(estimate_cost("openai", "gateway-only-name", &usage), None);
    }

    /// Three 80K calls reported together are three calls at the usual rate, not one request past
    /// the long-context threshold; one request of that size costs more.
    #[test]
    fn a_sum_of_calls_is_priced_as_calls_and_not_as_one_long_request() {
        let cost = |usage: &crate::Usage| estimate_cost("anthropic", "claude-sonnet-4-5", usage).unwrap();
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
            estimate_cost("anthropic", "claude-sonnet-4-5", &crate::Usage { input, calls, ..Default::default() })
                .unwrap()
        };
        let separate = cost(190_000, 1) + cost(230_000, 1);
        let averaged = cost(420_000, 2);
        assert!(averaged > separate, "{averaged} against {separate}");
    }
}

#[cfg(test)]
#[test]
fn a_signed_in_card_review_omits_the_output_cap() {
    use crate::chatgpt::{Grant, PLAN_SCOPE, Signed};
    use crate::fake::{self, FakeModel, Tokens};
    let server = FakeModel::start(vec![fake::responses_turn(&["ALLOW"], &[], Tokens::default())]);
    let mut config = Config::new(crate::Format::Responses, &server.url, crate::Secret::new("fixture"), "gpt-5");
    config.signed = Some(Signed::new(
        Grant {
            client_id: "fixture".into(),
            access: "fixture-access".into(),
            refresh: "fixture-refresh".into(),
            id_token: None,
            expires_at: i64::MAX,
            scope: PLAN_SCOPE.into(),
            email: None,
        },
        format!("{}/oauth/token", server.url),
        |_| {},
    ));
    let result = card_verdict(&config, "Review", "{}", || true);
    let sent = server.model_requests()[0].json();
    for key in ["max_output_tokens", "max_tokens", "max_completion_tokens"] {
        assert!(sent.get(key).is_none(), "unexpected {key}");
    }
    assert_eq!(result.unwrap().0, "ALLOW");
}
