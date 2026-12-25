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
//!
//! Each endpoint has its own cold wait (`coldMinutes`, roadmap M5 L1): how long a native tab on it
//! waits after its last turn before an early compaction may land. Unset, it follows the format.
//! One value for every endpoint was saved before as `coldMinutes` here, over the endpoints: on
//! reading it is taken over by each endpoint without a value of its own, and the first write
//! through the lock gives it to them in the file and removes it (`config::pin_cold_waits`).
//!
//! MCP servers (roadmap M4 A3, decision E5): Switch's own list (`mcp`), filled once from
//! OpenCode's config (`mcpImported` says it was), plus a project's `.mcp.json`, whose servers run
//! only once the user allows each for that folder (`mcpAllowed`, with a fingerprint of the
//! command, so a changed entry asks again). Stdio servers only for now.
//!
//! An endpoint on a provider of oi-kit's list is kept apart ([`super::native_providers`]).
//!
//! Search providers (roadmap M5 L9, decision E8): what the WebSearch tool searches with
//! (`search`, the default one named by `searchDefault`, else the first). A key is in the credential
//! store under [`search_secret`], or in an environment variable the user names.

use serde_json::{Value, json};

/// The wire format an endpoint speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Format {
    /// OpenAI Chat Completions, for GPT models.
    #[default]
    OpenAi,
    /// Anthropic Messages, for Claude models.
    Anthropic,
    /// OpenAI Responses, as ChatGPT sign-in takes it (roadmap M4 A8).
    Responses,
    /// What the endpoint's [`Endpoint::provider`] speaks: not a gateway, so nothing meant for one
    /// is sent to it.
    Provider,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Format::OpenAi => "openai",
            Format::Anthropic => "anthropic",
            Format::Responses => "responses",
            Format::Provider => "provider",
        }
    }

    /// How long a tab on this format waits for its cache to go cold by default (roadmap M5 L1), in
    /// minutes. An estimate set just before the gateway gives an idle conversation up
    /// (claude-workers 0.8.1: 59 minutes for Claude, 30 for Codex), so that its cache has usually
    /// gone by then; it is not a promise that a summary then costs nothing extra. The Responses
    /// format does not go through the gateway and keeps the wait it always had.
    pub fn cold_minutes(self) -> u32 {
        match self {
            Format::Anthropic => 55,
            Format::OpenAi => 28,
            Format::Responses | Format::Provider => 30,
        }
    }
}

/// Only facts about this exact destination and name. Catalogue and inherited
/// sizes are resolved at use time and never copied into these fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelWindow {
    pub typed: Option<u64>,
    pub reported: Option<u64>,
    pub cleared: Option<u64>,
}

impl ModelWindow {
    pub fn edit(&mut self, value: Option<u64>) {
        if value.is_none() {
            // Clearing an override reveals any report underneath. Clearing
            // the report itself releases it until the endpoint answers again.
            if self.typed.is_none() {
                self.cleared = self.reported.take().or(self.cleared);
            } else if self.reported.is_none() {
                self.cleared = self.typed;
            }
        }
        self.typed = value;
    }

    pub fn report(&mut self, value: u64) {
        self.reported = Some(value);
        self.cleared = None;
    }

    // Older writers would turn a cleared bound into an exact report.
    fn legacy(self) -> Option<u64> {
        self.typed.or(self.reported)
    }

    fn read(record: &Value, key: &str) -> Self {
        let size = |key: &str| record[key].as_u64().filter(|w| (1_000..=MAX_WINDOW).contains(w));
        let old = size(key);
        let manual = record["manualWindow"].as_bool().unwrap_or(key == "contextWindow");
        let typed = old.filter(|_| manual);
        let cleared = size("clearedWindow");
        let reported =
            if record.get("reportedWindow").is_some() { size("reportedWindow") } else { old.filter(|_| !manual) };
        Self { typed, reported, cleared }
    }
}

/// The backend that serves a route in the model gateway.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatewayProvider {
    Claude,
    Codex,
    Antigravity,
}

impl GatewayProvider {
    pub fn from_wire(provider: &str) -> Option<Self> {
        match provider {
            "Claude" => Some(Self::Claude),
            "Codex" => Some(Self::Codex),
            "Antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Model {
    /// None for other endpoints and lists saved before Switch read gateway metadata.
    pub gateway_provider: Option<GatewayProvider>,
    /// The id as the endpoint lists it.
    pub id: String,
    pub window: ModelWindow,
    /// The effort levels the endpoint lists for it (`low` ... `max`), in its order; empty: the
    /// model picker offers none.
    pub efforts: Vec<String>,
    /// The effort the endpoint reports as the model's own default (`default_effort` in its model
    /// list), when it publishes one. Kept apart from an explicit choice: on "Default" no effort is
    /// sent and the picker shows this level. `None`: the endpoint reports none (old files too).
    pub default_effort: Option<String>,
    /// Explicit input support for this exact endpoint and model. None keeps catalogue behavior.
    pub image_input: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Endpoint {
    /// The display name, unique among the endpoints. Use `secret()` for the credential name.
    pub name: String,
    pub format: Format,
    pub base_url: String,
    /// An environment variable that holds the key, instead of the credential store.
    pub key_env: Option<String>,
    /// True when an env-key endpoint's origin changed and the user has not yet read models or
    /// tested it by hand at the new origin; suppresses automatic background refresh across restarts.
    pub env_origin_unverified: bool,
    /// Signed in with ChatGPT (roadmap M4 A9): the tokens are in the credential store under
    /// [`chatgpt_secret`], in place of a key, and the format is Responses.
    pub chatgpt: bool,
    pub models: Vec<Model>,
    /// The faster versions its list names for a model, with a ChatGPT sign-in only
    /// ([`super::model_speed`]). `None` until a list was read.
    pub speed_tiers: Option<super::SpeedTiers>,
    /// How long a tab on this endpoint waits after its last turn before an early compaction may
    /// land, in minutes (roadmap M5 L1): see [`Format::cold_minutes`]. `None`: the format's default.
    pub cold_minutes: Option<u32>,
    /// On a provider of oi-kit's list instead of an address of the user's own; the format is then
    /// [`Format::Provider`] and `base_url` the address the user was shown.
    pub provider: Option<super::Provider>,
}

/// The model a gateway's id with an effort at its end stands for (`claude-opus-5-5-high`).
pub fn effort_base(id: &str) -> Option<&str> {
    ["-low", "-medium", "-high", "-xhigh"].iter().find_map(|end| id.strip_suffix(end)).filter(|base| !base.is_empty())
}

impl Endpoint {
    /// Resolve exact facts before looking up the catalogue or an effort variant's
    /// base. A refusal is a separate cap for this name until the user overrides it.
    pub fn resolve_window(
        &self,
        model: &str,
        settings: Option<&NativeAgent>,
        variant_base: Option<&str>,
        catalogue: impl Fn(&str) -> Option<u64>,
    ) -> Option<u64> {
        let facts = |name: &str| {
            self.models
                .iter()
                .find(|m| m.id == name)
                .map(|m| m.window)
                .or_else(|| settings?.unlisted_window(self, name))
                .unwrap_or_default()
        };
        let own = facts(model);
        if own.typed.is_some() {
            return own.typed;
        }
        let size = own.reported.or_else(|| {
            let lookup = catalogue(model).or_else(|| {
                let base = variant_base.or_else(|| effort_base(model))?;
                let source = facts(base);
                source.typed.or(source.reported).or_else(|| source.cleared.max(catalogue(base)))
            });
            own.cleared.max(lookup)
        });
        match (size, settings.and_then(|cfg| cfg.learned_window(self, model))) {
            (Some(value), Some(limit)) => Some(value.min(limit)),
            (value, limit) => value.or(limit),
        }
    }

    /// Saved sizes alone, for callers without the provider catalogue.
    pub fn window_of(&self, model: &str) -> Option<u64> {
        self.resolve_window(model, None, None, |_| None)
    }

    pub fn other_windows(&self, model: &str) -> std::collections::HashMap<String, u64> {
        self.models
            .iter()
            .filter(|m| m.id != model)
            .filter_map(|m| Some((m.id.clone(), self.window_of(&m.id)?)))
            .collect()
    }

    /// The effort levels of its models that name some, by id.
    pub fn efforts(&self) -> std::collections::HashMap<String, Vec<String>> {
        self.models.iter().filter(|m| !m.efforts.is_empty()).map(|m| (m.id.clone(), m.efforts.clone())).collect()
    }

    /// Whether `self` and `other` are the same endpoint for a tab that opened on one of them: the
    /// name, the address, the format, the sign-in, the key's variable and the provider with what
    /// the user typed for it are equal. Its models and its cold wait may have changed. A tab's
    /// key is read for the endpoint it opened on, and nothing is sent once Settings has no
    /// endpoint that fits it.
    pub fn fits(&self, other: &Endpoint) -> bool {
        let providers = match (&self.provider, &other.provider) {
            (Some(a), Some(b)) => a.id == b.id && a.values == b.values && a.key_name == b.key_name,
            (None, None) => true,
            _ => false,
        };
        self.name == other.name
            && self.base_url == other.base_url
            && self.format == other.format
            && self.chatgpt == other.chatgpt
            && self.key_env == other.key_env
            && providers
    }

    /// Stable destination identity for scoping learned context limits: wire format, sign-in mode,
    /// normalized address, and provider parameters (never the display name alone). Changing the
    /// address, format or provider invalidates any previously learned limit. One saved while the
    /// path was lowercased too fits only an address that is lowercase; the others are pruned.
    pub fn window_identity(&self) -> String {
        let url = normalize_endpoint_url(&self.base_url);
        let mut out = format!("{}|{}|{url}", self.format.name(), u8::from(self.chatgpt));
        if let Some(p) = &self.provider {
            out.push('|');
            out.push_str(&p.id);
            for (k, v) in &p.values {
                out.push('|');
                out.push_str(k);
                out.push('=');
                out.push_str(v.trim());
            }
        }
        out
    }

    /// Stable fingerprint of the service this endpoint points to (format, normalized address,
    /// ChatGPT flag, and provider choice), recorded alongside the endpoint name in native history
    /// so reopening detects if an endpoint name was repointed to a different service (B17, Blocker 12).
    ///
    /// Scheme and host are normalized case-insensitively (RFC 3986), while path, query and
    /// fragment keep their exact case so `/v1/Prod` and `/v1/prod` are distinct services.
    pub fn identity_fingerprint(&self) -> String {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        let mut eat = |kind: u8, s: &str| {
            ctx.update(&[kind]);
            ctx.update(&(s.len() as u64).to_le_bytes());
            ctx.update(s.as_bytes());
        };
        eat(
            b'f',
            match self.format {
                Format::Anthropic => "anthropic",
                Format::OpenAi => "openai",
                Format::Responses => "responses",
                Format::Provider => "provider",
            },
        );
        let url = normalize_endpoint_url(&self.base_url);
        eat(b'u', &url);
        eat(b'c', if self.chatgpt { "chatgpt" } else { "key" });
        if let Some(env) = &self.key_env {
            eat(b'e', env);
        }
        if let Some(p) = &self.provider {
            eat(b'p', &p.id);
            if let Some(kn) = &p.key_name {
                eat(b'n', kn);
            }
            let mut pairs: Vec<_> = p.values.iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            for (k, v) in pairs {
                eat(b'k', k);
                eat(b'v', v);
            }
        }
        ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The endpoint's cold wait in minutes: its own, else its format's default.
    pub fn cold_wait_minutes(&self) -> u32 {
        self.cold_minutes.unwrap_or_else(|| self.format.cold_minutes())
    }

    /// How long a tab on this endpoint waits for its cache to go cold.
    pub fn cold_wait(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.cold_wait_minutes()) * 60)
    }

    /// Whether the conversation's history stays cached from one turn to the next on this endpoint,
    /// so that an early compaction waits for its cold wait: Claude and Codex through the gateway
    /// (claude-workers #53 and #57 resume a conversation sent with `model-gateway-session`), and
    /// ChatGPT signed in. A Responses endpoint with a key is not kept between turns.
    pub fn caches_between_turns(&self) -> bool {
        self.chatgpt || matches!(self.format, Format::Anthropic | Format::OpenAi)
    }
}

/// Normalizes an endpoint base URL for fingerprinting: ASCII-lowercases ONLY the scheme and
/// authority (host[:port]) and strips trailing slashes, preserving exact case in the path,
/// query, and fragment (Blocker 12).
fn normalize_endpoint_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if let Some(scheme_end) = trimmed.find("://") {
        let authority_start = scheme_end + 3;
        let path_start =
            trimmed[authority_start..].find(['/', '?', '#']).map(|i| authority_start + i).unwrap_or(trimmed.len());
        let mut out = String::with_capacity(trimmed.len());
        out.push_str(&trimmed[..path_start].to_ascii_lowercase());
        out.push_str(&trimmed[path_start..]);
        out
    } else {
        trimmed.to_owned()
    }
}

/// The kind of a search provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SearchKind {
    /// A SearXNG instance's JSON API, with no key (its `settings.yml` must list `json` under
    /// `search.formats`).
    #[default]
    SearXng,
    Brave,
    Tavily,
    Exa,
}

