//! What a session needs to reach a model: the wire format, the gateway's address, the key and the
//! model. Built by the window from Settings (N6); tests build it directly.

use std::fmt;
use std::path::PathBuf;

/// The two wire formats of the owner's gateway (docs/NATIVE-AGENT-PLAN.md, section 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// OpenAI Chat Completions (`/v1/chat/completions`), for GPT models.
    OpenAi,
    /// Anthropic Messages (`/v1/messages`), for Claude models: keeps the cache and thinking fields.
    Anthropic,
    /// OpenAI Responses (`/v1/responses`): what ChatGPT sign-in takes (roadmap M4 A8). The system
    /// prompt goes as `instructions`, `store` is off, and the whole history goes every time.
    Responses,
}

/// How hard the model thinks. When `Config::effort` is `None` ("Default"), Claude models resolve
/// from `~/.claude/settings.json` (`effortLevel`) or Claude's default and are always sent (the
/// gateway runs Claude with thinking off when a request names no effort); other providers use the
/// model's catalogue default (`oi-kit` `ModelConfig`), else the provider's own default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl Effort {
    /// The level a gateway name stands for (`low` ... `max`).
    pub fn from_wire(name: &str) -> Option<Effort> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "low" => Effort::Low,
            "medium" => Effort::Medium,
            "high" => Effort::High,
            "xhigh" => Effort::XHigh,
            "max" => Effort::Max,
            _ => return None,
        })
    }

    pub fn wire(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

/// Reads Claude Code's `effortLevel` from `<claude_home>/.claude/settings.json`.
pub fn claude_settings_effort(claude_home: Option<&std::path::Path>) -> Option<Effort> {
    const MAX_SETTINGS: u64 = 1 << 20;
    let file = claude_home?.join(".claude").join("settings.json");
    std::fs::metadata(&file).ok().filter(|m| m.is_file() && m.len() <= MAX_SETTINGS)?;
    let text = std::fs::read_to_string(&file).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let raw = claude_switch_core::workers::claude_default(&value)?;
    Effort::from_wire(&raw)
}

fn is_claude_model_name(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("claude") {
        return true;
    }
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    let base = tail.split('[').next().unwrap_or(tail);
    ["opus", "sonnet", "haiku", "fable"].iter().any(|family| {
        base == *family
            || base
                .strip_prefix(family)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.') || rest.starts_with('_'))
    })
}

fn claude_fallback_effort(model: &str) -> Effort {
    let lower = model.to_ascii_lowercase();
    let medium =
        ["fable-5-2", "fable-5.2", "opus-5-5", "opus-5.5", "sonnet-5-5", "sonnet-5.5", "haiku-5-5", "haiku-5.5"];
    if medium.iter().any(|m| lower.contains(m)) {
        Effort::Medium
    } else if lower.contains("opus-4-7") || lower.contains("opus-4.7") {
        Effort::XHigh
    } else {
        Effort::High
    }
}

fn effort_from_thinking(effort: oi_kit_provider_types::thinking::ThinkingEffort, model: &str) -> Option<Effort> {
    use oi_kit_provider_types::thinking::ThinkingEffort;
    match effort {
        ThinkingEffort::Off => None,
        ThinkingEffort::Low => Some(Effort::Low),
        ThinkingEffort::Medium => Some(Effort::Medium),
        ThinkingEffort::High => Some(Effort::High),
        ThinkingEffort::Max => {
            if oi_kit_provider_types::formats::openai::is_openai_responses_model(model) {
                Some(Effort::XHigh)
            } else {
                Some(Effort::Max)
            }
        }
    }
}

/// A key that never shows in `Debug` or `Display`, so it cannot reach a log or an error text.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(key: impl Into<String>) -> Self {
        Secret(key.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_empty() { "Secret(<empty>)" } else { "Secret(<hidden>)" })
    }
}

/// Gives the reason the model reads for a call that would have asked: its name and input in.
#[derive(Clone)]
pub struct Unattended(pub std::sync::Arc<Why>);
type Why = dyn Fn(&str, &serde_json::Value) -> String + Send + Sync;

impl fmt::Debug for Unattended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Unattended")
    }
}

