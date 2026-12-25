//! The faster versions of a ChatGPT sign-in's models, as its model list names them
//! (`service_tiers`; docs/NATIVE-CHATGPT-SIGNIN.md, "Fast and Ultrafast").
//!
//! A version is no model of its own: the request names the real model and the tier beside it. So
//! the tiers are kept beside the endpoint's models, and never in its model list, from which
//! defaults, writers and reviewers are chosen. An older Switch does not read them, offers the
//! models alone, and leaves the tiers out when it saves the settings: a file without them says
//! nothing of them ([`NativeAgent::keep_speed_tiers`]), while an empty list says there are none.
//!
//! What a tab, a subagent's record or a history saves for a version is an id no listed model has:
//! the model, [`MARK`] and the tier's id. It is shown as the gateway names such a version,
//! `gpt-6.2-sol-fast`.

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::native_agent::{Endpoint, NativeAgent};

/// Between the model and the tier in a version's id. It names the request field it stands for.
const MARK: &str = "?service_tier=";
/// More than any model has, so a damaged list cannot make a long menu.
const MAX_TIERS: usize = 8;
const MAX_ID: usize = 32;
const MAX_NOTE: usize = 160;
/// Values of the request field that are not a faster way to run a model.
const NOT_FASTER: [&str; 4] = ["auto", "default", "flex", "standard"];

/// A speed the list offers one model at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeedTier {
    /// What the request's `service_tier` is set to.
    pub id: String,
    /// The list's own words for it ("2x speed, increased usage").
    pub note: Option<String>,
}

impl SpeedTier {
    /// `None` for an id that cannot be one, and for one that is not faster.
    pub fn new(id: &str, note: Option<&str>) -> Option<Self> {
        let id = id.trim();
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        if id.is_empty() || id.len() > MAX_ID || !id.chars().all(plain) || NOT_FASTER.contains(&id) {
            return None;
        }
        let words = |text: &str| {
            let line = text.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty());
            line.collect::<Vec<_>>().join(" ").chars().take(MAX_NOTE).collect::<String>()
        };
        Some(Self { id: id.to_owned(), note: note.map(words).filter(|note| !note.is_empty()) })
    }

    /// A list's or a settings file's tiers: an array, or one alone.
    pub fn read(value: &Value) -> Vec<Self> {
        let one = std::slice::from_ref(value);
        let mut out: Vec<Self> = Vec::new();
        for tier in value.as_array().map_or(one, Vec::as_slice).iter().take(MAX_TIERS) {
            let note = tier["description"].as_str().or(tier["note"].as_str());
            let Some(tier) = tier["id"].as_str().or(tier.as_str()).and_then(|id| Self::new(id, note)) else { continue };
            if !out.iter().any(|t| word(&t.id) == word(&tier.id)) {
                out.push(tier);
            }
        }
        out
    }
}

/// Each model's tiers, by the model's id.
pub type SpeedTiers = BTreeMap<String, Vec<SpeedTier>>;

/// One faster version of a model, as it is offered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelVersion {
    /// What is saved when it is chosen.
    pub id: String,
    /// What it is called: `gpt-6.2-sol-fast`.
    pub name: String,
    pub note: Option<String>,
}

/// How a tier is called: Codex names `priority` Fast (its `ServiceTier::request_value`), and so
/// does the list. The others are called by their id.
fn word(tier: &str) -> &str {
    if tier == "priority" { "fast" } else { tier }
}

/// The model and the tier of a version's id; `None` for the id of a model.
pub fn split_version(id: &str) -> Option<(&str, &str)> {
    id.split_once(MARK).filter(|(model, tier)| !model.is_empty() && !tier.is_empty())
}

/// How a model or a version of one is written wherever its id would be shown.
pub fn shown_model(id: &str) -> Cow<'_, str> {
    match split_version(id) {
        Some((model, tier)) => format!("{model}-{}", word(tier)).into(),
        None => id.into(),
    }
}

