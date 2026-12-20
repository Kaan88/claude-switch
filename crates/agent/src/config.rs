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

/// How hard the model thinks. Always sent: the gateway runs Claude with thinking off when a
/// request names no effort.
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
        Some(match name {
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

/// The smallest `max_tokens` sent: below 32000 the gateway cuts the visible answer at about four
/// characters a token (docs/NATIVE-AGENT-PLAN.md, "The owner's gateway").
pub const MIN_MAX_TOKENS: i32 = 32_000;

/// The default number of model answers since the user's last message before a turn stops and asks.
pub const DEFAULT_MAX_TURNS: u32 = 200;
/// The default number of model answers a turn that background work started may make on its own.
pub const DEFAULT_WAKE_TURNS: u32 = 40;

#[derive(Debug, Clone)]
pub struct Config {
    pub format: Format,
    /// The gateway's address, with or without `/v1` (both are accepted).
    pub base_url: String,
    pub api_key: Secret,
    /// The model id as the gateway lists it (`sonnet[1m]`, `gpt-6.2-sol`, ...).
    pub model: String,
    /// The id of an oi-kit catalogue provider. A custom endpoint has no provider id.
    pub catalogue_provider: Option<String>,
    /// The model's context window in tokens, from the catalogue or Settings (D8).
    pub context_window: Option<u64>,
    pub effort: Effort,
    /// Model answers since the last message the user wrote before a turn stops and asks
    /// (`budget`); a notice of background work does not start the count over. `0`: no limit.
    pub max_turns: u32,
    /// Model answers a turn that only a notice of background work started may make, inside
    /// `max_turns`; the user is told when it is reached.
    pub wake_turns: u32,
    /// The tab's folder: where tools run and relative paths resolve.
    pub cwd: PathBuf,
    /// The system prompt (N5 assembles it; N1 takes it as given).
    pub system_prompt: String,
    /// Variables Bash's commands run without: Switch's sanitized shell environment (Claude
    /// Code's own variables), so no session variable and no key reaches a command.
    pub shell_env_remove: Vec<String>,
    /// Folders Read, Grep and Glob never read, and auto mode asks before a command names: Switch's
    /// settings folder, which holds the keys on Linux.
    pub private_folders: Vec<PathBuf>,
    /// What runs without asking; the window adds to them while the session runs.
    pub rules: crate::rules::SharedRules,
    /// Other models of the same endpoint the Task tool may run a subagent on (E10).
    pub subagent_models: Vec<String>,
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
    /// Set where nobody answers (the headless binary): what would ask is declined at once.
    pub unattended: Option<Unattended>,
    /// The home folder whose `.claude/agents` holds the user's agent files; `None` reads only the
    /// project's.
    pub claude_home: Option<PathBuf>,
    /// The MCP servers the session starts (A3).
    pub mcp_servers: Vec<crate::mcp::ServerSpec>,
    /// A subagent's: its parent's servers, shared.
    pub(crate) shared_mcp: Option<std::sync::Arc<crate::mcp::Mcp>>,
    pub(crate) capture_scope: Option<Vec<uuid::Uuid>>,
    pub(crate) command_output: crate::redact::CommandOutput,
    pub(crate) parent_undo: Option<(std::sync::Arc<crate::undo::Undo>, String)>,
    /// A ChatGPT sign-in: requests carry its access token, refreshed as needed, in place of
    /// `api_key` (roadmap M4 A9).
    pub signed: Option<std::sync::Arc<crate::chatgpt::Signed>>,
    /// The search provider WebSearch uses; none: no WebSearch (M5 L9).
    pub search: Option<crate::tools::SearchProvider>,
}

impl Config {
    pub fn supports_pictures(&self) -> bool {
        let provider = self.catalogue_provider.as_deref().or(self.signed.as_ref().map(|_| "openai"));
        crate::probe::supports_pictures(self.format, &self.model, provider)
    }

    pub fn new(format: Format, base_url: impl Into<String>, api_key: Secret, model: impl Into<String>) -> Self {
        Config {
            format,
            base_url: base_url.into(),
            api_key,
            model: model.into(),
            catalogue_provider: None,
            context_window: None,
            effort: Effort::High,
            max_turns: DEFAULT_MAX_TURNS,
            wake_turns: DEFAULT_WAKE_TURNS,
            cwd: std::env::current_dir().unwrap_or_default(),
            system_prompt: String::new(),
            shell_env_remove: Vec::new(),
            private_folders: Vec::new(),
            rules: crate::rules::Rules::default().shared(),
            subagent_models: Vec::new(),
            child: false,
            wake: true,
            tools_only: None,
            tools_without: Vec::new(),
            unattended: None,
            claude_home: crate::commands::home(),
            mcp_servers: Vec::new(),
            shared_mcp: None,
            capture_scope: None,
            command_output: Default::default(),
            parent_undo: None,
            signed: None,
            search: None,
        }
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
}
