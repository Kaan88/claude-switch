//! Native endpoints on a provider of oi-kit's list (the list itself is in the agent crate:
//! `claude_switch_agent::providers`). Kept apart from the user's own endpoints, under
//! `nativeProviders` at the top of the settings file, because of older versions of Switch: one
//! that does not know the key leaves it as it is, while an entry among `nativeAgent.endpoints`
//! would be read there as a gateway, sent the gateway's header and saved again without its
//! provider.
//!
//! ```json
//! "nativeProviders": [
//!   {"name": "Groq", "provider": "groq", "values": {}, "baseUrl": "https://api.groq.com/…",
//!    "keyEnv": null, "typed": [], "coldMinutes": null, "models": [{"id": "openai/gpt-oss-120b"}]}
//! ]
//! ```
//!
//! An entry whose provider this version does not know is kept and shown, but cannot be used.

use serde_json::{Value, json};

use super::native_agent::{Endpoint, Format, MAX_ENDPOINTS, NativeAgent, models_json, read_cold_minutes, read_models};

/// The provider behind an [`Endpoint`], in place of an address and format of the user's own.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Provider {
    /// Its name in oi-kit's list.
    pub id: String,
    /// What the user typed for it besides the key (a host, a region's address), by field.
    pub values: Vec<(String, String)>,
    /// Models the user named, which the provider's list may lack: kept when the list is read again.
    pub typed: Vec<String>,
    /// Credential name when it differs from the endpoint's display name.
    pub key_name: Option<String>,
    /// The first key save has not yet been confirmed.
    pub key_pending: bool,
}

const MAX_VALUES: usize = 16;

impl Endpoint {
    /// The credential store's name for its key. A provider's has one of its own, so an older
    /// Switch, where an endpoint of the user's may have the same name, never takes the key for
    /// that endpoint's and sends it to another address.
    pub fn secret(&self) -> String {
        match &self.provider {
            Some(p) => format!("provider/{}", p.key_name.as_deref().unwrap_or(&self.name)),
            None => self.name.clone(),
        }
    }
}

impl NativeAgent {
    /// Adds an endpoint where the file will have it, the user's own before the providers, and
    /// gives its place.
    pub fn add_endpoint(&mut self, mut e: Endpoint) -> usize {
        if let Some(p) = &mut e.provider {
            let original = p.key_name.as_deref().unwrap_or(&e.name);
            let keys = || {
                let providers = self.endpoints.iter().filter_map(|x| Some((x, x.provider.as_ref()?)));
                providers.map(|(x, p)| p.key_name.as_deref().unwrap_or(&x.name))
            };
            // One that differs only by case is kept as it is: it may have shared that key all along.
            if keys().any(|other| other == original) {
                // Windows would keep one key for names that differ only by case.
                let free = |key: &String| !keys().any(|other| other.to_lowercase() == key.to_lowercase());
                p.key_name = (2..).map(|n| format!("{original} {n}")).find(free);
            }
        }
        let at = match e.provider {
            Some(_) => self.endpoints.len(),
            None => self.endpoints.iter().position(|x| x.provider.is_some()).unwrap_or(self.endpoints.len()),
        };
        self.endpoints.insert(at, e);
        at
    }