/// Asked before every request the session's client sends, oi-kit's own new tries of a failed one
/// included. An error refuses the request: nothing is sent. The cache trial keeps its limits here.
#[derive(Clone)]
pub struct RequestGuard(pub std::sync::Arc<dyn Fn() -> anyhow::Result<()> + Send + Sync>);

impl fmt::Debug for RequestGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RequestGuard")
    }
}

/// The smallest `max_tokens` sent: below 32000 the gateway cuts the visible answer at about four
/// characters a token (docs/NATIVE-AGENT-PLAN.md, "The owner's gateway").
pub const MIN_MAX_TOKENS: i32 = 32_000;

pub fn effective_window(window: Option<u64>) -> u64 {
    window.unwrap_or(64_000)
}

/// The default number of model calls a turn may make before it stops and asks, including rejected requests.
pub const DEFAULT_MAX_TURNS: u32 = 1_000;
/// The default number of model calls a turn that only background work started may make on its own.
pub const DEFAULT_WAKE_TURNS: u32 = 40;

#[derive(Debug, Clone)]
pub struct Config {
    /// The wire format of the user's own endpoint; not looked at when `provider` is set.
    pub format: Format,
    /// A provider of oi-kit's list ([`crate::providers`]) in place of an endpoint of the user's
    /// own: its client, address and format come from there, and nothing meant for the gateway is
    /// sent to it.
    pub provider: Option<crate::providers::Choice>,
    /// The gateway's address, with or without `/v1` (both are accepted).
    pub base_url: String,
    /// Local endpoint label, recorded in native history and used for reasoning identity.
    pub endpoint_name: Option<String>,
    /// Stable fingerprint of the configured endpoint service, recorded in native history so
    /// reopening detects if an endpoint name was repointed to a different service (B17).
    pub endpoint_id: Option<String>,
    pub api_key: Secret,
    /// The model id as the gateway lists it (`sonnet[1m]`, `gpt-6.2-sol`, ...).
    pub model: String,
    /// The id of an oi-kit catalogue provider. A custom endpoint has no provider id.
    pub catalogue_provider: Option<String>,
    /// The model's context window in tokens, from the catalogue or Settings (D8).
    pub context_window: Option<u64>,
    /// In-session summaries between model calls, for file-backed sessions.
    pub compaction: Option<crate::compaction::Policy>,
    /// Both automatic idle and mid-turn summaries can be stopped in flight.
    pub summary_cancel: Option<tokio_util::sync::CancellationToken>,
    /// Only mid-turn summaries charge the running turn.
    pub(crate) summary_budget: Option<std::sync::Arc<crate::session::Budget>>,
    /// Explicit effort choice (`None`: provider default, resolved via [`Config::resolved_default_effort`]).
    pub effort: Option<Effort>,
    /// Model calls since the last message the user wrote before a turn stops and asks
    /// (`budget`); a notice of background work does not start the count over. `0`: no limit.
    pub max_turns: u32,
    /// Model answers a turn that only a notice of background work started may make, inside
    /// `max_turns`; the user is told when it is reached.
    pub wake_turns: u32,
    /// The tab's folder: where tools run and relative paths resolve.
    pub cwd: PathBuf,
    /// The system prompt (N5 assembles it; N1 takes it as given).
    pub system_prompt: String,
    /// Extra job instructions appended to the assembled system prompt.
    pub system_prompt_suffix: String,
    /// Load instruction files for the default prompt.
    pub load_instructions: bool,
    pub(crate) load_places: Option<Vec<PathBuf>>,
    /// Variables Bash's commands run without: Switch's sanitized shell environment (Claude
    /// Code's own variables), so no session variable and no key reaches a command.
    pub shell_env_remove: Vec<String>,
    /// Folders Read, Grep and Glob never read, and auto mode asks before a command names: Switch's
    /// settings folder, which holds the keys on Linux.
    pub private_folders: Vec<PathBuf>,
    /// An exact allowlist for Read in a fixture session. None uses the normal file rules.
    pub read_files: Option<Vec<PathBuf>>,
    /// What runs without asking; the window adds to them while the session runs.
    pub rules: crate::rules::SharedRules,
    /// Other models of the same endpoint the Task tool may run a subagent on (E10).
    pub subagent_models: Vec<String>,
    /// Known windows for those other models.
    pub subagent_windows: std::collections::HashMap<String, u64>,
    /// A subagent's session: it has no Task tool of its own.
    pub child: bool,
    /// The model hears of the end of background work: a turn that runs reads it between two steps,
    /// an idle session starts one, and a command or MCP call that takes long moves to the
    /// background. Off for a subagent (its Task call is over once it answers) and for the headless
    /// binary, which tells of endings itself.
    pub wake: bool,
    /// Only these tools, by name (an agent file's `tools`); `None` is all.
    pub tools_only: Option<Vec<String>>,
    /// These tools, by name, are not offered (the headless binary's `--disallowedTools`, and the
    /// question form, which nobody answers there).
    pub tools_without: Vec<String>,
    /// How long a card waits for the user before the model is told that nobody answered
    /// ([`crate::Session::asks_shown`]); `None` waits for ever.
    pub answer_within: Option<std::time::Duration>,
    /// Set where nobody answers (the headless binary): what would ask is declined at once.
    pub unattended: Option<Unattended>,
    /// No tool runs: every call is refused before anything happens and none asks, while the tools
    /// are still offered (the cache trial, which must not touch the computer).
    pub refuse_tools: bool,
    /// Asked before every request (the cache trial's limits); `None` sends freely.
    pub request_guard: Option<RequestGuard>,
    /// The home folder whose `.claude/agents` holds the user's agent files; `None` reads only the
    /// project's.
    pub claude_home: Option<PathBuf>,
    /// The global instructions file the session reads when it opens ([`crate::instructions`]).
    pub global: crate::instructions::Global,
    /// Switch's settings folder, for its own global instructions and skills in it: the two things
    /// there the tools may read although it is one of the `private_folders`.
    pub own_folder: Option<PathBuf>,
    /// The MCP servers the session starts (A3).
    pub mcp_servers: Vec<crate::mcp::ServerSpec>,
    /// One counter shared by this session and all its subagents.
    pub(crate) calls: Option<std::sync::Arc<crate::session::Calls>>,
    /// A subagent's: its parent's servers, shared.
    pub(crate) shared_mcp: Option<std::sync::Arc<crate::mcp::Mcp>>,
    /// A subagent's: its parent's background-work ledger, parent Task call id, and the Task
    /// message's launch identity, so background commands started by a subagent belong to the
    /// conversation, carry over across replacements, and match their exact launching prompt on undo.
    pub(crate) child_shells: Option<(std::sync::Arc<crate::tools::shells::Shells>, String, Option<String>)>,
    pub(crate) capture_scope: Option<Vec<uuid::Uuid>>,
    pub(crate) command_output: Option<crate::redact::CommandOutput>,
    pub(crate) parent_undo: Option<(std::sync::Arc<crate::undo::Undo>, String)>,
    /// A ChatGPT sign-in: requests carry its access token, refreshed as needed, in place of
    /// `api_key` (roadmap M4 A9).
    pub signed: Option<std::sync::Arc<crate::chatgpt::Signed>>,
    /// In-memory Responses routing for the open turn, created by Session.
    pub(crate) chatgpt_turn: Option<std::sync::Arc<crate::provider::TurnRouting>>,
    /// Responses endpoints that rejected replayed reasoning in this open session.
    pub(crate) refused_reasoning: Option<std::sync::Arc<crate::provider::RefusedReasoning>>,
    /// The search provider WebSearch uses; none: no WebSearch (M5 L9).
    pub search: Option<crate::tools::SearchProvider>,
    /// Tests: a provider's requests go to this address instead of its own.
    #[cfg(any(test, feature = "fake"))]
    pub reroute: Option<String>,
    /// Tests: override the 500 ms background-wake gather delay so silence windows cover wakes fast.
    #[cfg(any(test, feature = "fake"))]
    pub gather_delay: Option<std::time::Duration>,
}

