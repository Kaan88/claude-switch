//! What a session needs to reach a model: the wire format, the gateway's address, the key and the
//! model. Built by the window from Settings (N6); tests build it directly.

use std::fmt;
use std::path::PathBuf;

use claude_switch_core::config::{ModelVersion, shown_model, split_version};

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

/// How hard the model thinks. When `Config::effort` is `None` ("Default") the provider applies
/// its own default for the model: Claude Code's settings and environment have no say.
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

pub(crate) fn is_claude_model_name(model: &str) -> bool {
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

/// A faster version was asked for that the sign-in's list does not name (any more).
pub(crate) fn not_listed(name: &str) -> String {
    format!("Your ChatGPT sign-in does not list {name} now, so nothing was sent.")
}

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

/// What a model call is about to send, in the order it is sent: the instructions and the tools as
/// one part, then each message. For each part a mark of what it holds and its size in tokens, so
/// that two requests can be told apart from where they differ.
pub(crate) type Parts = Vec<(u64, u64)>;

/// Asked before each model call of a workflow's agent, where the call budget is asked. A reason
/// ends the agent's turn there, before anything is sent, as the budget's end does. It is told how
/// many of the session's model calls have given token counts so far: every call before this one
/// has ended, so the rest gave none.
pub(crate) trait Gate: Send + Sync {
    /// Before a call of the conversation. `parts`: the request it sends, the conversation so far
    /// included, from which the call is sized if it gives no counts.
    fn call(&self, counted: u32, parts: &dyn Fn() -> Parts) -> Result<(), String>;
    /// The call last let through came to no answer at all: the endpoint refused its request, or
    /// could not be reached. Nothing was paid for it, so it is not one of the calls to count.
    fn refused(&self);
    /// Before a call beside the conversation: a request of its summary writer.
    fn aside(&self, counted: u32) -> Result<(), String>;
    /// Such a request ended and gave no token counts. `sent`: its size in tokens.
    fn aside_uncounted(&self, sent: u64);
}

#[derive(Clone)]
pub(crate) struct CallGate(pub std::sync::Arc<dyn Gate>);

impl fmt::Debug for CallGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CallGate")
    }
}

/// The faster versions a ChatGPT sign-in's list names now, one list for a session and all its
/// subagents: a list read again while they run holds from their next request on.
#[derive(Clone, Debug, Default)]
pub struct Versions(std::sync::Arc<crate::panics::Mutex<Offered>>);

#[derive(Debug, Default)]
struct Offered {
    now: Vec<ModelVersion>,
    /// Every name there was since the session opened, to know one that is gone.
    names: std::collections::BTreeSet<String>,
}

impl Versions {
    pub fn new(list: Vec<ModelVersion>) -> Self {
        let versions = Self::default();
        versions.set(list);
        versions
    }

    pub fn set(&self, list: Vec<ModelVersion>) {
        let mut offered = self.0.lock().unwrap();
        offered.names.extend(list.iter().map(|v| v.name.clone()));
        offered.now = list;
    }

    pub fn list(&self) -> Vec<ModelVersion> {
        self.0.lock().unwrap().now.clone()
    }

    pub(crate) fn offers(&self, id: &str) -> bool {
        self.0.lock().unwrap().now.iter().any(|v| v.id == id)
    }