impl SearchKind {
    pub const ALL: [SearchKind; 4] = [SearchKind::SearXng, SearchKind::Brave, SearchKind::Tavily, SearchKind::Exa];

    pub fn name(self) -> &'static str {
        match self {
            SearchKind::SearXng => "searxng",
            SearchKind::Brave => "brave",
            SearchKind::Tavily => "tavily",
            SearchKind::Exa => "exa",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SearchKind::SearXng => "SearXNG",
            SearchKind::Brave => "Brave Search",
            SearchKind::Tavily => "Tavily",
            SearchKind::Exa => "Exa",
        }
    }

    fn read(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SearchProvider {
    /// Unique among the providers; also names its key in the credential store.
    pub name: String,
    pub kind: SearchKind,
    /// A SearXNG instance's address; for the others their API's, or empty for its default.
    pub base_url: String,
    /// An environment variable that holds the key, instead of the credential store.
    pub key_env: Option<String>,
}

/// The credential store's name for a search provider's key.
pub fn search_secret(provider: &str) -> String {
    format!("search/{provider}")
}

/// The credential store's name for an endpoint's ChatGPT sign-in.
pub fn chatgpt_secret(endpoint: &str) -> String {
    format!("chatgpt/{endpoint}")
}

/// What a saved rule covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleKind {
    /// A Bash command that starts with these words.
    Command,
    McpTool,
    McpServer,
    Shell,
    /// Allow all tools inside the folder without asking.
    AllTools,
    /// A Write or Edit of a path that matches this glob, relative to the folder.
    Path,
    /// A WebFetch to an exact normalized host name.
    WebDomain,
    /// WebSearch calls in this project.
    WebSearch,
    /// WebResearch calls in this project.
    WebResearch,
    /// Write and Edit in an extra folder outside the project (canonical path, and below).
    WriteFolder,
}

/// Filesystem folder identity for permission grants, project MCP approvals, and project memory
/// ownership, kept separate from [`crate::sessions::folder_key`] (display grouping) (B19, Blocker 14).
///
/// Uses the operating system's real directory identity (`GetFileInformationByHandle` volume +
/// file index on Windows; `dev + ino` on Unix) so two case-sensitive directories (`Project` vs
/// `project`) on Linux OR on case-sensitive Windows NTFS folders NEVER share grants.
/// Fails closed (`None`) when `path` is empty, does not exist as a directory, or cannot be opened.
pub fn permission_folder_key(path: &std::path::Path) -> Option<String> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let id = crate::util::dir_id(path)?;
    let key = id.key();
    (!key.is_empty()).then_some(key)
}

/// How a saved command rule matches invocations (Blocker 7 / Step 4: stored explicitly, never guessed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CommandMatch {
    /// Prefix match for known safe prefixes (or legacy multi-word exact command).
    #[default]
    Prefix,
    /// Exact full-command match approved verbatim; rejects extra or different arguments.
    Exact,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The folder it holds in; `None`: every folder.
    pub folder: Option<String>,
    /// Filesystem directory identity (`permission_folder_key`) captured when this folder-scoped
    /// rule was saved. BOTH `folder` and `folder_id` must match the target folder at use time
    /// (Blocker 7). Legacy folder rules with `folder_id: None` ask once and are then stored with it.
    pub folder_id: Option<String>,
    pub kind: RuleKind,
    pub pattern: String,
    /// Explicit match mode for [`RuleKind::Command`] rules, stored rather than guessed.
    pub match_kind: CommandMatch,
    /// Required server fingerprint for [`RuleKind::McpServer`] and [`RuleKind::McpTool`] grants so
    /// replacing a server behind the same name invalidates old call authorizations (B20).
    pub fingerprint: Option<String>,
    /// Switched off without deleting when an older saved rule is too broad/uncertain to enforce
    /// automatically; shown in Settings › Native agent so the user can review or remove it (Blocker 13).
    pub disabled: bool,
}

impl Rule {
    /// Whether it holds in `folder` using BOTH its saved path scope AND its stored filesystem
    /// directory identity (Blocker 7). Older folder-scoped rules with `folder_id: None` return
    /// `false` so they ask once before being stored with their identity.
    pub fn holds_in(&self, folder: &std::path::Path) -> bool {
        let Some(rule_folder) = self.folder.as_deref() else {
            return true;
        };
        let Some(saved_id) = self.folder_id.as_deref().filter(|s| !s.is_empty()) else {
            return false;
        };
        let Some(current_id) = permission_folder_key(folder) else {
            return false;
        };
        let Some(path_id) = permission_folder_key(std::path::Path::new(rule_folder)) else {
            return false;
        };
        current_id == saved_id && path_id == saved_id
    }

    /// True when this is a legacy folder-scoped rule (`folder_id: None`) whose path currently
    /// resolves to the same directory as `folder` (used to detect uncertain legacy rules or upgrade
    /// once re-approved, NEVER to auto-authorize calls).
    pub fn matches_legacy_folder_path(&self, folder: &std::path::Path) -> bool {
        let Some(rule_folder) = self.folder.as_deref() else {
            return false;
        };
        if self.folder_id.is_some() {
            return false;
        }
        let Some(a) = permission_folder_key(std::path::Path::new(rule_folder)) else {
            return false;
        };
        let Some(b) = permission_folder_key(folder) else {
            return false;
        };
        a == b
    }
}

/// A stdio MCP server: what it is called and how it starts.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct McpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub enabled: bool,
}

impl McpServer {
    /// A stable mark of what it runs: a project's entry allowed under one mark asks again when
    /// its command, arguments or environment change. SHA-256 over each part with its kind and
    /// length, so no two different entries share a mark.
    pub fn fingerprint(&self) -> String {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        let mut eat = |kind: u8, s: &str| {
            ctx.update(&[kind]);
            ctx.update(&(s.len() as u64).to_le_bytes());
            ctx.update(s.as_bytes());
        };
        eat(b'c', &self.command);
        for a in &self.args {
            eat(b'a', a);
        }
        for (k, v) in &self.env {
            eat(b'k', k);
            eat(b'v', v);
        }
        ctx.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// What it runs, as the user is shown it before allowing it: the command and its arguments,
    /// and the names of the variables it sets (their values may be keys).
    pub fn shown(&self) -> String {
        let mut words = vec![self.command.clone()];
        words.extend(self.args.iter().cloned());
        let quote = |w: &String| {
            if !w.is_empty() && w.chars().all(|c| c.is_alphanumeric() || "-_./:=@+,%".contains(c)) {
                w.clone()
            } else {
                format!("\"{}\"", w.replace('\\', "\\\\").replace('"', "\\\""))
            }
        };
        let line = words.iter().map(quote).collect::<Vec<_>>().join(" ");
        if self.env.is_empty() {
            line
        } else {
            let names: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
            format!("{line} (sets {})", names.join(", "))
        }
    }
}

/// A project server the user allowed in one folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedMcp {
    pub folder: String,
    /// Filesystem directory identity captured when this project MCP server was allowed (Blocker 7).
    pub folder_id: Option<String>,
    pub name: String,
    pub fingerprint: String,
}

/// A lower context-window limit learned from a provider refusal, kept separately from
/// provider-discovered and user-manual model windows and scoped to the destination's stable
/// identity (`Endpoint::window_identity`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearnedWindow {
    pub endpoint_identity: String,
    pub model: String,
    pub window: u64,
}

/// Exact window facts retained while an inventory omits this name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnlistedWindow {
    pub endpoint_identity: String,
    pub model: String,
    pub window: ModelWindow,
}

/// A saved rule that allows one command prefix to run outside auto mode's sandbox.
/// Separate from ordinary allow rules (`Rule`) and created only from a refusal card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideRule {
    pub folder: Option<String>,
    pub pattern: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct NativeAgent {
    /// Parallel subagents in a new chat. Existing chats keep their own limit.
    pub subagent_limit: Option<usize>,
    /// Endpoint and model for tool-free goal reviews. None follows the tab.
    pub goal_reviewer: Option<(String, String)>,
    /// Opt-in, advisory card review. Bound to the endpoint name, its identity and the exact model.
    pub card_reviewer: Option<(String, String, String)>,
    pub endpoints: Vec<Endpoint>,
    /// Context limits learned from provider refusals, stored apart from `Model.window`.
    pub learned_windows: Vec<LearnedWindow>,
    /// Last known sizes for models omitted by a list read. These are not refusal limits.
    pub unlisted_windows: Vec<UnlistedWindow>,
    pub rules: Vec<Rule>,
    /// Separate saved rules allowing specific non-shell command prefixes outside auto mode's sandbox.
    pub outside_sandbox_rules: Vec<OutsideRule>,
    /// Extra folders (such as external build caches) that auto mode may also write to.
    /// Empty by default; each entry is validated before saving and before launch.
    pub auto_writable: Vec<String>,
    /// The user's own sites that sandboxed commands reach beside the known ones: `host` only.
    /// Checked where they are added and again where they are used.
    pub auto_extra_sites: Vec<String>,
    pub mcp: Vec<McpServer>,
    /// OpenCode's servers were read into `mcp` once; they are not read again.
    pub mcp_imported: bool,
    /// The notice that native tabs went over to Open: `Some(true)` while it is still to be told,
    /// `Some(false)` once the user closed it.
    pub open_notice: Option<bool>,
    pub mcp_allowed: Vec<AllowedMcp>,
    /// This computer's opaque id for ChatGPT sign-in (never an email or a user id); made at the
    /// first sign-in and kept, so OpenAI sees one installation.
    pub chatgpt_host_id: Option<String>,
    /// The search providers WebSearch can use (M5 L9).
    pub search: Vec<SearchProvider>,
    /// The provider WebSearch uses, by name; `None` (or a name no longer listed): the first.
    pub search_default: Option<String>,
}