impl Config {
    pub fn supports_pictures(&self) -> bool {
        crate::probe::picture_support(
            self.catalogue_provider.as_deref().unwrap_or_else(|| self.catalogue()),
            &self.model,
            self.provider.is_none() && self.catalogue_provider.is_none(),
        )
        .unwrap_or(false)
    }

    pub fn new(format: Format, base_url: impl Into<String>, api_key: Secret, model: impl Into<String>) -> Self {
        Config {
            format,
            provider: None,
            base_url: base_url.into(),
            api_key,
            model: model.into(),
            catalogue_provider: None,
            context_window: None,
            compaction: None,
            summary_cancel: None,
            summary_budget: None,
            endpoint_name: None,
            endpoint_id: None,
            effort: None,
            max_turns: DEFAULT_MAX_TURNS,
            wake_turns: DEFAULT_WAKE_TURNS,
            cwd: std::env::current_dir().unwrap_or_default(),
            system_prompt: String::new(),
            system_prompt_suffix: String::new(),
            load_instructions: true,
            load_places: None,
            shell_env_remove: Vec::new(),
            private_folders: Vec::new(),
            read_files: None,
            rules: crate::rules::Rules::default().shared(),
            subagent_models: Vec::new(),
            subagent_windows: Default::default(),
            child: false,
            wake: true,
            tools_only: None,
            tools_without: Vec::new(),
            answer_within: None,
            unattended: None,
            refuse_tools: false,
            request_guard: None,
            claude_home: crate::commands::home(),
            global: crate::instructions::Global::None,
            own_folder: None,
            mcp_servers: Vec::new(),
            calls: None,
            shared_mcp: None,
            child_shells: None,
            capture_scope: None,
            command_output: None,
            parent_undo: None,
            signed: None,
            chatgpt_turn: None,
            refused_reasoning: None,
            search: None,
            #[cfg(any(test, feature = "fake"))]
            reroute: None,
            #[cfg(any(test, feature = "fake"))]
            gather_delay: None,
        }
    }