    fn had(&self, name: &str) -> bool {
        self.0.lock().unwrap().names.iter().any(|known| known.eq_ignore_ascii_case(name))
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
    /// The model id as the gateway lists it (`sonnet[1m]`, `gpt-6.2-sol`, ...), or the saved id of
    /// a faster version of one ([`Self::versions`]). What is known of the model goes by
    /// [`Self::base_model`], and so does a request.
    pub model: String,
    /// Capabilities of the selected endpoint, including models used by subagents.
    pub model_images: std::collections::HashMap<String, bool>,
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
    /// Explicit effort choice (`None`: "Default", the provider's own).
    pub effort: Option<Effort>,
    /// The default levels the endpoint advertises (`default_effort`), by model id: what "Default"
    /// shows. By id, so subagents and reviewers on another model find their own.
    pub default_efforts: std::collections::HashMap<String, Effort>,
    /// Model calls since the last message the user wrote before a turn stops and asks
    /// (`budget`); a notice of background work does not start the count over. `0`: no limit.
    pub max_turns: u32,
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
    /// Starting concurrency for a new chat. Saved chats keep their own limit.
    pub subagent_limit: usize,
    /// Models available to Task on this endpoint, including the current model (E10).
    pub subagent_models: Vec<String>,
    /// Known windows for other models. The current model uses the session's live window.
    pub subagent_windows: std::collections::HashMap<String, u64>,
    /// The effort levels each model of the endpoint takes, this one's too: what the Task tool may
    /// set. A model that names none is left out.
    pub subagent_efforts: std::collections::HashMap<String, Vec<String>>,
    /// The faster versions that may be asked for, with a ChatGPT sign-in only.
    pub versions: Versions,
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
    /// What the user allowed for this session, one for the chat and all its subagents.
    pub(crate) session_approvals: Option<crate::bash_approval::SessionApprovals>,
    /// A subagent's: its parent's servers, shared.
    pub(crate) shared_mcp: Option<std::sync::Arc<crate::mcp::Mcp>>,
    /// A subagent's: its parent's background-work ledger, parent Task call id, and the Task
    /// message's launch identity, so background commands started by a subagent belong to the
    /// conversation, carry over across replacements, and match their exact launching prompt on undo.
    pub(crate) child_shells: Option<(std::sync::Arc<crate::tools::shells::Shells>, String, Option<String>)>,
    pub(crate) capture_scope: Option<Vec<uuid::Uuid>>,
    pub(crate) command_output: Option<crate::redact::CommandOutput>,
    pub(crate) parent_undo: Option<(std::sync::Arc<crate::undo::Undo>, String)>,
    /// A workflow's agent: its step's limit of model calls and its run's limits, asked before
    /// each call ([`crate::subagents::Lean`]).
    pub(crate) call_gate: Option<CallGate>,
    /// A ChatGPT sign-in: requests carry its access token, refreshed as needed, in place of
    /// `api_key` (roadmap M4 A9).
    pub signed: Option<std::sync::Arc<crate::chatgpt::Signed>>,
    /// In-memory Responses routing for the open turn, created by Session.
    pub(crate) chatgpt_turn: Option<std::sync::Arc<crate::provider::TurnRouting>>,
    /// Responses endpoints that rejected replayed reasoning in this open session.
    pub(crate) refused_reasoning: Option<std::sync::Arc<crate::provider::RefusedReasoning>>,
    /// The search provider WebSearch uses; none: no WebSearch (M5 L9).
    pub search: Option<crate::tools::SearchProvider>,
    /// The other providers in Settings: WebSearch falls back to one of them, and WebResearch is
    /// offered when one is Brave with a key.
    pub search_more: Vec<crate::tools::SearchProvider>,
    /// The user turned workflows on for the chat ([`crate::workflows`]): the model starts one by
    /// itself when the work is wide enough. Off: only when the user asks for one.
    pub workflows: bool,
    /// Tests: how long a Workflow call waits for its run before the run goes on in the background.
    #[cfg(any(test, feature = "fake"))]
    pub workflow_wait: Option<std::time::Duration>,
    /// Tests: a provider's requests go to this address instead of its own.
    #[cfg(any(test, feature = "fake"))]
    pub reroute: Option<String>,
    /// Tests: override the 500 ms background-wake gather delay so silence windows cover wakes fast.
    #[cfg(any(test, feature = "fake"))]
    pub gather_delay: Option<std::time::Duration>,
}

impl Config {
    /// The model and the tier of `id`, when it is a faster version. Only a sign-in has any: an
    /// endpoint with a key is asked for the id as it stands.
    pub(crate) fn split_version<'a>(&self, id: &'a str) -> Option<(&'a str, &'a str)> {
        let signed = self.signed.is_some() && self.provider.is_none() && self.format == Format::Responses;
        split_version(id).filter(|_| signed)
    }

