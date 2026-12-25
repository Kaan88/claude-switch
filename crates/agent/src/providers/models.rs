//! A provider's models, and what is known of one: its window, its prices, its effort levels and
//! whether it takes pictures. The definition's own data goes before oi-kit's catalogue.

use oi_kit_provider_types::base::ModelInfo;
use oi_kit_provider_types::canonical::{CanonicalModel, Modality, maybe_get_canonical_model, strip_openrouter_variant};
use oi_kit_provider_types::errors::ProviderError;
use oi_kit_provider_types::formats::openai::supports_xai_reasoning_effort;
use oi_kit_provider_types::model::ModelConfig;
use oi_kit_providers::openrouter::OPENROUTER_KNOWN_MODELS;

use super::{Family, Key, Preset, find};
use crate::Config;
use crate::probe::{Listed, ModelRead};
use crate::provider::Client;

/// Sentinel model name placed in a probe client's declarative definition so oi-kit's internal
/// 404 fallback to static models can be detected without an extra request.
pub(super) const FALLBACK_SENTINEL: &str = "__cs_static_fallback_sentinel__";

/// The models asked for their window one by one, at most.
const ASKED: usize = 64;

/// The catalogue's entry for a model of provider `id`. The user's own endpoints go by
/// `anthropic` or `openai`, the names of those two providers here.
fn known(id: &str, model: &str) -> Option<CanonicalModel> {
    match find(id) {
        Some(p) => p.catalogues().find_map(|name| maybe_get_canonical_model(name, model)),
        None => maybe_get_canonical_model(id, model),
    }
}

fn declared<'a>(preset: &'a Preset, model: &str) -> Option<&'a ModelInfo> {
    preset.definition.as_ref()?.models.iter().find(|m| m.name == model)
}

/// Whether the model takes pictures; `None` when nobody says.
pub(crate) fn takes_pictures(id: &str, model: &str) -> Option<bool> {
    let preset = find(id);
    if preset.is_some_and(|p| p.family == Family::Snowflake) {
        return Some(false);
    }
    preset
        .and_then(|p| declared(p, model)?.supports_vision)
        .or_else(|| Some(known(id, model)?.modalities.input.contains(&Modality::Image)))
}

/// What a call cost in US dollars, by the catalogue's prices or the definition's. None for a
/// server of one's own, which the catalogue would price by the model's name.
pub(crate) fn price(id: &str, model: &str, usage: &crate::Usage) -> Option<f64> {
    use oi_kit_provider_types::conversation::token_usage::Usage;
    let preset = find(id);
    if preset.is_some_and(|p| p.key != Key::Needed) {
        return None;
    }
    let n = |v: u64| Some(i64::try_from(v).unwrap_or(i64::MAX));
    let counted = Usage {
        input_tokens: n(usage.input),
        output_tokens: n(usage.output),
        total_tokens: n(usage.input.saturating_add(usage.output)),
        // A cache count the endpoint did not give is left out, not priced as none.
        cache_read_input_tokens: usage.cache_read.and_then(n),
        cache_write_input_tokens: usage.cache_write.and_then(n),
        reasoning_tokens: None,
    };
    known(id, model)
        .and_then(|m| m.cost.estimate_cost(&counted))
        .or_else(|| {
            let m = declared(preset?, model)?;
            Some(m.input_token_cost? * usage.input as f64 + m.output_token_cost? * usage.output as f64)
        })
        .filter(|c| c.is_finite() && *c >= 0.0)
}