    /// The settings for `model` of a provider of the list ([`crate::providers`]).
    pub fn for_provider(provider: crate::providers::Choice, api_key: Secret, model: impl Into<String>) -> Self {
        Config { provider: Some(provider), ..Config::new(Format::OpenAi, "", api_key, model) }
    }

    /// The name the model's data is looked up by in [`crate::probe`]: the provider's id, or the
    /// vendor whose models the endpoint's format carries.
    pub fn catalogue(&self) -> &str {
        match (&self.provider, self.format) {
            (Some(p), _) => &p.id,
            (None, Format::Anthropic) => "anthropic",
            (None, Format::OpenAi | Format::Responses) => "openai",
        }
    }

    /// True when this config targets a Claude model (gateway Anthropic endpoint, Anthropic preset,
    /// or a Claude model id on another provider).
    pub fn is_claude_model(&self) -> bool {
        (self.provider.is_none() && self.format == Format::Anthropic)
            || self.provider.as_ref().is_some_and(|p| p.id == "anthropic")
            || is_claude_model_name(&self.model)
    }

    /// Resolves the provider's default effort when `self.effort` is `None`.
    /// - For Claude models: `~/.claude/settings.json`'s `effortLevel`, else Claude's model default.
    /// - For other providers: the model's oi-kit `ModelConfig` default thinking effort, else `None`
    ///   (use the provider's own default without overriding).
    pub fn resolved_default_effort(&self) -> Option<Effort> {
        let claude = if self.is_claude_model() { claude_settings_effort(self.claude_home.as_deref()) } else { None };
        self.resolved_default_effort_with_claude(claude)
    }

    /// Like [`Self::resolved_default_effort`], taking a pre-read Claude `effortLevel` so callers
    /// listing many models only read `~/.claude/settings.json` once.
    pub fn resolved_default_effort_with_claude(&self, claude_setting: Option<Effort>) -> Option<Effort> {
        if self.is_claude_model() {
            return Some(claude_setting.unwrap_or_else(|| claude_fallback_effort(&self.model)));
        }
        let mut mc = oi_kit_provider_types::model::ModelConfig::new(&self.model);
        if let Some(choice) = &self.provider
            && let Some(preset) = crate::providers::find(&choice.id)
        {
            if preset.family == crate::providers::Family::Azure {
                mc.model_name.clone_from(&self.model);
            }
            for name in preset.catalogues() {
                mc = mc.with_canonical_limits(name);
            }
        } else {
            mc = mc.with_canonical_limits(self.catalogue());
        }
        mc.thinking_effort().and_then(|te| effort_from_thinking(te, &self.model))
    }