impl Endpoint {
    /// The faster versions of `model`, one of the endpoint's.
    pub fn versions_of(&self, model: &str) -> Vec<ModelVersion> {
        let tiers = self.speed_tiers.as_ref().filter(|_| self.chatgpt).and_then(|tiers| tiers.get(model));
        let tiers = tiers.map_or(&[][..], Vec::as_slice);
        tiers
            .iter()
            .map(|tier| {
                let id = format!("{model}{MARK}{}", tier.id);
                let name = shown_model(&id).into_owned();
                // A listed model may have that very name.
                let taken = self.models.iter().any(|m| m.id.eq_ignore_ascii_case(&name));
                let name = if taken { format!("{model} ({})", word(&tier.id)) } else { name };
                ModelVersion { id, name, note: tier.note.clone() }
            })
            .collect()
    }

    /// The faster versions of all its models, in the models' order.
    pub fn versions(&self) -> Vec<ModelVersion> {
        self.models.iter().flat_map(|m| self.versions_of(&m.id)).collect()
    }

    /// Whether `id` can be chosen here now: a model it lists, or a version of one.
    pub fn offers(&self, id: &str) -> bool {
        self.models.iter().any(|m| m.id == id)
            || split_version(id).is_some_and(|(model, _)| {
                self.models.iter().any(|m| m.id == model) && self.versions_of(model).iter().any(|v| v.id == id)
            })
    }

    /// The model whose window, efforts and pictures hold for `id`.
    pub fn base_of<'a>(&self, id: &'a str) -> &'a str {
        split_version(id).filter(|_| self.chatgpt).map_or(id, |(model, _)| model)
    }

    /// `None` for a file that does not say.
    pub(super) fn read_speed_tiers(value: &Value) -> Option<SpeedTiers> {
        let models = value.as_object()?.iter().map(|(model, tiers)| (model.clone(), SpeedTier::read(tiers)));
        Some(models.filter(|(_, tiers)| !tiers.is_empty()).collect())
    }

    /// `None` where no list was read, so the file of anyone without a sign-in stays as it was.
    pub(super) fn speed_tiers_json(&self) -> Option<Value> {
        let row = |tier: &SpeedTier| json!({"id": tier.id, "note": tier.note});
        let models = self.speed_tiers.as_ref()?.iter();
        Some(Value::Object(models.map(|(model, tiers)| (model.clone(), tiers.iter().map(row).collect())).collect()))
    }
}

