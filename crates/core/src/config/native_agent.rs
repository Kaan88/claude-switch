//! Settings › Native agent: the gateway's endpoints the native agent tab talks to
//! (docs/NATIVE-AGENT-PLAN.md, N6). Stored under `nativeAgent` in the settings file. The API key
//! is never here: it is in the system's credential store ([`crate::secret`]) or, when the user
//! names one, in an environment variable (D4).
//!
//! ```json
//! "nativeAgent": {"endpoints": [
//!   {"name": "Claude", "format": "anthropic", "baseUrl": "http://gw:8080",
//!    "keyEnv": null, "models": [{"id": "sonnet[1m]", "contextWindow": 1000000}]}
//! ]}
//! ```

use serde_json::{Value, json};

/// The wire format an endpoint speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Format {
    /// OpenAI Chat Completions, for GPT models.
    #[default]
    OpenAi,
    /// Anthropic Messages, for Claude models.
    Anthropic,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Format::OpenAi => "openai",
            Format::Anthropic => "anthropic",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Model {
    /// The id as the gateway lists it.
    pub id: String,
    /// Set by the user; empty means the catalogue's number, when it knows the model (D8).
    pub context_window: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Endpoint {
    /// Unique among the endpoints; also names its key in the credential store.
    pub name: String,
    pub format: Format,
    pub base_url: String,
    /// An environment variable that holds the key, instead of the credential store.
    pub key_env: Option<String>,
    pub models: Vec<Model>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct NativeAgent {
    pub endpoints: Vec<Endpoint>,
}

/// Bounds on what is read back, so a damaged file cannot make a huge list.
const MAX_ENDPOINTS: usize = 16;
const MAX_MODELS: usize = 64;
/// The largest context window taken: ten million tokens.
const MAX_WINDOW: u64 = 10_000_000;

impl NativeAgent {
    pub(super) fn read(v: &Value) -> Self {
        let mut endpoints: Vec<Endpoint> = Vec::new();
        for e in v["endpoints"].as_array().into_iter().flatten().take(MAX_ENDPOINTS) {
            let name = e["name"].as_str().map(str::trim).unwrap_or_default();
            let base_url = e["baseUrl"].as_str().map(str::trim).unwrap_or_default();
            if name.is_empty() || base_url.is_empty() || endpoints.iter().any(|x| x.name == name) {
                continue;
            }
            let format = if e["format"] == "anthropic" { Format::Anthropic } else { Format::OpenAi };
            let key_env = e["keyEnv"].as_str().map(str::trim).filter(|s| valid_env(s)).map(str::to_owned);
            let mut models: Vec<Model> = Vec::new();
            for m in e["models"].as_array().into_iter().flatten().take(MAX_MODELS) {
                let Some(id) = m["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
                if models.iter().any(|x| x.id == id) {
                    continue;
                }
                let context_window = m["contextWindow"].as_u64().filter(|w| (1_000..=MAX_WINDOW).contains(w));
                models.push(Model { id: id.to_owned(), context_window });
            }
            endpoints.push(Endpoint { name: name.to_owned(), format, base_url: base_url.to_owned(), key_env, models });
        }
        NativeAgent { endpoints }
    }

    pub(super) fn json(&self) -> Value {
        let endpoints: Vec<Value> = self
            .endpoints
            .iter()
            .map(|e| {
                json!({
                    "name": e.name,
                    "format": e.format.name(),
                    "baseUrl": e.base_url,
                    "keyEnv": e.key_env,
                    "models": e.models.iter().map(|m| json!({"id": m.id, "contextWindow": m.context_window})).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({ "endpoints": endpoints })
    }
}

/// Where a native tab's conversation is kept: `<settings folder>/native/<folder>/<session>.jsonl`,
/// outside every Claude account folder, so the session scan does not list it. `<folder>` is the
/// folder's last name and a hash of its comparison key, so two folders never share one.
pub fn native_history(roots: &crate::Roots, folder: &std::path::Path, session: &str) -> std::path::PathBuf {
    let key = crate::sessions::folder_key(folder);
    // FNV-1a: stable across runs and versions, unlike the standard library's hasher.
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let name: String = crate::sessions::folder_name(folder)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(40)
        .collect();
    let session: String = session.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    roots.config_file().with_file_name("native").join(format!("{name}-{hash:016x}")).join(format!("{session}.jsonl"))
}

/// A plain variable name: letters, digits and `_`, not starting with a digit.
pub fn valid_env(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_history_path_is_per_folder_and_safe() {
        let roots = crate::Roots { home: "/h".into(), appdata: "/a".into() };
        let one = native_history(&roots, std::path::Path::new("/work/My App"), "ses_1");
        let two = native_history(&roots, std::path::Path::new("/other/My App"), "ses_1");
        assert_ne!(one.parent(), two.parent());
        assert!(one.ends_with("ses_1.jsonl") && one.starts_with("/a/claude-switch/native"), "{}", one.display());
        let odd = native_history(&roots, std::path::Path::new("/w"), "../../x");
        assert!(odd.ends_with("x.jsonl"), "{}", odd.display());
    }

    #[test]
    fn endpoints_round_trip_and_damaged_entries_are_dropped() {
        let saved = NativeAgent {
            endpoints: vec![
                Endpoint {
                    name: "Claude".into(),
                    format: Format::Anthropic,
                    base_url: "http://gw:8080".into(),
                    key_env: None,
                    models: vec![Model { id: "sonnet[1m]".into(), context_window: Some(1_000_000) }],
                },
                Endpoint {
                    name: "GPT".into(),
                    format: Format::OpenAi,
                    base_url: "http://gw:8080/v1".into(),
                    key_env: Some("GATEWAY_KEY".into()),
                    models: vec![Model { id: "gpt-6.2-sol".into(), context_window: None }],
                },
            ],
        };
        assert_eq!(NativeAgent::read(&saved.json()), saved);
        assert_eq!(NativeAgent::read(&Value::Null), NativeAgent::default());
        let odd = json!({"endpoints": [
            {"name": "", "baseUrl": "x"},
            {"name": "A", "baseUrl": "http://a", "keyEnv": "not a name; rm -rf", "models": [{"id": "m", "contextWindow": 5}, {"id": "m"}]},
            {"name": "A", "baseUrl": "http://dup"}
        ]});
        let read = NativeAgent::read(&odd);
        assert_eq!(read.endpoints.len(), 1);
        assert_eq!(read.endpoints[0].key_env, None);
        assert_eq!(read.endpoints[0].models, vec![Model { id: "m".into(), context_window: None }]);
    }

    #[test]
    fn no_key_is_ever_written() {
        let text =
            NativeAgent::read(&json!({"endpoints": [{"name": "A", "baseUrl": "http://a", "apiKey": "sk-secret"}]}))
                .json()
                .to_string();
        assert!(!text.contains("sk-secret"));
    }
}
