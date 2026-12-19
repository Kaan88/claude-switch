//! Settings › Native agent: the gateway's endpoints the native agent tab talks to
//! (docs/NATIVE-AGENT-PLAN.md, N6). Stored under `nativeAgent` in the settings file. The API key
//! is never here: it is in the system's credential store ([`crate::secret`]) or, when the user
//! names one, in an environment variable (D4).
//!
//! ```json
//! "nativeAgent": {"endpoints": [
//!   {"name": "Claude", "format": "anthropic", "baseUrl": "http://gw:8080",
//!    "keyEnv": null, "models": [{"id": "sonnet[1m]", "contextWindow": 1000000}]}
//! ], "rules": [
//!   {"folder": "C:\\work\\app", "kind": "command", "pattern": "cargo build"},
//!   {"folder": null, "kind": "path", "pattern": "docs/**"}
//! ]}
//! ```
//!
//! Rules (roadmap M2 P1) say what runs without asking: a command prefix or a path glob, for one
//! folder or (`folder: null`) for every folder.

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
    /// The effort levels the endpoint lists for it (`low` ... `max`), in its order; empty: the
    /// model picker offers none.
    pub efforts: Vec<String>,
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

/// What a saved rule covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleKind {
    /// A Bash command that starts with these words.
    Command,
    /// A Write or Edit of a path that matches this glob, relative to the folder.
    Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The folder it holds in; `None`: every folder.
    pub folder: Option<String>,
    pub kind: RuleKind,
    pub pattern: String,
}

impl Rule {
    /// Whether it holds in `folder`.
    pub fn holds_in(&self, folder: &std::path::Path) -> bool {
        self.folder
            .as_ref()
            .is_none_or(|f| crate::sessions::folder_key(std::path::Path::new(f)) == crate::sessions::folder_key(folder))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct NativeAgent {
    pub endpoints: Vec<Endpoint>,
    pub rules: Vec<Rule>,
}

/// Bounds on what is read back, so a damaged file cannot make a huge list.
const MAX_ENDPOINTS: usize = 16;
const MAX_MODELS: usize = 64;
const MAX_RULES: usize = 1024;
/// The effort levels the agent knows, as the gateway names them.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const MAX_PATTERN: usize = 1024;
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
                let efforts = m["efforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.as_str().filter(|e| EFFORTS.contains(e)).map(str::to_owned))
                    .collect();
                models.push(Model { id: id.to_owned(), context_window, efforts });
            }
            endpoints.push(Endpoint { name: name.to_owned(), format, base_url: base_url.to_owned(), key_env, models });
        }
        let mut rules: Vec<Rule> = Vec::new();
        for r in v["rules"].as_array().into_iter().flatten().take(MAX_RULES) {
            let kind = match r["kind"].as_str() {
                Some("command") => RuleKind::Command,
                Some("path") => RuleKind::Path,
                _ => continue,
            };
            let Some(pattern) =
                r["pattern"].as_str().map(str::trim).filter(|p| !p.is_empty() && p.len() <= MAX_PATTERN)
            else {
                continue;
            };
            let folder = r["folder"].as_str().filter(|f| std::path::Path::new(f).is_absolute()).map(str::to_owned);
            if r["folder"].is_string() && folder.is_none() {
                continue;
            }
            let rule = Rule { folder, kind, pattern: pattern.to_owned() };
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
        NativeAgent { endpoints, rules }
    }

    /// The rules that hold in `folder`, as command prefixes and path globs.
    pub fn rules_for(&self, folder: &std::path::Path) -> (Vec<String>, Vec<String>) {
        let mut commands = Vec::new();
        let mut paths = Vec::new();
        for r in self.rules.iter().filter(|r| r.holds_in(folder)) {
            match r.kind {
                RuleKind::Command => commands.push(r.pattern.clone()),
                RuleKind::Path => paths.push(r.pattern.clone()),
            }
        }
        (commands, paths)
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
                    "models": e.models.iter().map(|m| json!({"id": m.id, "contextWindow": m.context_window, "efforts": m.efforts})).collect::<Vec<_>>(),
                })
            })
            .collect();
        let rules: Vec<Value> = self
            .rules
            .iter()
            .map(|r| {
                let kind = match r.kind {
                    RuleKind::Command => "command",
                    RuleKind::Path => "path",
                };
                json!({"folder": r.folder, "kind": kind, "pattern": r.pattern})
            })
            .collect();
        json!({ "endpoints": endpoints, "rules": rules })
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
                    models: vec![Model {
                        id: "sonnet[1m]".into(),
                        context_window: Some(1_000_000),
                        efforts: vec!["low".into(), "max".into()],
                    }],
                },
                Endpoint {
                    name: "GPT".into(),
                    format: Format::OpenAi,
                    base_url: "http://gw:8080/v1".into(),
                    key_env: Some("GATEWAY_KEY".into()),
                    models: vec![Model { id: "gpt-6.2-sol".into(), context_window: None, efforts: Vec::new() }],
                },
            ],
            rules: Vec::new(),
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
        assert_eq!(read.endpoints[0].models, vec![Model { id: "m".into(), context_window: None, efforts: Vec::new() }]);
    }

    #[test]
    fn rules_round_trip_and_hold_in_their_folder() {
        let folder = if cfg!(windows) { r"C:\work\app" } else { "/work/app" };
        let saved = NativeAgent {
            endpoints: Vec::new(),
            rules: vec![
                Rule { folder: Some(folder.into()), kind: RuleKind::Command, pattern: "cargo build".into() },
                Rule { folder: None, kind: RuleKind::Path, pattern: "docs/**".into() },
            ],
        };
        assert_eq!(NativeAgent::read(&saved.json()), saved);
        let here = saved.rules_for(std::path::Path::new(folder));
        assert_eq!(here, (vec!["cargo build".to_owned()], vec!["docs/**".to_owned()]));
        let other = saved.rules_for(std::path::Path::new(if cfg!(windows) { r"C:\other" } else { "/other" }));
        assert_eq!(other, (Vec::new(), vec!["docs/**".to_owned()]));
        let odd = json!({"rules": [
            {"folder": null, "kind": "shell", "pattern": "x"},
            {"folder": "relative/path", "kind": "command", "pattern": "ls"},
            {"folder": null, "kind": "command", "pattern": "  "}
        ]});
        assert!(NativeAgent::read(&odd).rules.is_empty());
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