/// The effort levels worth offering: the catalogue's, for the models oi-kit sends a level to.
/// It has one level above high, so of `xhigh` and `max` only one is offered.
fn efforts(preset: &Preset, model: &str) -> Vec<String> {
    let Some(found) = known(&preset.id, model) else { return Vec::new() };
    let mut config = ModelConfig::new(model);
    config.reasoning = found.reasoning;
    let sent = match preset.family {
        Family::OpenAi => {
            config.openai_reasoning_for_model(model) || supports_xai_reasoning_effort(model) || preset.id == "meta"
        }
        Family::Ollama | Family::Snowflake => false,
        _ => found.reasoning == Some(true),
    };
    let listed = found.reasoning_efforts.filter(|_| sent).unwrap_or_default();
    let has = |level: &str| listed.iter().any(|l| l == level);
    ["low", "medium", "high", "xhigh", "max"]
        .into_iter()
        .filter(|level| has(level) && !(*level == "xhigh" && has("max")))
        .map(str::to_owned)
        .collect()
}

pub(super) fn window(preset: &Preset, model: &str) -> Option<u64> {
    // Ollama chooses its own window at runtime.
    if preset.family == Family::Ollama {
        return None;
    }
    let declared = declared(preset, model).and_then(|m| m.context_limit).filter(|w| *w > 0);
    declared.or_else(|| Some(known(&preset.id, model)?.limit.context)).map(|w| w as u64)
}

/// What Settings keeps of a model named `id`.
pub(crate) fn listed(preset: &Preset, id: String) -> Listed {
    let window = window(preset, &id);
    Listed {
        window,
        live_window: false,
        efforts: efforts(preset, &id),
        image_input: None,
        default_effort: None,
        gateway_provider: None,
        id,
    }
}