impl NativeAgent {
    /// These settings come from a file; `known` are the ones this window had. Where an older Switch
    /// saved the file, it says nothing of an endpoint's tiers, and what is known of them stays.
    pub fn keep_speed_tiers(&mut self, known: &NativeAgent) {
        for endpoint in self.endpoints.iter_mut().filter(|e| e.chatgpt && e.speed_tiers.is_none()) {
            if let Some(same) = known.endpoints.iter().find(|e| e.fits(endpoint)) {
                endpoint.speed_tiers.clone_from(&same.speed_tiers);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::NativeModel;
    use super::*;

    fn plan(models: &[&str]) -> Endpoint {
        let tiers = json!([
            {"id": "priority", "name": "Fast", "description": "2x speed, increased usage"},
            {"id": "ultrafast", "name": "Ultrafast", "description": "The fastest available responses."}
        ]);
        Endpoint {
            name: "ChatGPT".into(),
            base_url: "https://api.example".into(),
            format: super::super::NativeFormat::Responses,
            chatgpt: true,
            models: models.iter().map(|id| NativeModel { id: (*id).into(), ..Default::default() }).collect(),
            speed_tiers: Some([("gpt-6.2-sol".to_owned(), SpeedTier::read(&tiers))].into()),
            ..Default::default()
        }
    }

    fn names(e: &Endpoint) -> Vec<String> {
        e.versions().into_iter().map(|v| v.name).collect()
    }

    #[test]
    fn a_version_is_named_as_the_gateway_names_it_and_belongs_to_its_model() {
        let e = plan(&["gpt-6.2-sol", "gpt-6-luna"]);
        assert_eq!(names(&e), ["gpt-6.2-sol-fast", "gpt-6.2-sol-ultrafast"]);
        let fast = &e.versions()[0];
        assert_eq!(split_version(&fast.id), Some(("gpt-6.2-sol", "priority")));
        assert_eq!(fast.note.as_deref(), Some("2x speed, increased usage"));
        assert_eq!((e.base_of(&fast.id), &*shown_model(&fast.id)), ("gpt-6.2-sol", "gpt-6.2-sol-fast"));
        assert!(e.offers(&fast.id) && e.offers("gpt-6-luna"));
        assert!(!e.offers("gpt-6.2-sol-fast"), "the name alone is no id");
        assert!(!e.offers("gpt-6-luna?service_tier=priority"), "the list does not name it");
        // Not for an endpoint with a key, whatever its file says, nor for a model that is gone.
        assert!(Endpoint { chatgpt: false, ..e.clone() }.versions().is_empty());
        assert!(Endpoint { models: Vec::new(), ..e }.versions().is_empty());
    }

    #[test]
    fn a_listed_model_that_ends_in_fast_keeps_its_name() {
        let e = plan(&["gpt-6.2-sol", "gpt-6.2-sol-fast"]);
        assert_eq!(names(&e), ["gpt-6.2-sol (fast)", "gpt-6.2-sol-ultrafast"]);
        assert_eq!(e.base_of("gpt-6.2-sol-fast"), "gpt-6.2-sol-fast");
        assert!(e.offers("gpt-6.2-sol-fast"));
        assert!(e.versions().iter().all(|v| v.id != "gpt-6.2-sol-fast"));
    }

    #[test]
    fn tiers_are_read_from_a_list_or_one_alone_and_only_faster_ones() {
        let ids = |v: Value| SpeedTier::read(&v).into_iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(ids(json!({"id": "priority", "name": "Fast"})), ["priority"]);
        assert_eq!(ids(json!("priority")), ["priority"]);
        assert_eq!(ids(json!([{"id": "default"}, {"id": "flex"}, {"id": "bad id"}, {}, 3])), [""; 0]);
        assert_eq!(ids(json!(null)), [""; 0]);
        assert_eq!(ids(json!([{"id": "priority"}, {"id": "priority"}])), ["priority"]);
    }

    #[test]
    fn versions_are_saved_beside_the_models_and_old_files_have_none() {
        let mut e = plan(&["gpt-6.2-sol"]);
        let cfg = NativeAgent { endpoints: vec![e.clone()], ..Default::default() };
        let saved = cfg.json();
        assert_eq!(NativeAgent::read(&saved).endpoints, cfg.endpoints);
        // An older Switch reads `models` alone: no name there that it would send.
        let row = &saved["endpoints"][0];
        assert_eq!(row["models"].as_array().unwrap().len(), 1);
        assert_eq!(row["models"][0]["id"], "gpt-6.2-sol");
        assert!(!row["models"].to_string().contains("service_tier") && !row["models"].to_string().contains("priority"));

        let mut old = saved.clone();
        old["endpoints"][0].as_object_mut().unwrap().remove("speedTiers");
        let read = NativeAgent::read(&old);
        assert_eq!(read.endpoints[0].models, cfg.endpoints[0].models);
        assert!(read.endpoints[0].versions().is_empty());
        for odd in [json!(3), json!([]), json!({"gpt-6.2-sol": 3}), json!({"gpt-6.2-sol": [null]})] {
            old["endpoints"][0]["speedTiers"] = odd;
            assert!(NativeAgent::read(&old).endpoints[0].versions().is_empty());
        }

        e.speed_tiers = None;
        let plain = NativeAgent { endpoints: vec![e], ..Default::default() }.json();
        assert!(plain["endpoints"][0].get("speedTiers").is_none());
    }
}