    /// The effort level to send on the wire: the explicit choice if set, else the resolved default.
    pub fn effective_effort(&self) -> Option<Effort> {
        self.effort.or_else(|| self.resolved_default_effort())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_never_shows_in_debug() {
        let config = Config::new(Format::Anthropic, "http://x", Secret::new("sk-live-123"), "sonnet");
        let text = format!("{config:?}");
        assert!(!text.contains("sk-live-123"), "{text}");
        assert!(text.contains("<hidden>"));
    }

    #[test]
    fn default_effort_resolves_per_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let claude_dir = tmp.path().join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(claude_dir.join("settings.json"), r#"{"effortLevel":"medium"}"#).unwrap();

        // 1. Claude gateway model reads ~/.claude/settings.json effortLevel.
        let mut claude = Config::new(Format::Anthropic, "http://gw", Secret::default(), "sonnet[1m]");
        claude.claude_home = Some(tmp.path().to_path_buf());
        assert_eq!(claude.effort, None);
        assert_eq!(claude.resolved_default_effort(), Some(Effort::Medium));
        assert_eq!(claude.effective_effort(), Some(Effort::Medium));

        // Explicit choice overrides Claude's settings.json.
        claude.effort = Some(Effort::Max);
        assert_eq!(claude.effective_effort(), Some(Effort::Max));

        // Without settings.json, Claude falls back to its model default (never None).
        let mut claude_no_home = Config::new(Format::Anthropic, "http://gw", Secret::default(), "sonnet[1m]");
        claude_no_home.claude_home = None;
        assert_eq!(claude_no_home.resolved_default_effort(), Some(Effort::High));
        let mut opus47 = Config::new(Format::Anthropic, "http://gw", Secret::default(), "claude-opus-4-7");
        opus47.claude_home = None;
        assert_eq!(opus47.resolved_default_effort(), Some(Effort::XHigh));
        let mut sonnet55 = Config::new(Format::Anthropic, "http://gw", Secret::default(), "claude-sonnet-5-5");
        sonnet55.claude_home = None;
        assert_eq!(sonnet55.resolved_default_effort(), Some(Effort::Medium));

        // 2. Anthropic preset reads ~/.claude/settings.json too.
        let mut anth_preset = Config::for_provider(
            crate::providers::Choice { id: "anthropic".into(), values: vec![] },
            Secret::default(),
            "claude-sonnet-4-5",
        );
        anth_preset.claude_home = Some(tmp.path().to_path_buf());
        assert_eq!(anth_preset.resolved_default_effort(), Some(Effort::Medium));

        // 3. Non-Claude OpenAI model with oi-kit ModelConfig suffix uses it; plain model uses provider default (None).
        let mut o3_low = Config::new(Format::OpenAi, "http://gw", Secret::default(), "o3-low");
        o3_low.claude_home = Some(tmp.path().to_path_buf());
        assert_eq!(o3_low.resolved_default_effort(), Some(Effort::Low));
        let mut gpt = Config::new(Format::OpenAi, "http://gw", Secret::default(), "gpt-6.2-sol");
        gpt.claude_home = Some(tmp.path().to_path_buf());
        assert_eq!(gpt.resolved_default_effort(), None);
        assert_eq!(gpt.effective_effort(), None);

        // 4. Non-Claude provider preset (OpenAI, Google, MiniMax) ignores ~/.claude/settings.json.
        let mut google = Config::for_provider(
            crate::providers::Choice { id: "google".into(), values: vec![] },
            Secret::default(),
            "gemini-2.5-pro",
        );
        google.claude_home = Some(tmp.path().to_path_buf());
        assert_eq!(google.resolved_default_effort(), None);
        let mut minimax = Config::for_provider(
            crate::providers::Choice { id: "minimax".into(), values: vec![] },
            Secret::default(),
            "MiniMax-M2.5",
        );
        minimax.claude_home = Some(tmp.path().to_path_buf());
        assert_eq!(minimax.resolved_default_effort(), None);
    }
}