    /// Adds the endpoints of `nativeProviders`. One whose name an endpoint of the user's has
    /// (added by an older Switch, which did not see it) goes by another.
    pub(super) fn with_providers(mut self, v: &Value) -> Self {
        for e in v.as_array().into_iter().flatten().take(MAX_ENDPOINTS) {
            let text = |k: &str| e[k].as_str().map(str::trim).unwrap_or_default().to_owned();
            let (original, id) = (text("name"), text("provider"));
            if original.is_empty() || id.is_empty() {
                continue;
            }
            let taken = |n: &str| self.endpoints.iter().any(|x| x.name == n);
            let name = std::iter::once(original.clone())
                .chain((2..).map(|n| format!("{original} {n}")))
                .find(|n| !taken(n))
                .unwrap_or_default();
            let values = e["values"].as_object().into_iter().flatten().take(MAX_VALUES);
            let values = values.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect();
            let typed = e["typed"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_owned));
            let saved = text("keyName");
            let saved = if saved.is_empty() { original } else { saved };
            let key_name = (saved != name).then_some(saved);
            let key_env = Some(text("keyEnv")).filter(|k| super::valid_env(k));
            let env_origin_unverified = e["envOriginUnverified"] == true && key_env.is_some();
            self.add_endpoint(Endpoint {
                name,
                format: Format::Provider,
                base_url: text("baseUrl"),
                key_env,
                env_origin_unverified,
                chatgpt: false,
                models: read_models(&e["models"]),
                speed_tiers: Default::default(),
                cold_minutes: read_cold_minutes(&e["coldMinutes"]),
                provider: Some(Provider {
                    id,
                    values,
                    typed: typed.collect(),
                    key_name,
                    key_pending: e["keyPending"] == true,
                }),
            });
        }
        self
    }

    pub(super) fn providers_json(&self) -> Value {
        let list = self.endpoints.iter().filter_map(|e| {
            let p = e.provider.as_ref()?;
            let values: serde_json::Map<String, Value> =
                p.values.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
            let mut row = json!({
                "name": e.name,
                "provider": p.id,
                "values": values,
                "baseUrl": e.base_url,
                "keyEnv": e.key_env,
                "typed": p.typed,
                "keyName": p.key_name,
                "coldMinutes": e.cold_minutes,
                "models": models_json(&e.models),
            });
            if p.key_pending {
                row["keyPending"] = json!(true);
            }
            if e.env_origin_unverified && e.key_env.is_some() {
                row["envOriginUnverified"] = json!(true);
            }
            Some(row)
        });
        list.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{NativeModel, load, save, save_changes};
    use crate::util::read_json;
    use crate::util::testing::{TempDir, put};

    fn groq(name: &str) -> Endpoint {
        Endpoint {
            name: name.into(),
            format: Format::Provider,
            base_url: "https://api.groq.com/openai/v1/chat/completions".into(),
            models: vec![NativeModel {
                id: "m".into(),
                window: crate::config::ModelWindow { typed: Some(8_000), ..Default::default() },
                efforts: vec!["low".into()],
                image_input: None,
                gateway_provider: None,
                default_effort: None,
            }],
            provider: Some(Provider {
                id: "groq".into(),
                values: vec![("X_HOST".into(), "http://h".into())],
                typed: vec!["m".into()],
                key_name: None,
                key_pending: false,
            }),
            ..Endpoint::default()
        }
    }

    fn own(name: &str) -> Endpoint {
        Endpoint { name: name.into(), base_url: "http://gw".into(), ..Endpoint::default() }
    }

    #[test]
    fn providers_are_saved_apart_from_the_users_own_endpoints() {
        let t = TempDir::new("cfg-native-providers");
        let roots = t.roots();
        let mut c = load(&roots);
        assert_eq!(c.native_agent.add_endpoint(groq("Groq")), 0);
        assert_eq!(c.native_agent.add_endpoint(own("Mine")), 0, "before the providers, as the file has them");
        save(&roots, &c).unwrap();
        assert_eq!(load(&roots), c);
        let raw = read_json(&roots.config_file()).unwrap();
        assert_eq!(raw["nativeAgent"]["endpoints"].as_array().unwrap().len(), 1, "{raw}");
        assert!(!raw["nativeAgent"].to_string().contains("groq"), "an older Switch never reads it as a gateway");
        assert_eq!(raw["nativeProviders"][0]["provider"], "groq");
        assert_eq!((groq("Groq").secret(), own("Groq").secret()), ("provider/Groq".into(), "Groq".into()));
    }

    #[test]
    fn an_older_switch_keeps_them_and_a_name_it_gave_twice_does_not_lose_one() {
        let t = TempDir::new("cfg-native-providers-old");
        let roots = t.roots();
        // What an older version leaves: its own endpoint of the same name, the key it does not
        // know untouched, and a provider only a newer version knows.
        put(
            &roots.config_file(),
            r#"{"nativeAgent":{"endpoints":[{"name":"Groq","baseUrl":"http://gw"}]},"nativeProviders":[
                {"name":"Groq","provider":"groq"},{"name":"New","provider":"from-the-future","keyEnv":"a b"},
                {"name":"","provider":"x"},{"name":"No provider"}]}"#,
        );
        let before = load(&roots);
        let names: Vec<_> = before.native_agent.endpoints.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Groq", "Groq 2", "New"]);
        assert!(before.native_agent.endpoints[2].key_env.is_none());
        let mut edited = before.clone();
        edited.show_hidden = !before.show_hidden;
        save_changes(&roots, &before, &edited).unwrap();
        let raw = read_json(&roots.config_file()).unwrap();
        assert_eq!(raw["nativeProviders"][1]["provider"], "from-the-future");
    }

    #[test]
    fn a_provider_renamed_on_load_keeps_its_credential_identity() {
        let old = NativeAgent { endpoints: vec![own("Groq")], ..NativeAgent::default() }
            .with_providers(&json!([{"name": "Groq", "provider": "groq"}]));
        assert_eq!(old.endpoints[1].name, "Groq 2");
        assert_eq!(old.endpoints[1].secret(), "provider/Groq");
        let mut reopened = NativeAgent::default().with_providers(&old.providers_json());
        assert_eq!(reopened.endpoints[0].secret(), "provider/Groq");
        let index = reopened.add_endpoint(groq("Groq"));
        assert_ne!(reopened.endpoints[index].secret(), reopened.endpoints[0].secret());
    }

    #[test]
    fn a_key_name_given_on_load_is_not_another_ones_in_other_case() {
        let row = |name: &str| json!({"name": name, "provider": "groq"});
        let agent =
            NativeAgent::default().with_providers(&json!([row("Groq"), row("groq 2"), row("Groq"), row("GROQ")]));
        let secrets: Vec<_> = agent.endpoints.iter().map(Endpoint::secret).collect();
        assert_eq!(secrets, ["provider/Groq", "provider/groq 2", "provider/Groq 3", "provider/GROQ"]);
    }

    #[test]
    fn a_save_from_the_gateway_only_schema_leaves_provider_cold_waits() {
        let t = TempDir::new("cfg-provider-waits-old");
        let roots = t.roots();
        put(
            &roots.config_file(),
            r#"{"nativeAgent":{"endpoints":[{"name":"Gateway","baseUrl":"http://gw"}]},"nativeProviders":[
                {"name":"Groq","provider":"groq","coldMinutes":17},
                {"name":"Second","provider":"groq","coldMinutes":41}]}"#,
        );
        let mut before = load(&roots);
        before.native_agent.endpoints.retain(|e| e.provider.is_none());
        let mut edited = before.clone();
        edited.native_agent.endpoints[0].base_url = "http://new-gw".into();
        save_changes(&roots, &before, &edited).unwrap();
        let after = load(&roots);
        assert_eq!(after.native_agent.endpoints[0].base_url, "http://new-gw");
        assert_eq!(after.native_agent.endpoints[1].cold_minutes, Some(17));
        assert_eq!(after.native_agent.endpoints[2].cold_minutes, Some(41));
    }
}