/// The choices Settings offer for an endpoint's [`Endpoint::cold_minutes`].
pub const COLD_CHOICES: [u32; 7] = [5, 15, 28, 30, 45, 55, 60];
/// What a saved cold wait may be, in minutes; anything else is read as unset.
const COLD_RANGE: std::ops::RangeInclusive<u32> = 1..=240;

/// A saved cold wait: whole minutes from 1 to 240, else none.
pub(super) fn read_cold_minutes(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|m| u32::try_from(m).ok()).filter(|m| COLD_RANGE.contains(m))
}

const MAX_SERVERS: usize = 64;
const MAX_SEARCH: usize = 16;

fn read_server(name: &str, command: &str, args: &Value, env: &Value, enabled: bool) -> Option<McpServer> {
    let name = name.trim();
    let command = command.trim();
    if name.is_empty() || command.is_empty() {
        return None;
    }
    let args = args.as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect();
    let env = env
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| valid_env(k))
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect();
    Some(McpServer { name: name.to_owned(), command: command.to_owned(), args, env, enabled })
}

/// The stdio servers of a project's `.mcp.json` (Claude Code's file: `{"mcpServers": {...}}`).
pub fn project_mcp(folder: &std::path::Path) -> Vec<McpServer> {
    let Ok(text) = std::fs::read_to_string(folder.join(".mcp.json")) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    let mut out: Vec<McpServer> = Vec::new();
    for (name, e) in v["mcpServers"].as_object().into_iter().flatten().take(MAX_SERVERS) {
        let stdio = e["type"].as_str().is_none_or(|t| t == "stdio");
        let Some(command) = e["command"].as_str().filter(|_| stdio) else { continue };
        if let Some(s) = read_server(name, command, &e["args"], &e["env"], true)
            && !out.iter().any(|x| x.name == s.name)
        {
            out.push(s);
        }
    }
    out
}

/// The stdio (`local`) servers of OpenCode's config files, the first file's first.
pub fn opencode_mcp(files: &[std::path::PathBuf]) -> Vec<McpServer> {
    let mut out: Vec<McpServer> = Vec::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(f) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&crate::bridge::folders::strip_jsonc(&text)) else { continue };
        // Older files keep the servers right under `mcp`, newer ones under `mcp.servers`.
        let entries = v["mcp"].as_object().into_iter().chain(v["mcp"]["servers"].as_object()).flatten();
        for (name, e) in entries.take(MAX_SERVERS * 2) {
            if e["type"] != "local" || out.iter().any(|x| x.name == *name) || out.len() >= MAX_SERVERS {
                continue;
            }
            let Some(parts) = e["command"].as_array() else { continue };
            let Some(command) = parts.first().and_then(Value::as_str) else { continue };
            let args = Value::Array(parts[1..].to_vec());
            if let Some(mut s) = read_server(name, command, &args, &e["environment"], e["enabled"] != false) {
                browse_plain(&mut s);
                out.push(s);
            }
        }
    }
    out
}

/// OpenCode Browse's tools that read the page, the tabs or Browse's state: a call of them that only
/// reads ([`browse_reads`]) runs without asking (roadmap M4 A6). Navigating, clicking, typing, uploading and running scripts ask.
pub const BROWSE_READING: &[&str] =
    &["snapshot", "screenshot", "screenshot_diff", "tabs", "status", "wait_for", "console", "network"];

/// Whether a call of `tool`, one of [`BROWSE_READING`], only reads: some of them also open and close
/// tabs or save files, by their arguments. An action or argument that is not known here may do
/// anything, so such a call asks.
pub fn browse_reads(tool: &str, input: &serde_json::Map<String, Value>) -> bool {
    let (actions, arguments): (&[&str], &[&str]) = match tool {
        // Also `new`, which opens an address with the user's sign-ins, and `close`.
        "tabs" => (&["list"], &["group"]),
        "status" => (&[], &[]),
        "snapshot" => (
            &[],
            &[
                "tab",
                "within",
                "interactive",
                "compact",
                "find",
                "context",
                "diff",
                "delta",
                "depth",
                "maxItems",
                "frames",
                "mode",
                "timeout",
            ],
        ),
        "wait_for" => (
            &[],
            &[
                "tab", "ref", "selector", "text", "textGone", "exact", "url", "urlRegex", "state", "load", "ms",
                "timeout",
            ],
        ),
        // Not `path`, `diffPath` and `currentPath`, which write a file.
        "screenshot" => (
            &[],
            &[
                "tab",
                "format",
                "quality",
                "fullPage",
                "ref",
                "selector",
                "timeoutMs",
                "clip",
                "scale",
                "labels",
                "maxLabels",
            ],
        ),
        "screenshot_diff" => {
            (&[], &["tab", "baseline", "fullPage", "ref", "selector", "timeoutMs", "clip", "scale", "threshold"])
        }
        // These start and stop Browse's own record of a tab.
        "console" => (&["start", "read", "stop"], &["tab", "errorsOnly", "filter", "since", "limit", "clear"]),
        "network" => (
            &["start", "status", "stop", "cancel"],
            &["tab", "urlFilter", "resourceTypes", "methods", "bodies", "maxDurationMs"],
        ),
        _ => return false,
    };
    input.iter().all(|(name, value)| match name.as_str() {
        "action" => value.as_str().is_some_and(|action| actions.contains(&action)),
        name => arguments.contains(&name),
    })
}

/// Whether `s` runs OpenCode Browse's MCP server (`browse mcp`).
pub fn is_browse(s: &McpServer) -> bool {
    let stem = std::path::Path::new(&s.command).file_stem().and_then(|x| x.to_str()).unwrap_or_default();
    stem.eq_ignore_ascii_case("browse") && s.args.first().is_some_and(|a| a == "mcp")
}

/// Browse gives a client it does not know one script tool; each action as its own tool lets each
/// one ask on its own, so a Browse server without a choice of its own gets `--tools plain`.
pub fn browse_plain(s: &mut McpServer) {
    let chosen = s.args.iter().any(|a| a == "--tools" || a.starts_with("--tools="))
        || s.env.iter().any(|(k, _)| k == "OPENCODE_BROWSER_TOOLS");
    if is_browse(s) && !chosen {
        s.args.extend(["--tools".to_owned(), "plain".to_owned()]);
    }
}

/// Browse's command, on the path or where its installer puts it (`~/.local/bin`).
pub fn find_browse(home: &std::path::Path, path: Option<&std::ffi::OsStr>) -> Option<std::path::PathBuf> {
    let file = if cfg!(windows) { "browse.exe" } else { "browse" };
    path.into_iter()
        .flat_map(std::env::split_paths)
        .chain(std::iter::once(home.join(".local").join("bin")))
        .map(|dir| dir.join(file))
        .find(|f| f.is_file())
}

/// The Settings entry that runs Browse at `command`.
pub fn browse_server(command: &std::path::Path) -> McpServer {
    McpServer {
        name: "browse".into(),
        command: command.display().to_string(),
        args: vec!["mcp".into(), "--tools".into(), "plain".into()],
        env: Vec::new(),
        enabled: true,
    }
}

/// Bounds on what is read back, so a damaged file cannot make a huge list.
pub(super) const MAX_ENDPOINTS: usize = 16;
const MAX_MODELS: usize = 64;
const MAX_RULES: usize = 1024;
/// The effort levels the agent knows, as the gateway names them.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// In bytes: a longer rule is left out when the settings are read.
pub const MAX_PATTERN: usize = 1024;
/// The largest context window taken: ten million tokens.
const MAX_WINDOW: u64 = 10_000_000;