    /// The model `id` is, or is a faster version of.
    pub(crate) fn base_of<'a>(&self, id: &'a str) -> &'a str {
        self.split_version(id).map_or(id, |(model, _)| model)
    }

    /// The model as the endpoint knows it: what a request names, and what windows, efforts,
    /// pictures and the catalogue go by.
    pub fn base_model(&self) -> &str {
        self.base_of(&self.model)
    }

    /// These settings for a request Switch makes by itself (a summary, a title, a review): on the
    /// same model, never on a faster version of it.
    pub fn standard_speed(&self) -> Config {
        Config { model: self.base_model().to_owned(), ..self.clone() }
    }

    /// How `id` is written for the model and the user.
    pub(crate) fn model_name(&self, id: &str) -> String {
        let listed = self.versions.list().into_iter().find(|v| v.id == id);
        listed.map_or_else(|| shown_model(id).into_owned(), |v| v.name)
    }

    /// The faster versions the list names now of the models a subagent may run on. Never kept with
    /// those models: the list can be read, or change, after the chat was opened.
    pub(crate) fn versions_offered(&self) -> Vec<ModelVersion> {
        let ours = |v: &ModelVersion| self.subagent_models.iter().any(|id| id == self.base_of(&v.id));
        self.versions.list().into_iter().filter(ours).collect()
    }

    /// The models Task offers, by name, each with its faster versions after it.
    pub(crate) fn model_names(&self) -> Vec<String> {
        let versions = self.versions_offered();
        let of = |id: &str| versions.iter().filter(|v| self.base_of(&v.id) == id).map(|v| v.name.clone()).collect();
        self.subagent_models.iter().flat_map(|id| [vec![id.clone()], of(id)].concat()).collect()
    }

    /// The saved id of the faster version called `name`. A model listed under that name is meant
    /// itself.
    pub(crate) fn version_named(&self, name: &str) -> Option<String> {
        if self.subagent_models.iter().any(|id| id.eq_ignore_ascii_case(name)) {
            return None;
        }
        self.versions_offered().into_iter().find(|v| v.id == name || v.name.eq_ignore_ascii_case(name)).map(|v| v.id)
    }

    /// Why `name` cannot be run when it is a faster version the list does not name now: neither
    /// another speed nor another model is put in its place.
    pub(crate) fn version_gone(&self, name: &str) -> Option<String> {
        let name = name.trim();
        // After a restart only the usual names are known for what they were.
        let ends = ["-fast", "-ultrafast", " (fast)", " (ultrafast)"];
        let model = split_version(name).map(|(model, _)| model);
        let model = model.or_else(|| ends.iter().find_map(|end| name.strip_suffix(end)));
        let version = self.versions.had(name)
            || model.is_some_and(|m| self.subagent_models.iter().any(|id| id.eq_ignore_ascii_case(m)));
        let gone = self.signed.is_some()
            && version
            && !self.subagent_models.iter().any(|id| id.eq_ignore_ascii_case(name))
            && self.version_named(name).is_none();
        gone.then(|| format!("{} These are: {}.", not_listed(&shown_model(name)), self.model_names().join(", ")))
    }

    pub fn supports_pictures(&self) -> bool {
        if let Some(&supported) = self.model_images.get(self.base_model()) {
            return supported;
        }
        self.catalogue_pictures()
    }

    pub(crate) fn catalogue_pictures(&self) -> bool {
        crate::probe::picture_support(
            self.catalogue_provider.as_deref().unwrap_or_else(|| self.catalogue()),
            self.base_model(),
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
            model_images: Default::default(),
            catalogue_provider: None,
            context_window: None,
            compaction: None,
            summary_cancel: None,
            summary_budget: None,
            endpoint_name: None,
            endpoint_id: None,
            effort: None,
            default_efforts: Default::default(),
            max_turns: DEFAULT_MAX_TURNS,
            cwd: std::env::current_dir().unwrap_or_default(),
            system_prompt: String::new(),
            system_prompt_suffix: String::new(),
            load_instructions: true,
            load_places: None,
            shell_env_remove: Vec::new(),
            private_folders: Vec::new(),
            read_files: None,
            rules: crate::rules::Rules::default().shared(),
            subagent_limit: crate::subagents::DEFAULT_LIMIT,
            subagent_models: Vec::new(),
            subagent_windows: Default::default(),
            subagent_efforts: Default::default(),
            versions: Default::default(),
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
            session_approvals: None,
            shared_mcp: None,
            child_shells: None,
            capture_scope: None,
            command_output: None,
            parent_undo: None,
            call_gate: None,
            signed: None,
            chatgpt_turn: None,
            refused_reasoning: None,
            search: None,
            search_more: Vec::new(),
            workflows: false,
            #[cfg(any(test, feature = "fake"))]
            workflow_wait: None,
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

    /// A level written into the model id (`o3-low`), which oi-kit reads as the model's.
    fn named_effort(&self) -> Option<Effort> {
        if self.is_claude_model() {
            return None;
        }
        let mut mc = oi_kit_provider_types::model::ModelConfig::new(self.base_model());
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
        mc.thinking_effort().and_then(|te| effort_from_thinking(te, self.base_model()))
    }

    /// The level Default stands for on a Claude model over an OpenAI format, on an endpoint of the
    /// user's own: the gateway runs older models with thinking off when a request names no level,
    /// and the format has no other way to ask. The advertised one, else `high`.
    fn needed_effort(&self) -> Option<Effort> {
        let needed = self.provider.is_none() && self.format != Format::Anthropic && self.is_claude_model();
        needed.then(|| self.default_efforts.get(self.base_model()).copied().unwrap_or(Effort::High))
    }

    /// The level "Default" stands for, to show: the one in the model id, the one that has to be
    /// sent, else the endpoint's advertised default. `None`: nobody says, and only "Default" is
    /// shown.
    pub fn default_effort(&self) -> Option<Effort> {
        let listed = || self.default_efforts.get(self.base_model()).copied();
        self.named_effort().or_else(|| self.needed_effort()).or_else(listed)
    }

    /// The level an endpoint of the user's own is sent: the explicit choice, else the one in the
    /// model id. On Default the field is otherwise left out, so the provider applies its own; the
    /// exception is [`Self::needed_effort`].
    pub fn effective_effort(&self) -> Option<Effort> {
        self.effort.or_else(|| self.named_effort()).or_else(|| self.needed_effort())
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
    fn default_effort_is_the_providers_own() {
        // Claude Code's effortLevel has no say, whatever it is.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".claude")).unwrap();
        std::fs::write(tmp.path().join(".claude/settings.json"), r#"{"effortLevel":"medium"}"#).unwrap();
        let mut claude = Config::new(Format::Anthropic, "http://gw", Secret::default(), "claude-opus-4-7");
        claude.claude_home = Some(tmp.path().to_path_buf());
        assert_eq!((claude.default_effort(), claude.effective_effort()), (None, None));

        // An advertised default is shown, and left for the provider to apply.
        claude.default_efforts.insert("claude-opus-4-7".into(), Effort::High);
        assert_eq!((claude.default_effort(), claude.effective_effort()), (Some(Effort::High), None));
        // It is the model's own, not the endpoint's.
        claude.model = "sonnet".into();
        assert_eq!(claude.default_effort(), None);

        claude.effort = Some(Effort::Max);
        assert_eq!(claude.effective_effort(), Some(Effort::Max));

        // Claude on an OpenAI format: a level is sent, as nothing else turns thinking on.
        for format in [Format::OpenAi, Format::Responses] {
            let mut chat = Config::new(format, "http://gw", Secret::default(), "sonnet");
            chat.claude_home = Some(tmp.path().to_path_buf());
            assert_eq!((chat.default_effort(), chat.effective_effort()), (Some(Effort::High), Some(Effort::High)));
            chat.default_efforts.insert("sonnet".into(), Effort::Low);
            assert_eq!((chat.default_effort(), chat.effective_effort()), (Some(Effort::Low), Some(Effort::Low)));
        }

        let o3_low = Config::new(Format::OpenAi, "http://gw", Secret::default(), "o3-low");
        assert_eq!((o3_low.default_effort(), o3_low.effective_effort()), (Some(Effort::Low), Some(Effort::Low)));
        let mut gpt = Config::new(Format::OpenAi, "http://gw", Secret::default(), "gpt-6.2-sol");
        assert_eq!((gpt.default_effort(), gpt.effective_effort()), (None, None));
        gpt.default_efforts.insert("gpt-6.2-sol".into(), Effort::Medium);
        assert_eq!((gpt.default_effort(), gpt.effective_effort()), (Some(Effort::Medium), None));
    }
}