/// The provider's models, newest first where dates are known: its own list (text models that can
/// call tools, as oi-kit picks them), else the definition's.
pub(crate) async fn list(
    client: &Client,
    preset: &Preset,
    config: &Config,
    named: &[String],
) -> Result<ModelRead, ProviderError> {
    let own_server = preset.family == Family::OpenAi && preset.key != Key::Needed;
    let raw_inventory = (preset.family == Family::OpenRouter || own_server)
        && preset.definition.as_ref().is_none_or(|d| d.dynamic_models != Some(false));
    let inventory = if raw_inventory { Some(super::client::inventory(config, preset).await) } else { None };
    let models = inventory
        .as_ref()
        .and_then(|body| body.as_ref().ok())
        .and_then(|body| body["data"].as_array().or_else(|| own_server.then(|| body.as_array()).flatten()));
    let (names, fallback) = match if let Some(models) = models {
        // Use the same inventory for both recommendations and windows. Recommendation rules
        // adapted from oi-kit (Apache-2.0), Provider::fetch_recommended_models and OpenRouter.
        let mut names: Vec<_> = models
            .iter()
            .filter_map(|m| {
                let id = m["id"].as_str()?;
                let usable = if preset.family == Family::OpenRouter {
                    m["supported_parameters"].as_array().is_some_and(|p| p.iter().any(|v| v == "tools"))
                } else {
                    // By the provider's own name: the client is named by its connection
                    // (`provider::responses_identity`), which knows no model.
                    client.provider.skip_canonical_filtering()
                        || known(&preset.id, id)
                            .is_none_or(|m| m.modalities.input.contains(&Modality::Text) && m.tool_call)
                };
                usable.then(|| id.to_owned())
            })
            .collect();
        if own_server && names.is_empty() {
            names.extend(models.iter().filter_map(|m| m["id"].as_str().map(str::to_owned)));
            names.sort();
        } else {
            names.sort_by_cached_key(|id| {
                (std::cmp::Reverse(known(&preset.id, id).and_then(|m| m.release_date)), id.clone())
            });
        }
        Ok(names)
    } else if let Some(inventory) = &inventory {
        Err(ProviderError::RequestFailed(match inventory {
            Err(e) => e.to_string(),
            Ok(_) => "Missing models array in JSON response".to_owned(),
        }))
    } else {
        client.provider.fetch_recommended_models(false).await
    } {
        Ok(names) if names.iter().any(|n| n == FALLBACK_SENTINEL) => match &preset.definition {
            Some(d) if !d.models.is_empty() => (d.models.iter().map(|m| m.name.clone()).collect(), true),
            _ => (Vec::new(), true),
        },
        // oi-kit falls back to the definition's list on a 404 only; some servers answer an
        // unknown path with another refusal.
        Err(ProviderError::RequestFailed(why)) => match &preset.definition {
            Some(d) if !d.models.is_empty() => (d.models.iter().map(|m| m.name.clone()).collect(), true),
            _ => return Err(ProviderError::RequestFailed(why)),
        },
        other => (other?, false),
    };
    let mut out: Vec<Listed> = Vec::new();
    for id in names {
        if !id.is_empty() && !out.iter().any(|l| l.id == id) {
            let mut item = listed(preset, id);
            let entry = models.and_then(|entries| entries.iter().find(|m| m["id"] == item.id));
            item.image_input = entry.and_then(crate::probe::image_input);
            item.gateway_provider = entry.and_then(crate::probe::gateway_provider);
            out.push(item);
        }
    }
    if preset.family == Family::OpenRouter {
        // Hundreds, by name: oi-kit's own picks first, then the newest.
        let place = |id: &str| OPENROUTER_KNOWN_MODELS.iter().position(|k| *k == id).unwrap_or(usize::MAX);
        let date = |id: &str| known(&preset.id, id).and_then(|m| m.release_date).unwrap_or_default();
        out.sort_by_cached_key(|l| (place(&l.id), std::cmp::Reverse(date(&l.id)), l.id.clone()));
    }
    let mut first = Vec::new();
    let mut kept = Vec::new();
    for name in named {
        if first.len() == ASKED {
            break;
        }
        if first.iter().any(|l: &Listed| l.id == *name) {
            continue;
        }
        first.push(match out.iter().position(|l| l.id == *name) {
            Some(i) => out.remove(i),
            None => {
                let mut item = listed(preset, name.clone());
                match models.and_then(|entries| entries.iter().find(|m| m["id"] == item.id)) {
                    // Listed, but not among the models recommended above.
                    Some(entry) => item.gateway_provider = crate::probe::gateway_provider(entry),
                    None => kept.push(name.clone()),
                }
                item
            }
        });
    }
    first.append(&mut out);
    let mut out = first;
    if matches!(preset.family, Family::Azure | Family::Databricks) {
        // An alias may have a different window from a catalogue model with the same name.
        let info = out.iter().take(ASKED).map(|l| client.provider.fetch_model_info(&l.id));
        let info = futures::future::join_all(info).await;
        for (listed, info) in out.iter_mut().zip(info) {
            if let Ok(info) = info
                && let Some(window) = info.context_limit
                && info.resolved_model.as_deref().is_some_and(|model| model != listed.id)
            {
                listed.window = Some(window as u64);
                listed.live_window = true;
            }
        }
    }
    // A server of one's own says what window it runs a model with, which goes before the model's
    // largest. OpenRouter prefers a live exact variant over a catalogue entry for the base model.
    let mut base_windows = std::collections::BTreeMap::new();
    if let Some(models) = models {
        for model in out.iter_mut().take(ASKED) {
            let entry = models.iter().find(|entry| entry["id"].as_str() == Some(&model.id));
            let live = if own_server {
                // The sole loaded model may be listed by its file path in llama.cpp.
                entry
                    .or(match models.as_slice() {
                        [only] => Some(only),
                        _ => None,
                    })
                    .and_then(|entry| entry["meta"]["n_ctx"].as_u64())
            } else {
                entry.and_then(|entry| entry["context_length"].as_u64())
            };
            if let Some(live) = live.filter(|w| *w > 0) {
                model.window = Some(live);
                model.live_window = true;
            } else if !own_server
                && model.window.is_none()
                && let Some(base) = strip_openrouter_variant(&model.id)
                && let Some(entry) = models.iter().find(|entry| entry["id"].as_str() == Some(base))
                && let Some(size) = entry["context_length"].as_u64().filter(|w| *w > 0)
            {
                model.window = Some(size);
                base_windows.insert(base.to_owned(), size);
            }
        }
    }
    Ok(ModelRead { models: out, kept, base_windows, speed_tiers: Default::default(), fallback })
}