pub(super) fn read_models(v: &Value) -> Vec<Model> {
    let mut models: Vec<Model> = Vec::new();
    for m in v.as_array().into_iter().flatten().take(MAX_MODELS) {
        let Some(id) = m["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
        if models.iter().any(|x| x.id == id) {
            continue;
        }
        let window = ModelWindow::read(m, "contextWindow");
        let efforts = m["efforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e.as_str().filter(|e| EFFORTS.contains(e)).map(str::to_owned))
            .collect();
        // Absent in old files; only a level the agent knows is kept.
        let default_effort = m["defaultEffort"].as_str().filter(|e| EFFORTS.contains(e)).map(str::to_owned);
        models.push(Model {
            gateway_provider: m["gatewayProvider"].as_str().and_then(GatewayProvider::from_wire),
            id: id.to_owned(),
            window,
            efforts,
            default_effort,
            image_input: m["imageInput"].as_bool(),
        });
    }
    models
}

pub(super) fn models_json(models: &[Model]) -> Value {
    models
        .iter()
        .map(|m| {
            let mut row = json!({
                "id": m.id, "contextWindow": m.window.legacy(), "manualWindow": m.window.typed.is_some(),
                "reportedWindow": m.window.reported, "clearedWindow": m.window.cleared, "efforts": m.efforts,
                "defaultEffort": m.default_effort, "imageInput": m.image_input
            });
            if let Some(provider) = m.gateway_provider {
                row["gatewayProvider"] = json!(provider.label());
            }
            row
        })
        .collect()
}

impl NativeAgent {
    pub const DEFAULT_SUBAGENTS: usize = 4;
    pub const MAX_SUBAGENTS: usize = 16;

    pub fn new_chat_subagent_limit(&self) -> usize {
        self.subagent_limit.filter(|n| (1..=Self::MAX_SUBAGENTS).contains(n)).unwrap_or(Self::DEFAULT_SUBAGENTS)
    }

    pub(super) fn read(v: &Value) -> Self {
        let mut endpoints: Vec<Endpoint> = Vec::new();
        // The cold wait was one value for every endpoint before it was each endpoint's own: saved
        // here, it is taken over by every endpoint without a value of its own.
        let old_cold = read_cold_minutes(&v["coldMinutes"]);
        for e in v["endpoints"].as_array().into_iter().flatten().take(MAX_ENDPOINTS) {
            let name = e["name"].as_str().map(str::trim).unwrap_or_default();
            let base_url = e["baseUrl"].as_str().map(str::trim).unwrap_or_default();
            if name.is_empty() || base_url.is_empty() || endpoints.iter().any(|x| x.name == name) {
                continue;
            }
            let format = match e["format"].as_str() {
                Some("anthropic") => Format::Anthropic,
                Some("responses") => Format::Responses,
                _ => Format::OpenAi,
            };
            let key_env = e["keyEnv"].as_str().map(str::trim).filter(|s| valid_env(s)).map(str::to_owned);
            let env_origin_unverified = e["envOriginUnverified"] == true && key_env.is_some();
            let chatgpt = e["chatgpt"] == true;
            let format = if chatgpt { Format::Responses } else { format };
            let cold_minutes = read_cold_minutes(&e["coldMinutes"]).or(old_cold);
            endpoints.push(Endpoint {
                name: name.to_owned(),
                format,
                base_url: base_url.to_owned(),
                key_env,
                env_origin_unverified,
                chatgpt,
                models: read_models(&e["models"]),
                speed_tiers: Endpoint::read_speed_tiers(&e["speedTiers"]).filter(|_| chatgpt),
                cold_minutes,
                provider: None,
            });
        }
        let mut rules: Vec<Rule> = Vec::new();
        for r in v["rules"].as_array().into_iter().flatten().take(MAX_RULES) {
            let kind = match r["kind"].as_str() {
                Some("command") => RuleKind::Command,
                Some("mcpTool") => RuleKind::McpTool,
                Some("mcpServer") => RuleKind::McpServer,
                Some("shell") => RuleKind::Shell,
                Some("allTools") => RuleKind::AllTools,
                Some("path") => RuleKind::Path,
                Some("webDomain") => RuleKind::WebDomain,
                Some("webSearch") => RuleKind::WebSearch,
                Some("webResearch") => RuleKind::WebResearch,
                Some("writeFolder") => RuleKind::WriteFolder,
                _ => continue,
            };
            let Some(pattern) =
                r["pattern"].as_str().map(str::trim).filter(|p| !p.is_empty() && p.len() <= MAX_PATTERN)
            else {
                continue;
            };
            let folder = r["folder"].as_str().filter(|f| std::path::Path::new(f).is_absolute()).map(str::to_owned);
            if folder.is_none() && (r["folder"].is_string() || !matches!(kind, RuleKind::Command | RuleKind::Path)) {
                continue;
            }
            let folder_id =
                r["folderId"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 256).map(str::to_owned);
            let match_kind = match r["match"].as_str() {
                Some("exact") => CommandMatch::Exact,
                _ => CommandMatch::Prefix,
            };
            let fingerprint =
                r["fingerprint"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 128).map(str::to_owned);
            let disabled = r["disabled"] == true;
            let rule = Rule { folder, folder_id, kind, pattern: pattern.to_owned(), match_kind, fingerprint, disabled };
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
        let mut mcp: Vec<McpServer> = Vec::new();
        for m in v["mcp"].as_array().into_iter().flatten().take(MAX_SERVERS) {
            let (Some(name), Some(command)) = (m["name"].as_str(), m["command"].as_str()) else { continue };
            if let Some(s) = read_server(name, command, &m["args"], &m["env"], m["enabled"] != false)
                && !mcp.iter().any(|x| x.name == s.name)
            {
                mcp.push(s);
            }
        }
        let mut mcp_allowed: Vec<AllowedMcp> = Vec::new();
        for a in v["mcpAllowed"].as_array().into_iter().flatten().take(MAX_RULES) {
            let (Some(folder), Some(name), Some(fingerprint)) =
                (a["folder"].as_str(), a["name"].as_str(), a["fingerprint"].as_str())
            else {
                continue;
            };
            if !std::path::Path::new(folder).is_absolute() {
                continue;
            }
            let folder_id =
                a["folderId"].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 256).map(str::to_owned);
            let a = AllowedMcp {
                folder: folder.to_owned(),
                folder_id,
                name: name.to_owned(),
                fingerprint: fingerprint.to_owned(),
            };
            if !mcp_allowed.contains(&a) {
                mcp_allowed.push(a);
            }
        }
        let chatgpt_host_id = v["chatgptHostId"]
            .as_str()
            .filter(|h| h.starts_with("urn:uuid:") && h.len() <= 64 && h.is_ascii())
            .map(str::to_owned);
        let mut search: Vec<SearchProvider> = Vec::new();
        for p in v["search"].as_array().into_iter().flatten().take(MAX_SEARCH) {
            let name = p["name"].as_str().map(str::trim).unwrap_or_default();
            let Some(kind) = p["kind"].as_str().and_then(SearchKind::read) else { continue };
            let base_url = p["baseUrl"].as_str().map(str::trim).unwrap_or_default();
            if name.is_empty()
                || search.iter().any(|x| x.name == name)
                || (kind == SearchKind::SearXng && base_url.is_empty())
            {
                continue;
            }
            let key_env = p["keyEnv"].as_str().map(str::trim).filter(|s| valid_env(s)).map(str::to_owned);
            search.push(SearchProvider { name: name.to_owned(), kind, base_url: base_url.to_owned(), key_env });
        }
        let search_default =
            v["searchDefault"].as_str().map(str::to_owned).filter(|d| search.iter().any(|p| &p.name == d));
        let rows = |key: &str| {
            let mut seen = std::collections::HashSet::new();
            v[key].as_array().into_iter().flatten().take(MAX_RULES).filter_map(move |row| {
                let identity = row["endpointIdentity"].as_str()?.trim();
                let model = row["model"].as_str()?.trim();
                if identity.is_empty() || model.is_empty() || !seen.insert((identity, model)) {
                    return None;
                }
                Some((identity.to_owned(), model.to_owned(), row))
            })
        };
        let learned_windows = rows("learnedWindows")
            .filter_map(|(endpoint_identity, model, row)| {
                let window = row["window"].as_u64().filter(|w| (1_024..=MAX_WINDOW).contains(w))?;
                Some(LearnedWindow { endpoint_identity, model, window })
            })
            .collect();
        let unlisted_windows = rows("unlistedWindows")
            .filter_map(|(endpoint_identity, model, row)| {
                let window = ModelWindow::read(row, "window");
                (window != ModelWindow::default() || effort_base(&model).is_some()).then_some(UnlistedWindow {
                    endpoint_identity,
                    model,
                    window,
                })
            })
            .collect();
        let mut auto_writable: Vec<String> = Vec::new();
        for f in v["autoWritable"].as_array().into_iter().flatten().take(64) {
            let Some(raw) = f.as_str().filter(|s| !s.is_empty() && s.len() <= MAX_PATTERN) else {
                continue;
            };
            if !std::path::Path::new(raw).is_absolute() {
                continue;
            }
            let key = crate::sessions::folder_key(std::path::Path::new(raw));
            if !auto_writable.iter().any(|existing| crate::sessions::folder_key(std::path::Path::new(existing)) == key)
            {
                auto_writable.push(raw.to_owned());
            }
        }
        let mut auto_extra_sites: Vec<String> = Vec::new();
        // Never turn a malformed list into a partial grant, or keep pasted URLs or credentials.
        // The sandbox checks the DNS name and destination before use.
        if let Some(sites) = v["autoExtraSites"].as_array().filter(|sites| sites.len() <= 64) {
            for value in sites {
                let Some(site) = value.as_str().filter(|site| {
                    site.len() <= 253
                        && site.contains('.')
                        && site.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                }) else {
                    auto_extra_sites.clear();
                    break;
                };
                if !auto_extra_sites.iter().any(|known| known.eq_ignore_ascii_case(site)) {
                    auto_extra_sites.push(site.to_ascii_lowercase());
                }
            }
        }
        let mut outside_sandbox_rules: Vec<OutsideRule> = Vec::new();
        for r in v["outsideSandboxRules"].as_array().into_iter().flatten().take(MAX_RULES) {
            let Some(pattern) =
                r["pattern"].as_str().map(str::trim).filter(|p| !p.is_empty() && p.len() <= MAX_PATTERN)
            else {
                continue;
            };
            let folder = r["folder"].as_str().filter(|f| std::path::Path::new(f).is_absolute()).map(str::to_owned);
            if r["folder"].is_string() && folder.is_none() {
                continue;
            }
            let rule = OutsideRule { folder, pattern: pattern.to_owned() };
            if !outside_sandbox_rules.contains(&rule) {
                outside_sandbox_rules.push(rule);
            }
        }
        NativeAgent {
            endpoints,
            learned_windows,
            unlisted_windows,
            rules,
            outside_sandbox_rules,
            auto_writable,
            auto_extra_sites,
            mcp,
            mcp_imported: v["mcpImported"] == true,
            open_notice: v["openNotice"].as_bool(),
            mcp_allowed,
            chatgpt_host_id,
            search,
            search_default,
            card_reviewer: v["cardReviewer"].as_array().filter(|entry| entry.len() == 3).and_then(|entry| {
                let name = entry[0].as_str()?;
                let identity = entry[1].as_str()?;
                let model = entry[2].as_str()?;
                (!name.is_empty()
                    && !name.chars().any(char::is_control)
                    && identity.len() == 64
                    && identity.bytes().all(|b| b.is_ascii_hexdigit())
                    && !model.is_empty()
                    && model.len() <= 256
                    && !model.chars().any(char::is_control))
                .then(|| (name.to_owned(), identity.to_owned(), model.to_owned()))
            }),
            subagent_limit: v["subagentLimit"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=Self::MAX_SUBAGENTS).contains(n)),
            goal_reviewer: v["goalReviewer"][0]
                .as_str()
                .zip(v["goalReviewer"][1].as_str())
                .map(|(e, m)| (e.into(), m.into())),
        }
    }

    /// Never redirect a paid review to a replacement endpoint or an unlisted model.
    pub fn card_reviewer_for(&self, name: &str) -> Option<(String, String)> {
        let (selected, identity, model) = self.card_reviewer.as_ref()?;
        if name != selected {
            return None;
        }
        let endpoint = self.endpoints.iter().find(|e| e.name == name)?;
        (endpoint.identity_fingerprint() == *identity && endpoint.models.iter().any(|m| m.id == *model))
            .then(|| (identity.clone(), model.clone()))
    }

    pub fn unlisted_window(&self, endpoint: &Endpoint, model: &str) -> Option<ModelWindow> {
        if self.unlisted_windows.is_empty() {
            return None;
        }
        let identity = endpoint.window_identity();
        self.unlisted_windows.iter().find(|w| w.endpoint_identity == identity && w.model == model).map(|w| w.window)
    }

    /// A provider can report a base model that does not support tools or
    /// falls outside the picker limit. Keep the report on that name only.
    pub fn report_window(&mut self, index: usize, model: String, size: u64) -> bool {
        let endpoint = &mut self.endpoints[index];
        let facts = if let Some(m) = endpoint.models.iter_mut().find(|m| m.id == model) {
            &mut m.window
        } else {
            let identity = endpoint.window_identity();
            let saved = &mut self.unlisted_windows;
            if let Some(row) = saved.iter_mut().find(|w| w.endpoint_identity == identity && w.model == model) {
                &mut row.window
            } else {
                if saved.len() >= MAX_RULES {
                    saved.remove(0);
                }
                saved.push(UnlistedWindow { endpoint_identity: identity, model, window: Default::default() });
                &mut saved.last_mut().unwrap().window
            }
        };
        let before = *facts;
        facts.report(size);
        *facts != before
    }

    /// Keep an absent model out of the picker without forgetting its window on restart.
    pub fn replace_models(&mut self, index: usize, mut list: Vec<Model>) {
        let endpoint = &mut self.endpoints[index];
        let identity = endpoint.window_identity();
        let saved = &mut self.unlisted_windows;
        for m in &mut list {
            if !endpoint.models.iter().any(|old| old.id == m.id)
                && let Some(old) = saved.iter().find(|w| w.endpoint_identity == identity && w.model == m.id)
            {
                let incoming = m.window;
                m.window = old.window;
                if let Some(size) = incoming.reported {
                    m.window.report(size);
                }
                if incoming.typed.is_some() {
                    m.window.typed = incoming.typed;
                }
            }
        }
        for m in &endpoint.models {
            if !list.iter().any(|next| next.id == m.id)
                && (m.window != ModelWindow::default() || effort_base(&m.id).is_some())
            {
                saved.retain(|w| w.endpoint_identity != identity || w.model != m.id);
                if saved.len() >= MAX_RULES {
                    saved.remove(0);
                }
                saved.push(UnlistedWindow {
                    endpoint_identity: identity.clone(),
                    model: m.id.clone(),
                    window: m.window,
                });
            }
        }
        endpoint.models = list;
        // Different accounts at the same destination need not see the same inventory.
        let inventories: Vec<_> = self.endpoints.iter().filter(|e| e.window_identity() == identity).collect();
        saved.retain(|w| {
            w.endpoint_identity != identity || inventories.iter().any(|e| !e.models.iter().any(|m| m.id == w.model))
        });
    }

    /// Learned lower context limit for `model` on `endpoint` (by stable destination identity).
    pub fn learned_window(&self, endpoint: &Endpoint, model: &str) -> Option<u64> {
        let id = endpoint.window_identity();
        self.learned_windows.iter().find(|l| l.endpoint_identity == id && l.model == model).map(|l| l.window)
    }

    /// Records a lower learned context limit for `(endpoint, model)`. Returns true when changed.
    pub fn set_learned_window(&mut self, endpoint: &Endpoint, model: &str, window: u64) -> bool {
        let window = window.clamp(1_024, MAX_WINDOW);
        let id = endpoint.window_identity();
        if let Some(existing) = self.learned_windows.iter_mut().find(|l| l.endpoint_identity == id && l.model == model)
        {
            let next = existing.window.min(window);
            let changed = existing.window != next;
            existing.window = next;
            return changed;
        }
        if self.learned_windows.len() >= MAX_RULES {
            self.learned_windows.remove(0);
        }
        self.learned_windows.push(LearnedWindow { endpoint_identity: id, model: model.to_owned(), window });
        true
    }

    /// Clears any learned context limit for `(endpoint, model)`. Returns true when removed.
    pub fn clear_learned_window(&mut self, endpoint: &Endpoint, model: &str) -> bool {
        let id = endpoint.window_identity();
        let before = self.learned_windows.len();
        self.learned_windows.retain(|l| !(l.endpoint_identity == id && l.model == model));
        self.learned_windows.len() != before
    }

    /// Drops learned context limits whose endpoint destination no longer exists (e.g. after an
    /// address, wire format, or provider change, or endpoint removal). Returns true when any dropped.
    pub fn prune_learned_windows(&mut self) -> bool {
        let live: Vec<String> = self.endpoints.iter().map(Endpoint::window_identity).collect();
        let before = self.learned_windows.len() + self.unlisted_windows.len();
        self.learned_windows.retain(|l| live.contains(&l.endpoint_identity));
        self.unlisted_windows.retain(|l| live.contains(&l.endpoint_identity));
        before != self.learned_windows.len() + self.unlisted_windows.len()
    }

    /// The provider WebSearch uses: the default one, else the first; none when the list is empty.
    pub fn search_provider(&self) -> Option<&SearchProvider> {
        let named = self.search_default.as_deref().and_then(|d| self.search.iter().find(|p| p.name == d));
        named.or(self.search.first())
    }

    /// Shared authorization predicate for project `.mcp.json` servers: a project server runs
    /// automatically only when the opened folder's filesystem identity matches a saved grant AND
    /// the grant's recorded folder path still resolves to that same filesystem identity.
    fn partition_mcp_servers(
        &self,
        folder_key: Option<&str>,
        project_servers: &[McpServer],
        mut grant_folder_key: impl FnMut(&str) -> Option<String>,
    ) -> (Vec<McpServer>, Vec<McpServer>) {
        let mut run: Vec<McpServer> = self.mcp.iter().filter(|s| s.enabled).cloned().collect();
        let mut waiting = Vec::new();
        for s in project_servers {
            if run.iter().any(|x| x.name == s.name) {
                continue;
            }
            let fp = s.fingerprint();
            let allowed = folder_key.is_some_and(|fk| {
                self.mcp_allowed.iter().any(|a| {
                    a.name == s.name
                        && a.fingerprint == fp
                        && a.folder_id.as_deref() == Some(fk)
                        && grant_folder_key(&a.folder).as_deref() == Some(fk)
                })
            });
            if allowed { run.push(s.clone()) } else { waiting.push(s.clone()) }
        }
        (run, waiting)
    }

    /// Precomputes the current filesystem identity of every saved project-MCP grant's folder path
    /// off the window thread so [`Self::mcp_for_preloaded`] enforces the exact same check as
    /// [`Self::mcp_for`] without touching project files during UI publication.
    pub fn preload_mcp_grant_folders(&self) -> std::collections::HashMap<String, Option<String>> {
        let mut out = std::collections::HashMap::new();
        for a in &self.mcp_allowed {
            out.entry(a.folder.clone()).or_insert_with(|| permission_folder_key(std::path::Path::new(&a.folder)));
        }
        out
    }

    /// The servers a native tab in `folder` starts: Switch's enabled ones, then the project's
    /// that were allowed there as they are now. The project's not allowed come back apart.
    pub fn mcp_for(&self, folder: &std::path::Path) -> (Vec<McpServer>, Vec<McpServer>) {
        let key = permission_folder_key(folder);
        let project = project_mcp(folder);
        let mut cache: std::collections::HashMap<String, Option<String>> = std::collections::HashMap::new();
        self.partition_mcp_servers(key.as_deref(), &project, |path| {
            cache.entry(path.to_owned()).or_insert_with(|| permission_folder_key(std::path::Path::new(path))).clone()
        })
    }

    /// Like [`Self::mcp_for`], using a folder identity, project `.mcp.json` list, and validated
    /// grant-folder identities already read off the window thread so session publication shares
    /// the exact same authorization predicate without project-file I/O on the UI thread.
    pub fn mcp_for_preloaded(
        &self,
        folder_key: Option<&str>,
        project_servers: &[McpServer],
        grant_folders: &std::collections::HashMap<String, Option<String>>,
    ) -> (Vec<McpServer>, Vec<McpServer>) {
        let mut extra: std::collections::HashMap<String, Option<String>> = std::collections::HashMap::new();
        self.partition_mcp_servers(folder_key, project_servers, |path| {
            if let Some(cached) = grant_folders.get(path) {
                return cached.clone();
            }
            extra.entry(path.to_owned()).or_insert_with(|| permission_folder_key(std::path::Path::new(path))).clone()
        })
    }

    /// Allows the project server `name` of `folder` as the user was shown it (`fingerprint`):
    /// false when `.mcp.json` has changed it since or when `folder`'s filesystem identity cannot
    /// be read (Blocker 7).
    pub fn allow_mcp(&mut self, folder: &std::path::Path, name: &str, fingerprint: &str) -> bool {
        let Some(folder_key) = permission_folder_key(folder) else { return false };
        let Some(s) = project_mcp(folder).into_iter().find(|s| s.name == name) else { return false };
        if s.fingerprint() != fingerprint {
            return false;
        }
        let a = AllowedMcp {
            folder: folder.display().to_string(),
            folder_id: Some(folder_key.clone()),
            name: s.name.clone(),
            fingerprint: s.fingerprint(),
        };
        self.mcp_allowed.retain(|x| {
            !(x.name == a.name
                && (x.folder_id.as_deref() == Some(folder_key.as_str())
                    || permission_folder_key(std::path::Path::new(&x.folder)).as_deref() == Some(folder_key.as_str())))
        });
        self.mcp_allowed.push(a);
        true
    }

    /// The active (non-disabled) rules that hold in `folder`, as `(command, match_kind)` and path globs.
    pub fn rules_for(&self, folder: &std::path::Path) -> (Vec<(String, CommandMatch)>, Vec<String>) {
        let mut commands = Vec::new();
        let mut paths = Vec::new();
        for r in self.rules.iter().filter(|r| !r.disabled && r.holds_in(folder)) {
            match r.kind {
                RuleKind::Command => commands.push((r.pattern.clone(), r.match_kind)),
                RuleKind::Path => paths.push(r.pattern.clone()),
                _ => {}
            }
        }
        (commands, paths)
    }

    /// Saved "always run outside the sandbox" command prefixes that apply to `folder`.
    pub fn outside_sandbox_rules_for(&self, folder: &std::path::Path) -> Vec<String> {
        let key = crate::sessions::folder_key(folder);
        self.outside_sandbox_rules
            .iter()
            .filter(|r| r.folder.as_deref().is_none_or(|f| crate::sessions::folder_key(std::path::Path::new(f)) == key))
            .map(|r| r.pattern.clone())
            .collect()
    }

    pub(super) fn json(&self) -> Value {
        let endpoints: Vec<Value> = self
            .endpoints
            .iter()
            .filter(|e| e.provider.is_none())
            .map(|e| {
                let mut row = json!({
                    "name": e.name,
                    "format": e.format.name(),
                    "baseUrl": e.base_url,
                    "keyEnv": e.key_env,
                    "chatgpt": e.chatgpt,
                    "coldMinutes": e.cold_minutes,
                    "models": models_json(&e.models),
                });
                if e.env_origin_unverified && e.key_env.is_some() {
                    row["envOriginUnverified"] = json!(true);
                }
                if let Some(tiers) = e.speed_tiers_json() {
                    row["speedTiers"] = tiers;
                }
                row
            })
            .collect();
        let rules: Vec<Value> = self
            .rules
            .iter()
            .map(|r| {
                let kind = match r.kind {
                    RuleKind::Command => "command",
                    RuleKind::McpTool => "mcpTool",
                    RuleKind::McpServer => "mcpServer",
                    RuleKind::Shell => "shell",
                    RuleKind::AllTools => "allTools",
                    RuleKind::Path => "path",
                    RuleKind::WebDomain => "webDomain",
                    RuleKind::WebSearch => "webSearch",
                    RuleKind::WebResearch => "webResearch",
                    RuleKind::WriteFolder => "writeFolder",
                };
                let mut obj = json!({"folder": r.folder, "kind": kind, "pattern": r.pattern});
                if let Some(fid) = &r.folder_id {
                    obj["folderId"] = json!(fid);
                }
                if r.kind == RuleKind::Command {
                    obj["match"] = json!(match r.match_kind {
                        CommandMatch::Exact => "exact",
                        CommandMatch::Prefix => "prefix",
                    });
                }
                if let Some(fp) = &r.fingerprint {
                    obj["fingerprint"] = json!(fp);
                }
                if r.disabled {
                    obj["disabled"] = json!(true);
                }
                obj
            })
            .collect();
        let mcp: Vec<Value> = self
            .mcp
            .iter()
            .map(|m| {
                let env: serde_json::Map<String, Value> =
                    m.env.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
                json!({"name": m.name, "command": m.command, "args": m.args, "env": env, "enabled": m.enabled})
            })
            .collect();
        let allowed: Vec<Value> = self
            .mcp_allowed
            .iter()
            .map(|a| {
                let mut obj = json!({"folder": a.folder, "name": a.name, "fingerprint": a.fingerprint});
                if let Some(fid) = &a.folder_id {
                    obj["folderId"] = json!(fid);
                }
                obj
            })
            .collect();
        let windows = |rows: &[LearnedWindow]| {
            rows.iter()
                .map(|l| json!({"endpointIdentity": l.endpoint_identity, "model": l.model, "window": l.window}))
                .collect::<Vec<Value>>()
        };
        let search: Vec<Value> = self
            .search
            .iter()
            .map(|p| json!({"name": p.name, "kind": p.kind.name(), "baseUrl": p.base_url, "keyEnv": p.key_env}))
            .collect();
        let outside_rules: Vec<Value> =
            self.outside_sandbox_rules.iter().map(|r| json!({"folder": r.folder, "pattern": r.pattern})).collect();
        json!({
            "endpoints": endpoints, "learnedWindows": windows(&self.learned_windows), "unlistedWindows": self.unlisted_windows.iter().map(|w| json!({
                "endpointIdentity": w.endpoint_identity, "model": w.model, "window": w.window.legacy(),
                "manualWindow": w.window.typed.is_some(), "reportedWindow": w.window.reported, "clearedWindow": w.window.cleared
            })).collect::<Vec<_>>(), "rules": rules,
            "outsideSandboxRules": outside_rules, "autoWritable": self.auto_writable,
            "autoExtraSites": self.auto_extra_sites, "mcp": mcp,
            "mcpImported": self.mcp_imported, "openNotice": self.open_notice, "mcpAllowed": allowed,
            "chatgptHostId": self.chatgpt_host_id,
            "subagentLimit": self.subagent_limit,
            "search": search, "searchDefault": self.search_default, "goalReviewer": self.goal_reviewer,
            "cardReviewer": self.card_reviewer,
        })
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
    fn a_shared_window_survives_until_both_lists_include_the_model() {
        let model = Model {
            id: "shared".into(),
            window: crate::config::ModelWindow { reported: Some(240_000), ..Default::default() },
            ..Default::default()
        };
        let first = Endpoint {
            name: "one".into(),
            base_url: "https://gateway.example/v1".into(),
            models: vec![model.clone()],
            ..Default::default()
        };
        let second = Endpoint { name: "two".into(), ..first.clone() };
        let mut cfg = NativeAgent { endpoints: vec![first, second], ..Default::default() };
        cfg.replace_models(0, vec![]);
        cfg.replace_models(1, vec![]);
        let missing = Model { window: ModelWindow::default(), ..model };
        cfg.replace_models(0, vec![missing.clone()]);
        assert_eq!(cfg.endpoints[0].window_of("shared"), Some(240_000));
        assert_eq!(cfg.unlisted_windows.len(), 1);
        cfg.replace_models(1, vec![missing]);
        assert_eq!(cfg.endpoints[1].window_of("shared"), Some(240_000));
        assert!(cfg.unlisted_windows.is_empty());
    }

    #[test]
    fn a_model_with_an_effort_in_its_id_has_its_models_window() {
        let model = |id: &str, context_window| Model {
            id: id.into(),
            window: ModelWindow { reported: context_window, ..Default::default() },
            ..Model::default()
        };
        let e = Endpoint {
            models: vec![
                model("opus", Some(200_000)),
                model("opus-high", None),
                model("opus-xhigh", Some(90_000)),
                model("sonnet", None),
                model("sonnet-low", None),
                model("large-max", None),
            ],
            ..Endpoint::default()
        };
        assert_eq!(e.window_of("opus-high"), Some(200_000));
        assert_eq!(e.window_of("opus-xhigh"), Some(90_000), "its own comes first");
        assert_eq!(e.window_of("opus-medium"), Some(200_000), "also when it is not listed");
        for unknown in ["sonnet", "sonnet-low", "large-max", "opus-4", "-high", ""] {
            assert_eq!(e.window_of(unknown), None, "{unknown}: nothing is guessed");
        }
        assert_eq!(e.other_windows("opus").len(), 2);
    }

    /// Paths that differ in case are two services; a scheme and a host are not. A limit saved under
    /// the old, lowercased address stays only where the address is that.
    #[test]
    fn a_learned_window_belongs_to_one_path_and_any_case_of_the_host() {
        let at = |url: &str| Endpoint { name: url.into(), base_url: url.into(), ..Endpoint::default() };
        let (one, two) = (at("https://Gate.example/TeamA/v1"), at("https://gate.example/teama/v1"));
        let mut agent = NativeAgent { endpoints: vec![one.clone(), two.clone()], ..NativeAgent::default() };
        assert!(agent.set_learned_window(&one, "opus", 90_000));
        assert_eq!(agent.learned_window(&two, "opus"), None);
        assert_eq!(agent.learned_window(&at("HTTPS://GATE.example/TeamA/v1/"), "opus"), Some(90_000));

        let old = |url: &str| LearnedWindow {
            endpoint_identity: two.window_identity().replace("https://gate.example/teama/v1", url),
            model: "sonnet".into(),
            window: 70_000,
        };
        agent.learned_windows = vec![old("https://gate.example/teama/v1")];
        assert_eq!(agent.learned_window(&two, "sonnet"), Some(70_000));
        assert_eq!(agent.learned_window(&one, "sonnet"), None);
        agent.endpoints = vec![one];
        assert!(agent.prune_learned_windows());
        assert!(agent.learned_windows.is_empty());
    }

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
    fn a_cleared_window_survives_an_older_switch_rewriting_the_model() {
        let mut model = Model { id: "gpt-5".into(), ..Default::default() };
        model.window.edit(Some(32_000));
        model.window.edit(None);
        let mut saved = models_json(&[model]);
        // An older writer knows only contextWindow and manualWindow.
        let row = saved[0].as_object_mut().unwrap();
        row.remove("reportedWindow");
        row.remove("clearedWindow");
        let endpoint = Endpoint { models: read_models(&saved), ..Default::default() };
        assert_eq!(endpoint.resolve_window("gpt-5", None, None, |_| Some(400_000)), Some(400_000));
        assert!(saved[0]["contextWindow"].is_null());
    }

    #[test]
    fn clearing_a_legacy_report_releases_it_until_the_next_report() {
        let saved = json!([{"id":"gpt-5", "contextWindow":32000, "manualWindow":false}]);
        let mut endpoint = Endpoint { models: read_models(&saved), ..Default::default() };
        let used = |e: &Endpoint| e.resolve_window("gpt-5", None, None, |_| Some(400_000));
        assert_eq!(used(&endpoint), Some(32_000));
        endpoint.models[0].window.edit(None);
        assert_eq!(used(&endpoint), Some(400_000));
        endpoint.models = read_models(&models_json(&endpoint.models));
        assert_eq!(used(&endpoint), Some(400_000));
        assert_eq!(endpoint.models[0].window.cleared, Some(32_000));
        endpoint.models[0].window.report(64_000);
        assert_eq!(used(&endpoint), Some(64_000));
        assert_eq!(endpoint.models[0].window.cleared, None);
    }

    #[test]
    fn the_last_cleared_override_replaces_a_larger_mistake() {
        let mut endpoint =
            Endpoint { models: vec![Model { id: "sonnet".into(), ..Default::default() }], ..Default::default() };
        for size in [2_000_000, 200_000] {
            endpoint.models[0].window.edit(Some(size));
            endpoint.models[0].window.edit(None);
            assert_eq!(endpoint.resolve_window("sonnet", None, None, |_| Some(200_000)), Some(size));
            endpoint.models[0].window.edit(None);
            assert_eq!(endpoint.models[0].window.cleared, Some(size));
        }
    }

    #[test]
    fn context_window_source_survives_saving_and_keeps_legacy_caps() {
        let models = read_models(&json!([
            {"id": "read", "contextWindow": 8192, "manualWindow": false},
            {"id": "typed", "contextWindow": 4096, "manualWindow": true},
            {"id": "legacy", "contextWindow": 8000}
        ]));
        assert_eq!(models[0].window.reported, Some(8192));
        assert_eq!(models[1].window.typed, Some(4096));
        assert_eq!(models[2].window.typed, Some(8000));
        let saved = models_json(&models);
        assert_eq!(read_models(&saved), models);
        let endpoint = Endpoint { models, ..Default::default() };
        for (index, size) in [(0, 8192), (1, 4096), (2, 8000)] {
            assert_eq!(saved[index]["contextWindow"], size);
            assert_eq!(endpoint.resolve_window(&endpoint.models[index].id, None, None, |_| Some(400_000)), Some(size));
        }
    }

    #[test]
    fn card_reviews_are_opt_in_and_stay_bound_to_the_selected_destination() {
        assert!(NativeAgent::read(&json!({})).card_reviewer.is_none());
        assert!(NativeAgent::read(&json!({"cardReviewer": ["Display name", "m"]})).card_reviewer.is_none());
        let mut agent = NativeAgent::default();
        let ep = Endpoint {
            name: "Work".into(),
            base_url: "https://example.org".into(),
            models: vec![Model { id: "m".into(), ..Model::default() }],
            ..Endpoint::default()
        };
        let identity = ep.identity_fingerprint();
        assert!(NativeAgent::read(&json!({"cardReviewer": [identity, "m"]})).card_reviewer.is_none());
        agent.card_reviewer = Some((ep.name.clone(), identity.clone(), "m".into()));
        agent.endpoints.push(ep.clone());
        agent.endpoints.push(Endpoint { name: "Other".into(), ..ep });
        let mut loaded = NativeAgent::read(&agent.json());
        assert_eq!(loaded.endpoints.len(), 2);
        assert_eq!(loaded.endpoints[0].identity_fingerprint(), loaded.endpoints[1].identity_fingerprint());
        assert_eq!(loaded.card_reviewer_for("Work"), Some((identity, "m".into())));
        assert_eq!(loaded.card_reviewer_for("Other"), None);
        loaded.endpoints[0].base_url = "https://other.example.org".into();
        assert_eq!(loaded.card_reviewer_for("Work"), None);
        agent.endpoints[0].models.clear();
        assert_eq!(agent.card_reviewer_for("Work"), None);
    }

    #[test]
    fn new_chat_subagent_limit_round_trips_and_ignores_bad_values() {
        let saved = NativeAgent::read(&json!({"subagentLimit": 10})).json();
        assert_eq!(saved["subagentLimit"], 10);
        for odd in [json!(0), json!(17), json!(-1), json!("4"), json!(1.5), Value::Null] {
            assert_eq!(NativeAgent::read(&json!({"subagentLimit": odd})), NativeAgent::default());
        }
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
                    env_origin_unverified: false,
                    chatgpt: false,
                    models: vec![Model {
                        id: "sonnet[1m]".into(),
                        window: crate::config::ModelWindow { typed: Some(1_000_000), ..Default::default() },
                        efforts: vec!["low".into(), "max".into()],
                        image_input: Some(false),
                        gateway_provider: Some(GatewayProvider::Claude),
                        default_effort: Some("high".into()),
                    }],
                    cold_minutes: Some(55),
                    speed_tiers: Default::default(),
                    provider: None,
                },
                Endpoint {
                    name: "GPT".into(),
                    format: Format::OpenAi,
                    base_url: "http://gw:8080/v1".into(),
                    key_env: Some("GATEWAY_KEY".into()),
                    env_origin_unverified: false,
                    chatgpt: false,
                    models: vec![Model {
                        id: "gpt-6.2-sol".into(),
                        window: Default::default(),
                        efforts: Vec::new(),
                        image_input: None,
                        gateway_provider: None,
                        default_effort: None,
                    }],
                    cold_minutes: None,
                    speed_tiers: Default::default(),
                    provider: None,
                },
                Endpoint {
                    name: "ChatGPT".into(),
                    format: Format::Responses,
                    base_url: "https://api.openai.com/v1".into(),
                    key_env: None,
                    env_origin_unverified: false,
                    chatgpt: true,
                    models: Vec::new(),
                    cold_minutes: Some(12),
                    speed_tiers: Default::default(),
                    provider: None,
                },
            ],
            rules: Vec::new(),
            chatgpt_host_id: Some("urn:uuid:11111111-2222-3333-4444-555555555555".into()),
            goal_reviewer: Some(("work".into(), "review".into())),
            ..NativeAgent::default()
        };
        assert_eq!(saved.endpoints[0].cold_wait(), std::time::Duration::from_secs(55 * 60));
        assert_eq!(
            saved.endpoints[1].cold_wait(),
            std::time::Duration::from_secs(28 * 60),
            "no value of its own: the format's"
        );
        assert_eq!(NativeAgent::read(&saved.json()), saved);
        assert!(!saved.json().to_string().contains("access"), "no token in the settings");
        assert_eq!(NativeAgent::read(&Value::Null), NativeAgent::default());
        let odd = json!({"endpoints": [
            {"name": "", "baseUrl": "x"},
            {"name": "A", "baseUrl": "http://a", "keyEnv": "not a name; rm -rf", "coldMinutes": 0, "models": [{"id": "m", "contextWindow": 5}, {"id": "m"}]},
            {"name": "A", "baseUrl": "http://dup"}
        ]});
        let read = NativeAgent::read(&odd);
        assert_eq!(read.endpoints.len(), 1);
        assert_eq!(read.endpoints[0].key_env, None);
        assert_eq!(read.endpoints[0].cold_minutes, None, "outside 1 to 240 is unset");
        assert_eq!(
            read.endpoints[0].models,
            vec![Model {
                id: "m".into(),
                window: Default::default(),
                efforts: Vec::new(),
                image_input: None,
                gateway_provider: None,
                default_effort: None
            }]
        );
    }

    #[test]
    fn each_format_has_its_own_cold_wait_and_the_old_single_one_is_taken_over() {
        for (format, minutes) in [(Format::Anthropic, 55), (Format::OpenAi, 28), (Format::Responses, 30)] {
            let e = Endpoint { format, cold_minutes: None, ..Endpoint::default() };
            assert_eq!(e.cold_wait_minutes(), minutes);
            assert_eq!(e.cold_wait(), std::time::Duration::from_secs(u64::from(minutes) * 60));
            assert!(COLD_CHOICES.contains(&minutes) && minutes <= 240);
        }
        // What keeps a conversation's cache between turns, so that an early compaction waits for it.
        for (format, chatgpt, caches) in [
            (Format::Anthropic, false, true),
            (Format::OpenAi, false, true),
            (Format::Responses, false, false),
            (Format::Responses, true, true),
        ] {
            let e = Endpoint { format, chatgpt, ..Endpoint::default() };
            assert_eq!(e.caches_between_turns(), caches);
        }
        // Before it was each endpoint's own, one value stood for all of them.
        let old = json!({"coldMinutes": 55, "endpoints": [
            {"name": "Claude", "baseUrl": "http://gw", "format": "anthropic"},
            {"name": "GPT", "baseUrl": "http://gw", "format": "openai", "coldMinutes": 40},
            {"name": "ChatGPT", "baseUrl": "http://x", "format": "responses", "coldMinutes": 300}
        ]});
        let read = NativeAgent::read(&old);
        let own: Vec<Option<u32>> = read.endpoints.iter().map(|e| e.cold_minutes).collect();
        assert_eq!(own, [Some(55), Some(40), Some(55)], "the endpoint's own wins; an invalid one is none");
        let written = read.json();
        assert!(written["coldMinutes"].is_null(), "the single value is not written again");
        assert_eq!(written["endpoints"][0]["coldMinutes"], 55, "each endpoint's is");
        assert_eq!(NativeAgent::read(&written), read);
        // Out of range, or not a whole number: ignored, like an endpoint without a value.
        for odd in [json!(0), json!(241), json!(-5), json!("30"), json!(30.5)] {
            let read =
                NativeAgent::read(&json!({"coldMinutes": odd, "endpoints": [{"name": "A", "baseUrl": "http://a"}]}));
            assert_eq!(read.endpoints[0].cold_minutes, None, "{odd}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn writable_cache_path_keeps_trailing_space_on_reload() {
        let saved = NativeAgent { auto_writable: vec!["/cache/build ".into()], ..NativeAgent::default() };
        assert_eq!(NativeAgent::read(&saved.json()).auto_writable, saved.auto_writable);
    }

    #[test]
    fn rules_round_trip_and_hold_in_their_folder() {
        let dir = crate::util::testing::TempDir::new("native-rules-roundtrip");
        let work_dir = dir.0.join("work").join("app");
        let other_dir = dir.0.join("other");
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let folder = work_dir.to_str().unwrap();
        let work_id = permission_folder_key(&work_dir);
        let saved = NativeAgent {
            endpoints: Vec::new(),
            rules: vec![
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::Command,
                    pattern: "cargo build".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: None,
                    disabled: false,
                },
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::McpTool,
                    pattern: "browse/click".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: Some("fp-browse-v1".into()),
                    disabled: false,
                },
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::McpServer,
                    pattern: "workers".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: Some("fp-workers-v1".into()),
                    disabled: false,
                },
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::Shell,
                    pattern: "*".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: None,
                    disabled: false,
                },
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::AllTools,
                    pattern: "*".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: None,
                    disabled: false,
                },
                Rule {
                    folder: None,
                    folder_id: None,
                    kind: RuleKind::Path,
                    pattern: "docs/**".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: None,
                    disabled: false,
                },
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::WebDomain,
                    pattern: "docs.rs".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: None,
                    disabled: false,
                },
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::WebSearch,
                    pattern: "*".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: None,
                    disabled: false,
                },
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::WebResearch,
                    pattern: "*".into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: None,
                    disabled: false,
                },
                Rule {
                    folder: Some(folder.into()),
                    folder_id: work_id.clone(),
                    kind: RuleKind::WriteFolder,
                    pattern: other_dir.to_str().unwrap().into(),
                    match_kind: CommandMatch::Prefix,
                    fingerprint: None,
                    disabled: false,
                },
            ],
            ..NativeAgent::default()
        };
        assert_eq!(NativeAgent::read(&saved.json()), saved);
        let here = saved.rules_for(&work_dir);
        assert_eq!(here, (vec![("cargo build".to_owned(), CommandMatch::Prefix)], vec!["docs/**".to_owned()]));
        let other = saved.rules_for(&other_dir);
        assert_eq!(other, (Vec::new(), vec!["docs/**".to_owned()]));
        // Nonexistent folder fails closed for folder-scoped rules (B19).
        let missing = dir.0.join("does-not-exist");
        assert!(!saved.rules[0].holds_in(&missing), "unresolved folder must fail closed");
        // Legacy rule without `folderId` reads without error and does NOT match until confirmed (Blocker 7).
        let old = NativeAgent::read(&json!({"rules":[{"folder":folder,"kind":"command","pattern":"cargo build"}]}));
        assert_eq!(old.rules.len(), 1);
        assert_eq!(old.rules[0].folder_id, None);
        assert!(!old.rules[0].holds_in(&work_dir), "legacy rule without folderId must not auto-apply");
        assert!(old.rules[0].matches_legacy_folder_path(&work_dir));
        let odd = json!({"rules": [
            {"folder": null, "kind": "shell", "pattern": "x"},
            {"folder": "relative/path", "kind": "command", "pattern": "ls"},
            {"folder": null, "kind": "command", "pattern": "  "}
        ]});
        assert!(NativeAgent::read(&odd).rules.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn b19_case_sensitive_folders_do_not_share_tool_or_mcp_grants() {
        let dir = crate::util::testing::TempDir::new("b19-case-folders");
        let upper = dir.0.join("Project");
        let lower = dir.0.join("project");
        std::fs::create_dir_all(&upper).unwrap();
        std::fs::create_dir_all(&lower).unwrap();
        // Skip only if the underlying mount is case-insensitive (e.g. macOS APFS default).
        if std::fs::canonicalize(&upper).ok() == std::fs::canonicalize(&lower).ok() {
            return;
        }
        let rule = Rule {
            folder: Some(upper.to_str().unwrap().into()),
            folder_id: permission_folder_key(&upper),
            kind: RuleKind::AllTools,
            pattern: "*".into(),
            match_kind: CommandMatch::Prefix,
            fingerprint: None,
            disabled: false,
        };
        assert!(rule.holds_in(&upper));
        assert!(!rule.holds_in(&lower), "Project rule must NOT hold in distinct folder project");

        // Project MCP startup approval must also stay isolated to `Project`, never `project`.
        let mcp_json = serde_json::json!({"mcpServers": {"srv": {"command": "echo", "args": ["ok"]}}});
        std::fs::write(upper.join(".mcp.json"), mcp_json.to_string()).unwrap();
        std::fs::write(lower.join(".mcp.json"), mcp_json.to_string()).unwrap();
        let mut na = NativeAgent::default();
        let (_, waiting_upper) = na.mcp_for(&upper);
        assert_eq!(waiting_upper.len(), 1);
        let fp = waiting_upper[0].fingerprint();
        assert!(na.allow_mcp(&upper, "srv", &fp));
        let (run_upper, _) = na.mcp_for(&upper);
        assert_eq!(run_upper.len(), 1);
        let (run_lower, waiting_lower) = na.mcp_for(&lower);
        assert!(run_lower.is_empty(), "MCP startup approval in Project must NOT authorize project");
        assert_eq!(waiting_lower.len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn cause_d_blocker14_windows_folder_identity_uses_dir_id_and_separates_case_sensitive_ntfs() {
        let dir = crate::util::testing::TempDir::new("b14-win-dir-id");
        let a = dir.0.join("folder-a");
        let b = dir.0.join("folder-b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let key_a = permission_folder_key(&a).expect("dir_id key for a");
        let key_b = permission_folder_key(&b).expect("dir_id key for b");
        assert!(key_a.starts_with("win:"), "Windows permission key must use filesystem dir_id: {key_a}");
        assert_ne!(key_a, key_b);

        // If the parent supports NTFS per-directory case sensitivity (`fsutil`), create both
        // `Project` and `project` inside `cs_parent` and verify their dir_id keys and rules stay
        // strictly isolated!
        let cs_parent = dir.0.join("cs-root");
        std::fs::create_dir_all(&cs_parent).unwrap();
        let enabled = std::process::Command::new("fsutil")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&cs_parent)
            .arg("enable")
            .status()
            .is_ok_and(|s| s.success());
        if enabled {
            let upper = cs_parent.join("Project");
            let lower = cs_parent.join("project");
            std::fs::create_dir(&upper).unwrap();
            std::fs::create_dir(&lower).unwrap();
            assert_ne!(
                permission_folder_key(&upper),
                permission_folder_key(&lower),
                "case-sensitive Windows NTFS folders Project and project MUST have distinct folder identities"
            );
            let rule = Rule {
                folder: Some(upper.to_str().unwrap().into()),
                folder_id: permission_folder_key(&upper),
                kind: RuleKind::AllTools,
                pattern: "*".into(),
                match_kind: CommandMatch::Prefix,
                fingerprint: None,
                disabled: false,
            };
            assert!(rule.holds_in(&upper));
            assert!(!rule.holds_in(&lower), "rule for Project MUST NOT hold in case-sensitive sibling project");
        }
    }

    #[test]
    fn search_providers_round_trip_and_the_default_is_the_named_one_or_the_first() {
        let saved = NativeAgent {
            search: vec![
                SearchProvider {
                    name: "Home".into(),
                    kind: SearchKind::SearXng,
                    base_url: "http://nas:8888".into(),
                    key_env: None,
                },
                SearchProvider {
                    name: "Brave".into(),
                    kind: SearchKind::Brave,
                    base_url: String::new(),
                    key_env: Some("BRAVE_KEY".into()),
                },
            ],
            search_default: Some("Brave".into()),
            ..NativeAgent::default()
        };
        assert_eq!(NativeAgent::read(&saved.json()), saved);
        assert_eq!(saved.search_provider().map(|p| p.name.as_str()), Some("Brave"));
        let mut first = saved.clone();
        first.search_default = None;
        assert_eq!(first.search_provider().map(|p| p.name.as_str()), Some("Home"));
        assert_eq!(NativeAgent::default().search_provider(), None);
        let odd = json!({"search": [
            {"name": "NoUrl", "kind": "searxng", "baseUrl": ""},
            {"name": "Odd", "kind": "google", "baseUrl": "http://x"},
            {"name": "Ok", "kind": "tavily", "keyEnv": "bad name!"},
            {"name": "Ok", "kind": "exa"}
        ], "searchDefault": "Gone"});
        let read = NativeAgent::read(&odd);
        assert_eq!(read.search.len(), 1);
        assert_eq!(read.search[0].key_env, None);
        assert_eq!(read.search_default, None, "a default no longer listed is dropped");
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

#[cfg(test)]
mod mcp_tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("cs-core-mcp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_server_list_reads_back_as_it_was_written() {
        let mut n = NativeAgent::default();
        n.mcp.push(McpServer {
            name: "browse".into(),
            command: "browse".into(),
            args: vec!["mcp".into(), "--tools".into(), "plain".into()],
            env: vec![("BROWSE_MODE".into(), "auto".into())],
            enabled: true,
        });
        n.mcp_imported = true;
        let folder = if cfg!(windows) { r"C:\w\app" } else { "/w/app" };
        n.mcp_allowed.push(AllowedMcp {
            folder: folder.into(),
            folder_id: Some("id-test-1".into()),
            name: "db".into(),
            fingerprint: "00ff".into(),
        });
        assert_eq!(NativeAgent::read(&n.json()), n);
    }

    #[test]
    fn a_projects_server_runs_once_allowed_and_asks_again_when_it_changes() {
        let folder = dir("project");
        let write = |cmd: &str| {
            std::fs::write(
                folder.join(".mcp.json"),
                format!(
                    r#"{{"mcpServers": {{"db": {{"command": "{cmd}", "args": ["--ro"]}}, "web": {{"type": "http", "url": "http://x"}}}}}}"#
                ),
            )
            .unwrap()
        };
        write("db-mcp");
        let mut n = NativeAgent::default();
        let (run, waiting) = n.mcp_for(&folder);
        assert!(run.is_empty());
        assert_eq!(waiting.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["db"], "http is not read yet");
        assert!(!n.allow_mcp(&folder, "db", "not-what-was-shown"), "only the entry as shown is allowed");
        assert!(n.allow_mcp(&folder, "db", &waiting[0].fingerprint()));
        assert!(!n.allow_mcp(&folder, "nope", &waiting[0].fingerprint()));
        let (run, waiting) = n.mcp_for(&folder);
        assert_eq!((run.len(), waiting.len()), (1, 0));
        assert_eq!(run[0].args, ["--ro"]);
        write("other-mcp");
        let (run, waiting) = n.mcp_for(&folder);
        assert_eq!((run.len(), waiting.len()), (0, 1), "a changed entry asks again");
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn opencodes_local_servers_are_imported() {
        let d = dir("opencode");
        let file = d.join("opencode.jsonc");
        std::fs::write(
            &file,
            r#"{
              // the browser
              "mcp": {
                "browse": {"type": "local", "command": ["browse", "mcp"], "environment": {"OPENCODE_BROWSER_RUNTIME": "auto"}},
                "off": {"type": "local", "command": ["x"], "enabled": false},
                "remote": {"type": "remote", "url": "https://x"},
              },
            }"#,
        )
        .unwrap();
        let got = opencode_mcp(&[file]);
        assert_eq!(got.len(), 2);
        assert_eq!(
            (got[0].name.as_str(), got[0].command.as_str(), got[0].args.clone()),
            ("browse", "browse", vec!["mcp".to_owned(), "--tools".to_owned(), "plain".to_owned()])
        );
        assert_eq!(got[0].env, [("OPENCODE_BROWSER_RUNTIME".to_owned(), "auto".to_owned())]);
        assert!(got[0].enabled && !got[1].enabled);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn newer_opencode_files_keep_servers_under_mcp_servers_and_a_tools_choice_stays() {
        let d = dir("opencode-servers");
        let file = d.join("opencode.json");
        std::fs::write(
            &file,
            r#"{"mcp": {"servers": {
                "browse": {"type": "local", "command": ["/home/k/.local/bin/browse", "mcp", "--tools", "execute"]},
                "files": {"type": "local", "command": ["files-mcp"]}
            }}}"#,
        )
        .unwrap();
        let got = opencode_mcp(&[file]);
        assert_eq!(got.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["browse", "files"]);
        assert_eq!(got[0].args, ["mcp", "--tools", "execute"], "his own choice stays");
        assert!(is_browse(&got[0]) && !is_browse(&got[1]));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn browse_is_found_in_local_bin_and_its_entry_asks_for_plain_tools() {
        let home = dir("browse-home");
        let file = if cfg!(windows) { "browse.exe" } else { "browse" };
        assert_eq!(find_browse(&home, None), None);
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::fs::write(home.join(".local/bin").join(file), "").unwrap();
        let found = find_browse(&home, None).unwrap();
        assert_eq!(found, home.join(".local").join("bin").join(file));
        let s = browse_server(&found);
        assert!(is_browse(&s) && s.enabled);
        assert_eq!(s.args, ["mcp", "--tools", "plain"]);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_browse_call_reads_only_by_its_arguments() {
        let reads = |tool: &str, input: Value| browse_reads(tool, input.as_object().unwrap());
        for tool in BROWSE_READING {
            assert!(reads(tool, json!({})), "{tool}");
            assert!(!reads(tool, json!({"action": "unknown"})), "{tool}");
            assert!(!reads(tool, json!({"somethingNew": true})), "{tool}");
        }
        assert!(reads("tabs", json!({"action": "list", "group": "work"})));
        assert!(reads("snapshot", json!({"tab": 1, "find": "price", "diff": true})));
        assert!(reads("wait_for", json!({"tab": 1, "url": "/done", "timeout": 5000})));
        assert!(reads("screenshot", json!({"tab": 1, "format": "jpeg"})));
        assert!(reads("console", json!({"tab": 1, "action": "read"})));
        assert!(reads("network", json!({"tab": 1, "action": "stop"})));
        for (tool, input) in [
            ("tabs", json!({"action": "new", "url": "https://example.com/"})),
            ("tabs", json!({"action": "close", "group": "work"})),
            ("tabs", json!({"action": "restrict", "tab": 1})),
            ("tabs", json!({"action": 1})),
            ("tabs", json!({"url": "https://example.com/"})),
            ("screenshot", json!({"tab": 1, "path": "a.png"})),
            ("screenshot_diff", json!({"tab": 1, "baseline": "a.png", "diffPath": "b.png"})),
            ("screenshot_diff", json!({"tab": 1, "baseline": "a.png", "currentPath": "a.png"})),
            ("click", json!({})),
        ] {
            assert!(!reads(tool, input.clone()), "{tool} {input}");
        }
    }

    #[test]
    fn renamed_folder_with_same_identity_asks_again_in_both_mcp_for_and_mcp_for_preloaded() {
        let root = dir("mcp-rename");
        let original = root.join("proj-a");
        let renamed = root.join("proj-b");
        std::fs::create_dir_all(&original).unwrap();
        std::fs::write(
            original.join(".mcp.json"),
            r#"{"mcpServers": {"db": {"command": "db-mcp", "args": ["--ro"]}}}"#,
        )
        .unwrap();

        let mut cfg = NativeAgent::default();
        let (run, waiting) = cfg.mcp_for(&original);
        assert!(run.is_empty() && waiting.len() == 1);
        assert!(cfg.allow_mcp(&original, "db", &waiting[0].fingerprint()));

        // While the original path still exists, both mcp_for and mcp_for_preloaded authorize it.
        let orig_id = permission_folder_key(&original);
        assert!(orig_id.is_some());
        let orig_proj = project_mcp(&original);
        let orig_grants = cfg.preload_mcp_grant_folders();
        assert_eq!(cfg.mcp_for(&original).0.len(), 1);
        assert_eq!(cfg.mcp_for_preloaded(orig_id.as_deref(), &orig_proj, &orig_grants).0.len(), 1);

        // Rename the directory so its filesystem identity stays identical while the saved path moves.
        std::fs::rename(&original, &renamed).unwrap();
        let renamed_id = permission_folder_key(&renamed);
        assert_eq!(renamed_id, orig_id, "renaming within the same directory keeps the filesystem identity");
        let renamed_proj = project_mcp(&renamed);
        let renamed_grants = cfg.preload_mcp_grant_folders();

        let (run_direct, waiting_direct) = cfg.mcp_for(&renamed);
        let (run_preloaded, waiting_preloaded) =
            cfg.mcp_for_preloaded(renamed_id.as_deref(), &renamed_proj, &renamed_grants);
        assert!(run_direct.is_empty() && waiting_direct.len() == 1, "mcp_for must ask again after rename");
        assert!(
            run_preloaded.is_empty() && waiting_preloaded.len() == 1,
            "mcp_for_preloaded must ask again after rename just like mcp_for"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn extra_sites_are_saved_and_read_back() {
        let sites = vec!["registry.corp.example".to_owned(), "mirror.example.org".to_owned()];
        let saved = NativeAgent { auto_extra_sites: sites.clone(), ..NativeAgent::default() };
        assert_eq!(NativeAgent::read(&saved.json()).auto_extra_sites, sites);
    }

    #[test]
    fn extra_sites_reject_oversized_lists_and_raw_credentials() {
        let sites = vec!["host.example"; 65];
        let bad = json!({"autoExtraSites": sites});
        assert!(NativeAgent::read(&bad).auto_extra_sites.is_empty());
        let malformed = json!({"autoExtraSites": ["*.example.org", "https://user:password@example.org", "site.example/path", "host.example:443", " host.example"]});
        assert!(NativeAgent::read(&malformed).auto_extra_sites.is_empty());
    }
}
