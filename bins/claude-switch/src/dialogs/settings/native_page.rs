//! Settings › Native agent (docs/NATIVE-AGENT-PLAN.md, N6): the gateway's endpoints the native
//! agent tab talks to, each with its wire format, address, API key, cold wait (M5 L1: how long a
//! tab on it waits for its cache to go cold), models and their context windows.
//!
//! The key is typed into a secret field and kept in this page's state until Save puts it in the
//! system's credential store (`claude_switch_core::secret`, D4); it is never in the settings file,
//! a notice or a log. An endpoint can name an environment variable instead. Reading the models
//! (`/v1/models`) and Test (one short request) run on a worker thread.
//!
//! Global instructions and skills follow the endpoints (`native_instructions`).
//!
//! Saved rules (roadmap M2 P1) are listed under those, each with Remove: what "Always"
//! saved, for one folder or every folder.
//!
//! MCP servers (roadmap M4 A4, E5) follow: Switch's own list, copied once from OpenCode's local
//! servers, each with a switch and Remove; a form to add one; and the projects' `.mcp.json` servers
//! that `/mcp allow` let run, each with Remove.
use std::collections::HashMap;

use super::{AppState, Dialog, Row, native_instructions, native_providers};
use crate::native_chat_tab::{NativeMode, RulesFrom, choices};
use crate::opencode_chat::types::ModelInfo;
use claude_switch_core::config::{
    COLD_CHOICES, Endpoint, NativeAgent, NativeFormat, NativeMcpServer, NativeRuleKind, SearchKind, SearchProvider,
    valid_env,
};
use mdshared_app::job::Job;

pub(super) mod key_jobs;
mod layout;
mod removal;
#[cfg(test)]
pub(super) use layout::{BACK, NEW_PROVIDER, SEARCH, SERVER, show_add, show_provider};

#[cfg(test)]
pub(super) fn show_command(st: &mut AppState, name: &str) {
    st.native_page.panel = layout::Panel::Command(name.to_owned());
}
pub(super) use layout::{
    INSTRUCTIONS, PERMISSIONS, SearchPanel, TOOLS, index_rows, instructions, is_native, is_note, mark, permissions,
    reset_panel, reveal, rows, title, tools,
};
use mdshared_ui::settings::Value;
use std::time::{Duration, Instant};

pub(crate) const NATIVE_AGENT: &str = "Native agent";
pub(super) const FORMATS: [&str; 3] = ["OpenAI-compatible", "Anthropic", "OpenAI Responses"];

/// The form for a new endpoint.
pub(super) const NEW_NAME: u32 = 12000;
pub(super) const NEW_FORMAT: u32 = 12001;
pub(super) const NEW_URL: u32 = 12002;
pub(super) const ADD: u32 = 12003;
/// "Sign in with ChatGPT": a new endpoint on the user's ChatGPT plan (roadmap M4 A9).
pub(super) const ADD_CHATGPT: u32 = 12004;
/// Each endpoint's rows: `FIRST + STRIDE * slot + part`, with a slot kept for its name.
const FIRST: u32 = 0x4000_0000;
const STRIDE: u32 = 200;
const SHOWN_ENDPOINTS: usize = 16;
const FORMAT: u32 = 1;
const URL: u32 = 2;
const KEY: u32 = 3;
const SAVE_KEY: u32 = 4;
const REMOVE_KEY: u32 = 5;
const READ_MODELS: u32 = 6;
const TEST: u32 = 7;
pub(super) const REMOVE: u32 = 8;
const KEY_ENV: u32 = 9;
/// A ChatGPT endpoint's sign-in, sign-out and usage page.
const SIGN_IN: u32 = 10;
const SIGN_OUT: u32 = 11;
const ANOTHER: u32 = 14;
const CANCEL_LOGIN: u32 = 15;
const USAGE: u32 = 12;
/// The endpoint's cold wait: how long a tab on it waits for its cache to go cold (M5 L1).
const COLD: u32 = 13;
/// A model's context window: `MODEL + its place`, up to 64 models.
const MODEL: u32 = 20;
/// Reset a model's learned lower context limit: `RESET_LEARNED + its place`, up to 64 models.
const RESET_LEARNED: u32 = 100;
/// A saved rule's Remove: `RULE + its place`, for the first `SHOWN_RULES`.
const RULE: u32 = 17000;
const SHOWN_RULES: usize = 1024;
/// A saved "always run outside the sandbox" rule's Remove: `OUTSIDE_RULE + its place`.
const OUTSIDE_RULE: u32 = 14050;
const SHOWN_OUTSIDE_RULES: usize = 300;
/// An MCP server's rows: `MCP_FIRST + MCP_STRIDE * place + part`, up to `SHOWN_MCP`.
const MCP_FIRST: u32 = 14400;
const MCP_STRIDE: u32 = 10;
const SHOWN_MCP: usize = 64;
const MCP_ON: u32 = 0;
const MCP_REMOVE: u32 = 1;
pub(super) const NEW_MCP_NAME: u32 = 15090;
pub(super) const NEW_MCP_COMMAND: u32 = 15091;
pub(super) const ADD_MCP: u32 = 15092;
pub(super) const IMPORT_MCP: u32 = 15093;
/// An allowed project server's Remove: `ALLOWED + its place`.
const ALLOWED: u32 = 15100;
/// The browser switch: Browse in Switch's MCP list, on or off.
pub(super) const BROWSER: u32 = 15095;
pub(super) const CLEAR_REVIEWS: u32 = 15094;
pub(super) const CARD_REVIEWER: u32 = 15096;
pub(super) const SUBAGENT_LIMIT: u32 = 15704;
pub(super) const GOAL_REVIEWER: u32 = 15097;
pub(super) const AUTO_TAB: u32 = 15098;
pub(super) const AUTO_NETWORK_TAB: u32 = 15099;
pub(super) const AUTO_WRITABLE_ADD: u32 = 15420;
pub(super) const AUTO_WRITABLE_REMOVE: u32 = 15421;
const SHOWN_AUTO_WRITABLE: usize = 64;
const AUTO_WRITABLE_CACHE: u32 = AUTO_WRITABLE_REMOVE + SHOWN_AUTO_WRITABLE as u32;
const SHOWN_CACHES: usize = 15;
/// The user's own sites for the sandbox: what is typed, Add, and each one's Remove.
pub(super) const AUTO_EXTRA_SITE_INPUT: u32 = 15800;
pub(super) const AUTO_EXTRA_SITE_ADD: u32 = 15801;
const AUTO_EXTRA_SITE_REMOVE: u32 = 15810;
const SHOWN_AUTO_EXTRA_SITES: usize = claude_switch_agent::sandbox::allowlist::MAX_EXTRA_SITES;
const SHOWN_ALLOWED: usize = 300;

/// A search provider's rows (M5 L9): `SEARCH_FIRST + place * SEARCH_STRIDE + part`.
const SEARCH_FIRST: u32 = 15500;
const SEARCH_STRIDE: u32 = 10;
const SHOWN_SEARCH: usize = 16;
const S_URL: u32 = 0;
const S_KEY: u32 = 1;
const S_SAVE_KEY: u32 = 2;
const S_REMOVE_KEY: u32 = 3;
const S_KEY_ENV: u32 = 4;
const S_DEFAULT: u32 = 5;
const S_REMOVE: u32 = 6;
pub(super) const NEW_SEARCH_NAME: u32 = 15700;
pub(super) const NEW_SEARCH_KIND: u32 = 15701;
pub(super) const NEW_SEARCH_URL: u32 = 15702;
pub(super) const ADD_SEARCH: u32 = 15703;
const SEARCH_KINDS: [&str; 4] = ["SearXNG", "Brave Search", "Tavily", "Exa"];

/// What a worker thread brings back for one endpoint.
pub(super) enum Done {
    Models(Result<claude_switch_agent::probe::ModelRead, String>),
    Test(Result<String, String>),
    SignIn(Result<crate::chatgpt_login::Login, String>),
}

/// Either a Settings-owned worker job or a reused background model-refresh job.
pub(super) enum PageJob {
    Page(Job<Done>),
    Models(Job<Result<claude_switch_agent::probe::ModelRead, String>>),
}

impl PageJob {
    fn finished(&self) -> Option<Option<Done>> {
        match self {
            PageJob::Page(job) => job.finished(),
            PageJob::Models(job) => job.finished().map(|r| r.map(Done::Models)),
        }
    }
}

/// How long the browser has to finish a ChatGPT sign-in.
const SIGN_IN_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);

pub(crate) enum AutoCheckError {
    Unavailable(String),
    Folder(String),
}

pub(crate) struct AutoCheckRequest {
    pub(crate) tab_id: Option<u64>,
    pub(crate) folder: Option<std::path::PathBuf>,
    pub(crate) generation: u64,
}

type WindowEdits = HashMap<(usize, String), (Instant, Option<u64>)>;
/// The model whose window a row holds, by the row's id. The row's label is only for reading.
type ShownModels = HashMap<u32, String>;
type AutoCheckJob = (AutoCheckRequest, Job<Result<(), AutoCheckError>>);

/// The page's state that is not a setting.
#[derive(Default)]
pub(crate) struct Read {
    panel: layout::Panel,
    targets: std::cell::RefCell<removal::Targets>,
    pending_search_keys: Vec<(String, bool)>,
    pending_endpoint_keys: Vec<(String, bool)>,
    pub(super) endpoint_slots: HashMap<String, usize>,
    pub(super) origin_binding_failed: bool,
    next_endpoint_slot: usize,
    window_edits: WindowEdits,
    window_reads: Vec<Endpoint>,
    reading_reset_window: bool,
    shown_models: std::cell::RefCell<ShownModels>,
    /// Typed keys not saved yet, by their name in the credential store ([`Endpoint::secret`]).
    /// Never shown back, never written anywhere else.
    pub(super) typed_keys: HashMap<String, String>,
    /// The form for a new provider.
    pub(super) new: native_providers::New,
    /// "Models by name" as typed, until Use, by endpoint name.
    pub(super) typed_models: HashMap<String, String>,
    /// Whether the credential store holds a key, by its name there (read when the page opens).
    saved: HashMap<String, bool>,
    /// The new endpoint's fields as typed.
    pub(super) new_name: String,
    pub(super) new_format: usize,
    pub(super) new_url: String,
    /// What the last read of the models said, by endpoint name.
    model_notes: HashMap<String, String>,
    /// What the last test said, by endpoint name.
    notes: HashMap<String, String>,
    /// The new MCP server's fields as typed.
    new_mcp_name: String,
    new_mcp_command: String,
    /// What the last MCP add or import said.
    mcp_note: Option<String>,
    /// The ChatGPT endpoints signed in, with the account's email when known (read when the page
    /// opens and after a sign-in or sign-out).
    signed_in: HashMap<String, AccountState>,
    /// The new search provider's fields as typed.
    new_search_name: String,
    new_search_kind: usize,
    new_search_url: String,
    /// The other global instructions file as typed, until it is used.
    pub(super) instructions_file: Option<String>,
    /// Extra sites as typed, until Add.
    pub(super) typed_extra_sites: String,
    /// The global instructions part's files: what a job last found and the job running.
    pub(super) files: native_instructions::Files,
    /// The running read or test: the endpoint's name and its job.
    pub(super) job: Option<(String, PageJob)>,
    /// Background auto-mode availability and folder preflight check (tied to tab + folder; B7).
    pub(crate) auto_check: Option<AutoCheckJob>,
    pub(crate) auto_check_generation: u64,
    caches: Vec<claude_switch_agent::sandbox::caches::Cache>,
    review_job: Option<Job<()>>,
    confirm_clear: bool,
    unused_folders: HashMap<String, String>,
    cache_job: Option<Job<CacheScan>>,
    signing_in: Option<String>,
    revoking: Vec<(String, Job<Result<bool, String>>)>,
    model_job_endpoint: Option<(Endpoint, usize, u64)>,
    credentials: key_jobs::Queue,
}

#[derive(Default)]
struct CacheScan {
    caches: Vec<claude_switch_agent::sandbox::caches::Cache>,
    unused: HashMap<String, String>,
}

impl std::fmt::Debug for Read {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("native_page::Read { .. }")
    }
}

impl Read {
    #[cfg(test)]
    pub(crate) fn save_test_key(st: &mut AppState, name: &str, key: &str) {
        st.native_page.typed_keys.insert(name.to_owned(), key.to_owned());
        save_key(st, name);
        // As the open window does, for as long as it takes: other tests and other processes take
        // their turns at the user's one key store. The limit only ends a save that hangs.
        let deadline = Instant::now() + Duration::from_secs(300);
        while st.native_page.credentials.changing(name) {
            assert!(Instant::now() < deadline, "the key save did not end");
            if !key_jobs::take(st) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// A typed key has not reached the store yet.
    pub(crate) fn saves_key(&self) -> bool {
        self.credentials.saves()
    }

    /// A new provider's form waits for the settings to take it.
    pub(super) fn adds_provider(&self) -> bool {
        self.credentials.adds()
    }

    pub(crate) fn key_is_changing(&self, name: &str) -> bool {
        self.credentials.changing(name)
    }

    pub(crate) fn job_running_for(&self, name: &str) -> bool {
        self.job.as_ref().is_some_and(|(active, _)| active == name)
            || self.revoking.iter().any(|(active, _)| active == name)
    }

    #[cfg(test)]
    pub(crate) fn has_job(&self) -> bool {
        self.job.is_some()
    }
}

pub(super) fn owns(id: u32) -> bool {
    (NEW_NAME..=ADD_CHATGPT).contains(&id)
        || (native_providers::PICK..native_providers::ADD_ROWS_END).contains(&id)
        || id >= FIRST
        || layout::owns_navigation(id)
        || (RULE..RULE + SHOWN_RULES as u32).contains(&id)
        || (OUTSIDE_RULE..OUTSIDE_RULE + SHOWN_OUTSIDE_RULES as u32).contains(&id)
        || (MCP_FIRST..=BROWSER).contains(&id)
        || matches!(
            id,
            SUBAGENT_LIMIT
                | CARD_REVIEWER
                | GOAL_REVIEWER
                | AUTO_TAB
                | AUTO_NETWORK_TAB
                | AUTO_EXTRA_SITE_INPUT
                | AUTO_EXTRA_SITE_ADD
        )
        || (AUTO_WRITABLE_ADD..AUTO_WRITABLE_CACHE + SHOWN_CACHES as u32).contains(&id)
        || (AUTO_EXTRA_SITE_REMOVE..AUTO_EXTRA_SITE_REMOVE + SHOWN_AUTO_EXTRA_SITES as u32).contains(&id)
        || (ALLOWED..ALLOWED + SHOWN_ALLOWED as u32).contains(&id)
        || (SEARCH_FIRST..=ADD_SEARCH).contains(&id)
        || native_instructions::owns(id)
}

/// The endpoint and the part of it an id stands for.
fn part(id: u32) -> Option<(usize, u32)> {
    (id >= FIRST).then(|| (((id - FIRST) / STRIDE) as usize, (id - FIRST) % STRIDE))
}

pub(super) fn id(index: usize, part: u32) -> u32 {
    FIRST + STRIDE * index as u32 + part
}

fn format_index(format: NativeFormat) -> usize {
    match format {
        NativeFormat::OpenAi | NativeFormat::Provider => 0,
        NativeFormat::Responses => 2,
        NativeFormat::Anthropic => 1,
    }
}

fn format_of(index: usize) -> NativeFormat {
    match index {
        1 => NativeFormat::Anthropic,
        2 => NativeFormat::Responses,
        _ => NativeFormat::OpenAi,
    }
}

pub(super) fn key_storage_help() -> &'static str {
    if cfg!(windows) {
        "Kept in Credential Manager."
    } else if cfg!(target_os = "macos") {
        "Kept in the Keychain, not in settings."
    } else {
        "Kept in a private file, not in settings."
    }
}

fn goal_reviewers(st: &AppState) -> Vec<ModelInfo> {
    let saved = st.config.native_agent.goal_reviewer.as_ref().map(|(endpoint, model)| (&**endpoint, &**model));
    choices::for_requests(&st.config.native_agent.endpoints, saved)
}

fn card_reviewers(st: &AppState) -> Vec<ModelInfo> {
    let saved = st.config.native_agent.card_reviewer.as_ref().map(|(endpoint, _, model)| (&**endpoint, &**model));
    choices::for_requests(&st.config.native_agent.endpoints, saved)
}

fn reviewer_label(model: &ModelInfo) -> String {
    format!("{} · {}", model.provider, model.shown_name())
}

/// Where the goal reviewer stands in `models`.
fn goal_reviewer_at(st: &AppState, models: &[ModelInfo]) -> Option<usize> {
    let (endpoint, model) = st.config.native_agent.goal_reviewer.as_ref()?;
    models.iter().position(|m| m.provider == *endpoint && m.id == *model)
}

fn reviewer_choices(st: &AppState, models: &[ModelInfo]) -> Vec<String> {
    let mut labels = vec!["Tab’s model".to_owned()];
    labels.extend(models.iter().map(reviewer_label));
    if let Some(saved) = &st.config.native_agent.goal_reviewer
        && goal_reviewer_at(st, models).is_none()
    {
        labels.push(format!("{} · {} (unavailable)", saved.0, saved.1));
    }
    labels
}

/// The permission reviewer's options and the one that is picked: "Off", the models, and a saved
/// choice that is gone.
fn card_choices(st: &AppState, models: &[ModelInfo]) -> (Vec<String>, usize) {
    let mut options = vec!["Off".to_owned()];
    options.extend(models.iter().map(reviewer_label));
    let agent = &st.config.native_agent;
    let picked = agent.card_reviewer.as_ref().map_or(0, |(_, _, model)| {
        models.iter().position(|m| m.id == *model && agent.card_reviewer_for(&m.provider).is_some()).map_or_else(
            || {
                options.push("Unavailable".to_owned());
                options.len() - 1
            },
            |index| index + 1,
        )
    });
    (options, picked)
}

/// Whether auto mode is offered on this build at all (not locked behind Windows rollout approval).
/// A machine where the sandbox check has not run yet or failed still counts as offered.
pub(super) fn auto_mode_offered() -> bool {
    #[cfg(windows)]
    {
        claude_switch_agent::sandbox::note_included()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn reviewer_row(st: &AppState) -> Row {
    let models = goal_reviewers(st);
    let labels = reviewer_choices(st, &models);
    let names: Vec<_> = labels.iter().map(String::as_str).collect();
    let selected = st.config.native_agent.goal_reviewer.as_ref().map_or(0, |_| {
        // A saved reviewer absent from the list is shown last, as unavailable.
        goal_reviewer_at(st, &models).map_or(names.len() - 1, |i| i + 1)
    });
    Row::choice(GOAL_REVIEWER, "Goal reviewer", &names, selected)
        .help("Use the tab’s model unless a reviewer is selected.")
}

fn subagent_row(st: &AppState) -> Row {
    let limits: Vec<_> = (1..=NativeAgent::MAX_SUBAGENTS).map(|n| n.to_string()).collect();
    let labels: Vec<_> = limits.iter().map(String::as_str).collect();
    Row::choice(SUBAGENT_LIMIT, "Subagents at once", &labels, st.config.native_agent.new_chat_subagent_limit() - 1)
        .help("For new chats. Use /subagents to change it in one chat.")
}

/// The permission reviewer, what it sees and costs, and its record on this computer.
fn review_rows(st: &AppState) -> Vec<Row> {
    let (options, selected) = card_choices(st, &card_reviewers(st));
    let options: Vec<_> = options.iter().map(String::as_str).collect();
    let mut rows = vec![
        Row::header("Reviewed mode · Compare decisions on this PC"),
        Row::header("You decide every card. Reviews run in the background."),
        Row::header("Only tabs on the selected endpoint use this model."),
        Row::header("It receives the tool category, known command family,"),
        Row::header("risk flags and whether the command leaves the sandbox."),
        Row::header("No raw arguments, file contents or keys in the prompt."),
        Row::header("Up to 20 paid calls per tab, 10 seconds each."),
        Row::choice(CARD_REVIEWER, "Permission reviewer", &options, selected).help("Logs only. Never approves a tool."),
        Row::header("Requests 2,048 tokens including thinking."),
        Row::header("Gateways may not limit thinking."),
        Row::header("No output cap for ChatGPT sign-ins."),
        Row::header("Timeout costs are estimates when priced."),
    ];
    if let Some(folder) = st.native_private_folders().first() {
        rows.extend(crate::native_chat::review_log::lines(folder).into_iter().map(Row::header));
        rows.push(if st.native_page.confirm_clear {
            Row::action(CLEAR_REVIEWS, "Delete all local reviews?", "Confirm deletion")
        } else {
            Row::action(CLEAR_REVIEWS, "Local review history", "Delete")
        });
    }
    rows
}

fn endpoint_rows(st: &AppState, i: usize, e: &Endpoint) -> Vec<Row> {
    let mut rows = Vec::new();
    if e.chatgpt {
        rows.extend(chatgpt_rows(st, i, e));
        return rows;
    }
    if let Some(p) = &e.provider {
        rows.extend(native_providers::rows(st, i, e, p));
        return rows;
    }
    rows.push(Row::header("Connection"));
    rows.push(Row::choice(id(i, FORMAT), "Format", &FORMATS, format_index(e.format)).help(match e.format {
        NativeFormat::Anthropic => "Claude models; keeps prompt caching.",
        NativeFormat::OpenAi => "GPT models, Chat Completions.",
        NativeFormat::Responses | NativeFormat::Provider => "GPT models, Responses; what ChatGPT sign-in uses.",
    }));
    rows.push(
        Row::text(id(i, URL), "Address", e.base_url.clone())
            .placeholder("http://gateway:8080")
            .help("The gateway's address; /v1 is added."),
    );
    rows.extend(key_rows(st, i, e));
    if e.caches_between_turns() {
        rows.push(cold_row(i, e));
    }
    rows.extend(model_rows(st, i, e));
    rows.push(end_rows(i));
    rows
}

/// Inventory of editable controls across the native sections and their subpages.
#[cfg(test)]
pub(super) fn rows_with_auto_offered(st: &AppState, auto_offered: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    for e in st.config.native_agent.endpoints.iter().take(SHOWN_ENDPOINTS) {
        if let Some(&i) = st.native_page.endpoint_slots.get(&e.name) {
            rows.extend(endpoint_rows(st, i, e));
        }
    }
    rows.extend(native_providers::add_rows(st));
    rows.push(subagent_row(st));
    rows.push(reviewer_row(st));
    rows.extend(review_rows(st));
    rows.extend(auto_mode_rows(st, auto_offered));
    rows.extend(native_instructions::rows(st));
    rows.extend(rule_rows(st, auto_offered));
    rows.push(browser_row(st));
    rows.extend(add_mcp_rows(st));
    rows.extend(mcp_rows(st));
    for p in &st.config.native_agent.search {
        rows.extend(search_rows(st, Some(&p.name)));
    }
    rows.extend(search_rows(st, None));
    rows
}

/// An endpoint's key: typed, saved or from a variable.
pub(super) fn key_rows(st: &AppState, i: usize, e: &Endpoint) -> Vec<Row> {
    let (page, secret) = (&st.native_page, e.secret());
    let mut rows = Vec::new();
    let saved = page.saved.get(&secret).copied().unwrap_or(false);
    let typed = page.typed_keys.get(&secret).cloned().unwrap_or_default();
    rows.push(
        Row::text(id(i, KEY), "API key", typed)
            .secret()
            .placeholder(if saved { "Saved" } else { "Not set" })
            .help(key_storage_help()),
    );
    let key_state = match (&e.key_env, saved) {
        (Some(var), _) => format!("Key: from {var}"),
        (None, true) => "Key: saved".to_owned(),
        (None, false) if e.provider.as_ref().is_some_and(|p| p.key_pending) => {
            if page.key_is_changing(&secret) {
                "Key: saving".into()
            } else {
                "Key: enter the key again".into()
            }
        }
        (None, false) => "Key: not set".to_owned(),
    };
    rows.push(Row::toggle(id(i, SAVE_KEY), key_state, false));
    if saved {
        rows.push(Row::action(id(i, REMOVE_KEY), "The saved key", "Remove"));
    }
    rows.push(
        Row::text(id(i, KEY_ENV), "Key from a variable", e.key_env.clone().unwrap_or_default())
            .placeholder("none")
            .help("Used instead of the saved key."),
    );
    rows
}

/// An endpoint's models, each with its window, and the row that tests the first.
pub(super) fn model_rows(st: &AppState, i: usize, e: &Endpoint) -> Vec<Row> {
    let page = &st.native_page;
    let mut rows = Vec::new();
    let busy = page.job.as_ref().is_some_and(|(name, _)| *name == e.name);
    let models = if busy {
        "Working…".to_owned()
    } else if let Some(note) = page.model_notes.get(&e.name) {
        note.clone()
    } else if e.models.is_empty() {
        "Models: none read".to_owned()
    } else {
        format!("Models: {}", e.models.len())
    };
    rows.push(Row::header(format!("Models ({})", e.models.len())));
    rows.push(Row::action(id(i, READ_MODELS), models, "Read models"));
    for (k, m) in e.models.iter().enumerate().take(64) {
        page.shown_models.borrow_mut().insert(id(i, MODEL + k as u32), m.id.clone());
        let learned = m.window.typed.is_none().then(|| st.config.native_agent.learned_window(e, &m.id)).flatten();
        let used = st.effective_window_for(e, &m.id);
        let help = match (m.window.typed, used) {
            (Some(_), _) => "Context window (manual override).".to_owned(),
            (_, Some(w)) => format!("Using {w} tokens."),
            _ => "Context window in tokens.".to_owned(),
        };
        rows.push(
            Row::text(
                id(i, MODEL + k as u32),
                m.id.clone(),
                m.window.typed.or(m.window.reported).map(|w| w.to_string()).unwrap_or_default(),
            )
            .placeholder(match used {
                Some(window) => format!("{window} in use"),
                None => format!("not known, {} assumed", claude_switch_agent::config::effective_window(None)),
            })
            .help(help),
        );
        if let Some(w) = learned {
            rows.push(Row::action(
                id(i, RESET_LEARNED + k as u32),
                format!("Learned limit for {}: {w} tokens", m.id),
                "Reset",
            ));
        }
    }
    let identity = e.window_identity();
    for w in st
        .config
        .native_agent
        .unlisted_windows
        .iter()
        .filter(|w| w.endpoint_identity == identity && !e.models.iter().any(|m| m.id == w.model))
    {
        let Some(used) = st.effective_window_for(e, &w.model) else { continue };
        rows.push(Row::header(format!("{} (unlisted) · {used} tokens", w.model)));
    }
    let test = page.notes.get(&e.name).cloned().unwrap_or_else(|| match e.models.first() {
        Some(m) => format!("Test with {}", m.id),
        None => "Test: read the models first".to_owned(),
    });
    rows.push(Row::action(id(i, TEST), test, "Test"));
    rows
}

pub(super) fn end_rows(i: usize) -> Row {
    Row::action(id(i, REMOVE), "This endpoint and its saved key", "Remove")
}

/// What the cold-wait row's choices mean, in order: the format's default, [`COLD_CHOICES`], and
/// the endpoint's own saved value last when it is among neither, so that it is shown as it is.
fn cold_values(e: &Endpoint) -> Vec<Option<u32>> {
    let mut values: Vec<Option<u32>> = std::iter::once(None).chain(COLD_CHOICES.map(Some)).collect();
    if e.cold_minutes.is_some_and(|m| !COLD_CHOICES.contains(&m)) {
        values.push(e.cold_minutes);
    }
    values
}

/// How long a native tab on the endpoint waits after its last turn before an early compaction
/// (M5 L1): an estimate set just before the gateway gives an idle conversation up, so that its
/// cache has usually gone by then. The first choice is the format's default, with its number of
/// minutes.
pub(super) fn cold_row(i: usize, e: &Endpoint) -> Row {
    let values = cold_values(e);
    let labels: Vec<String> = values
        .iter()
        .map(|m| match m {
            None => format!("Default ({} minutes)", e.format.cold_minutes()),
            Some(m) => format!("{m} minutes"),
        })
        .collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let at = values.iter().position(|m| *m == e.cold_minutes).unwrap_or(0);
    Row::choice(id(i, COLD), "Wait for a cold cache", &labels, at).help("Match the gateway's idle time.")
}

/// One line: the page cuts a longer one.
const SEARCH_FOOTER: &str = "Native tabs use these providers from their next request";

/// The search providers WebSearch can use (M5 L9, E8), and the form for a new one.
fn search_rows(st: &AppState, selected: Option<&str>) -> Vec<Row> {
    let agent = &st.config.native_agent;
    let page = &st.native_page;
    let mut rows = vec![Row::header("Web search")];
    if agent.search.is_empty() {
        rows.push(Row::header("None yet: native tabs have no WebSearch until you add one"));
    }
    rows.push(Row::header("SearXNG and Brave can retry failed or empty searches through each other."));
    let default = agent.search_provider().map(|p| p.name.clone());
    for (i, p) in agent.search.iter().enumerate().take(SHOWN_SEARCH) {
        if selected != Some(&p.name) {
            continue;
        }
        let sid = |part| SEARCH_FIRST + i as u32 * SEARCH_STRIDE + part;
        rows.push(Row::header(format!("{} · {}", p.name, p.kind.label())));
        let help = match p.kind {
            SearchKind::SearXng => "settings.yml: json in search.formats.",
            _ => "Empty: the provider's own address.",
        };
        rows.push(
            Row::text(sid(S_URL), "Address", p.base_url.clone())
                .placeholder(if p.kind == SearchKind::SearXng { "http://searxng:8888" } else { "default" })
                .help(help),
        );
        if p.kind != SearchKind::SearXng {
            let secret = claude_switch_core::config::search_secret(&p.name);
            let saved = page.saved.get(&secret).copied().unwrap_or(false);
            let typed = page.typed_keys.get(&secret).cloned().unwrap_or_default();
            let help = if p.kind == SearchKind::Brave {
                // The short form: the whole line has to fit the narrowest page.
                let place = key_storage_help().trim_start_matches("Kept in ").trim_end_matches('.');
                format!("In {}. Adds WebResearch.", place.trim_end_matches(", not in settings"))
            } else {
                key_storage_help().to_owned()
            };
            rows.push(
                Row::text(sid(S_KEY), "API key", typed)
                    .secret()
                    .placeholder(if saved { "Saved" } else { "Not set" })
                    .help(help),
            );
            let key_state = match (&p.key_env, saved) {
                (Some(var), _) => format!("Key: from {var}"),
                (None, true) => "Key: saved".to_owned(),
                (None, false) => "Key: not set".to_owned(),
            };
            rows.push(Row::action(sid(S_SAVE_KEY), key_state, "Save key"));
            if saved {
                rows.push(Row::action(sid(S_REMOVE_KEY), "The saved key", "Remove"));
            }
            rows.push(
                Row::text(sid(S_KEY_ENV), "Key from a variable", p.key_env.clone().unwrap_or_default())
                    .placeholder("none")
                    .help("Used instead of the saved key."),
            );
        }
        rows.push(
            Row::toggle(sid(S_DEFAULT), "Used for WebSearch", default.as_deref() == Some(p.name.as_str()))
                .help("First choice for each query."),
        );
        rows.push(Row::action(sid(S_REMOVE), format!("The provider {}", p.name), "Remove"));
    }
    if selected.is_some() {
        return rows;
    }
    rows.extend([
        Row::text(NEW_SEARCH_NAME, "Name", page.new_search_name.clone()).placeholder("Home SearXNG"),
        Row::choice(NEW_SEARCH_KIND, "Kind", &SEARCH_KINDS, page.new_search_kind),
        Row::text(NEW_SEARCH_URL, "Address", page.new_search_url.clone())
            .placeholder("http://searxng:8888")
            .help("Needed for SearXNG; optional for others."),
        Row::action(ADD_SEARCH, "The search provider above", "Add"),
        Row::header("Web search and research ask unless the mode or a rule allows them"),
        Row::header(SEARCH_FOOTER),
    ]);
    rows
}

/// One search provider's change, or the new provider's form. False when the page needs no
/// rebuild (typing).
fn search_change(st: &mut AppState, id: u32, value: Option<Value>) -> bool {
    match (id, value) {
        (NEW_SEARCH_NAME, Some(Value::Text(t))) => {
            st.native_page.new_search_name = t;
            return false;
        }
        (NEW_SEARCH_KIND, Some(Value::Choice(c))) => st.native_page.new_search_kind = c.min(SEARCH_KINDS.len() - 1),
        (NEW_SEARCH_URL, Some(Value::Text(t))) => {
            st.native_page.new_search_url = t;
            return false;
        }
        (ADD_SEARCH, None) => add_search(st),
        (id, value) => {
            let i = ((id - SEARCH_FIRST) / SEARCH_STRIDE) as usize;
            let part = (id - SEARCH_FIRST) % SEARCH_STRIDE;
            let Some(p) = st.config.native_agent.search.get(i).cloned() else { return false };
            let secret = claude_switch_core::config::search_secret(&p.name);
            match (part, value) {
                (S_URL, Some(Value::Text(t))) => {
                    let t = t.trim();
                    if p.kind != SearchKind::SearXng || !t.is_empty() {
                        st.config.native_agent.search[i].base_url = t.to_owned();
                        save(st);
                        st.sync_native_search();
                    }
                    return false;
                }
                (S_KEY, Some(Value::Text(t))) => {
                    st.native_page.typed_keys.insert(secret, t);
                    return false;
                }
                (S_SAVE_KEY, None) => save_key(st, &secret),
                (S_REMOVE_KEY, None) => {
                    remove_key(st, &secret);
                }
                (S_KEY_ENV, Some(Value::Text(t))) => {
                    let t = t.trim();
                    let var = (!t.is_empty()).then(|| t.to_owned());
                    if var.as_deref().is_none_or(claude_switch_core::config::valid_env) {
                        st.config.native_agent.search[i].key_env = var;
                        save(st);
                        st.sync_native_search();
                    }
                    return false;
                }
                (S_DEFAULT, Some(Value::Bool(on))) => {
                    let agent = &mut st.config.native_agent;
                    agent.search_default = if on {
                        Some(p.name.clone())
                    } else {
                        // Off on the one in use: the next one takes over.
                        agent.search.iter().find(|x| x.name != p.name).map(|x| x.name.clone())
                    };
                    save(st);
                    st.sync_native_search();
                }
                (S_REMOVE, None) => {
                    if st.config_damaged {
                        return false;
                    }
                    st.native_page.pending_search_keys.push((secret, p.kind != SearchKind::SearXng));
                    let agent = &mut st.config.native_agent;
                    agent.search.remove(i);
                    if agent.search_default.as_deref() == Some(p.name.as_str()) {
                        agent.search_default = None;
                    }
                    save(st);
                    st.sync_native_search();
                }
                _ => return false,
            }
        }
    }
    true
}

fn add_search(st: &mut AppState) {
    let name = st.native_page.new_search_name.trim().to_owned();
    let url = st.native_page.new_search_url.trim().to_owned();
    let kind = SearchKind::ALL[st.native_page.new_search_kind.min(SearchKind::ALL.len() - 1)];
    let list = &st.config.native_agent.search;
    let why = if name.is_empty() {
        Some("Give it a name.")
    } else if kind == SearchKind::SearXng && url.is_empty() {
        Some("A SearXNG provider needs its address.")
    } else if list.iter().any(|p| same_name(&p.name, &name)) {
        Some("A search provider has that name already.")
    } else if list.len() >= SHOWN_SEARCH {
        Some("Sixteen search providers is the most.")
    } else if name.chars().any(char::is_control) || name.len() > 64 {
        Some("The name is too long or has a control character.")
    } else {
        None
    };
    if let Some(why) = why {
        st.error("The search provider was not added", why.to_owned());
        return;
    }
    st.config.native_agent.search.push(SearchProvider { name, kind, base_url: url, key_env: None });
    st.native_page.new_search_name.clear();
    st.native_page.new_search_url.clear();
    save(st);
    st.sync_native_search();
}

/// Switch's MCP servers, the form for a new one, and the projects' servers allowed to run.
fn add_mcp_rows(st: &AppState) -> Vec<Row> {
    let page = &st.native_page;
    vec![
        Row::text(NEW_MCP_NAME, "Name", page.new_mcp_name.clone()).placeholder("browse"),
        Row::text(NEW_MCP_COMMAND, "Command", page.new_mcp_command.clone())
            .placeholder("npx -y some-mcp-server")
            .help("Prompts depend on the tab’s mode and saved rules."),
        Row::action(ADD_MCP, page.mcp_note.clone().unwrap_or_else(|| "The server above".into()), "Add"),
    ]
}

fn mcp_rows(st: &AppState) -> Vec<Row> {
    let agent = &st.config.native_agent;
    let mut rows = vec![Row::header(format!("MCP servers ({})", agent.mcp.len()))];
    for (i, server) in agent.mcp.iter().enumerate().take(SHOWN_MCP) {
        rows.push(Row::action(
            mcp_id(i, MCP_ON),
            server.name.clone(),
            if server.enabled { "Turn off" } else { "Turn on" },
        ));
    }
    rows.extend([
        Row::action(
            IMPORT_MCP,
            st.native_page.mcp_note.clone().unwrap_or_else(|| "OpenCode's local servers not in this list".into()),
            "Copy",
        ),
        Row::header("Allowed from projects' .mcp.json"),
    ]);
    if agent.mcp_allowed.is_empty() {
        rows.push(Row::header("None yet: /mcp allow NAME in a native tab adds one"));
    }
    for (i, a) in agent.mcp_allowed.iter().enumerate().take(SHOWN_ALLOWED) {
        rows.push(Row::action(ALLOWED + i as u32, a.name.clone(), "Remove").help(format!("In {}", a.folder)));
    }
    rows.push(Row::header("Native tabs use these from their next request"));
    rows
}

/// Chrome and Firefox through OpenCode Browse (roadmap M4 A6): a switch while Browse is installed,
/// a line saying how to get it while it is not. Switch never installs it.
fn browser_row(st: &AppState) -> Row {
    let installed = st.native_page.files.browse.is_some();
    let on = st.config.native_agent.mcp.iter().any(|s| s.enabled && claude_switch_core::config::is_browse(s));
    let found = installed || st.config.native_agent.mcp.iter().any(claude_switch_core::config::is_browse);
    if found {
        Row::toggle(BROWSER, "Chrome and Firefox in native tabs", on)
            .help("Through OpenCode Browse. Prompts depend on the tab’s mode and saved rules.")
    } else {
        Row::header("Install OpenCode Browse to use Chrome and Firefox")
    }
}

/// The browser switch: on enables Browse's entry, adding it when the list has none; off turns
/// every Browse entry off and keeps it.
fn set_browser(st: &mut AppState, on: bool) {
    let found = st.native_page.files.browse.as_deref();
    let servers = &mut st.config.native_agent.mcp;
    let mut any = false;
    for s in servers.iter_mut().filter(|s| claude_switch_core::config::is_browse(s)) {
        s.enabled = on;
        claude_switch_core::config::browse_plain(s);
        any = true;
    }
    if on && !any {
        let Some(command) = found else { return };
        let mut entry = claude_switch_core::config::browse_server(command);
        if servers.iter().any(|s| s.name == entry.name) {
            entry.name = "browser".into();
            servers.retain(|s| s.name != entry.name);
        }
        servers.push(entry);
    }
    save(st);
    st.sync_native_mcp();
}

fn mcp_id(index: usize, part: u32) -> u32 {
    MCP_FIRST + MCP_STRIDE * index as u32 + part
}

/// A command line as words: spaces split it, double quotes keep spaces in one word.
fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut word));
                    any = false;
                }
            }
            c => {
                word.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(word);
    }
    out
}

fn add_mcp(st: &mut AppState) {
    let name = st.native_page.new_mcp_name.trim().to_owned();
    let line = words(&st.native_page.new_mcp_command);
    let agent = &mut st.config.native_agent;
    let note = if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        "Name: letters, digits, - and _ only"
    } else if agent.mcp.iter().any(|s| s.name == name) {
        "A server has that name already"
    } else if line.is_empty() {
        "Type the command that starts it"
    } else if agent.mcp.len() >= SHOWN_MCP {
        "The list is full"
    } else {
        let mut line = line.into_iter();
        let command = line.next().unwrap_or_default();
        agent.mcp.push(NativeMcpServer { name, command, args: line.collect(), env: Vec::new(), enabled: true });
        st.native_page.new_mcp_name.clear();
        st.native_page.new_mcp_command.clear();
        st.native_page.mcp_note = None;
        save(st);
        st.sync_native_mcp();
        return;
    };
    st.native_page.mcp_note = Some(note.to_owned());
}

fn import_mcp(st: &mut AppState) {
    let crate::source::Source::Real(roots) = &st.source else {
        st.native_page.mcp_note = Some("The demo has no OpenCode settings".into());
        return;
    };
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from);
    let custom = std::env::var_os("OPENCODE_CONFIG").map(std::path::PathBuf::from);
    let files = claude_switch_core::bridge::folders::opencode_files(&roots.home, xdg.as_deref(), custom.as_deref());
    let agent = &mut st.config.native_agent;
    let mut added = 0;
    for s in claude_switch_core::config::opencode_mcp(&files) {
        if agent.mcp.len() < SHOWN_MCP && !agent.mcp.iter().any(|x| x.name == s.name) {
            agent.mcp.push(s);
            added += 1;
        }
    }
    agent.mcp_imported = true;
    st.native_page.mcp_note = Some(match added {
        0 => "Copied none: nothing new in OpenCode's".to_owned(),
        1 => "Copied 1 server from OpenCode's".to_owned(),
        n => format!("Copied {n} servers from OpenCode's"),
    });
    save(st);
    st.sync_native_mcp();
}

/// A change or a press in the MCP part. False when the page needs no rebuild (typing).
fn mcp_change(st: &mut AppState, id: u32, value: Option<Value>) -> bool {
    match (id, value) {
        (NEW_MCP_NAME, Some(Value::Text(t))) => {
            st.native_page.new_mcp_name = t;
            false
        }
        (NEW_MCP_COMMAND, Some(Value::Text(t))) => {
            st.native_page.new_mcp_command = t;
            false
        }
        (ADD_MCP, None) => {
            add_mcp(st);
            true
        }
        (IMPORT_MCP, None) => {
            import_mcp(st);
            true
        }
        (BROWSER, Some(Value::Bool(on))) => {
            set_browser(st, on);
            true
        }
        (id, None) if (ALLOWED..ALLOWED + SHOWN_ALLOWED as u32).contains(&id) => {
            let i = (id - ALLOWED) as usize;
            if i < st.config.native_agent.mcp_allowed.len() {
                st.config.native_agent.mcp_allowed.remove(i);
                save(st);
                st.sync_native_mcp();
            }
            true
        }
        (id, value) if (MCP_FIRST..MCP_FIRST + MCP_STRIDE * SHOWN_MCP as u32).contains(&id) => {
            let (i, part) = (((id - MCP_FIRST) / MCP_STRIDE) as usize, (id - MCP_FIRST) % MCP_STRIDE);
            let servers = &mut st.config.native_agent.mcp;
            if i >= servers.len() {
                return false;
            }
            match (part, value) {
                (MCP_ON, Some(Value::Bool(on))) => servers[i].enabled = on,
                (MCP_REMOVE, None) => {
                    servers.remove(i);
                }
                _ => return false,
            }
            save(st);
            st.sync_native_mcp();
            true
        }
        _ => false,
    }
}

type AccountState = Result<Option<String>, String>;

/// A ChatGPT endpoint's rows: who is signed in, sign in or out, the usage page, its models.
fn chatgpt_rows(st: &AppState, i: usize, e: &claude_switch_core::config::Endpoint) -> Vec<Row> {
    let page = &st.native_page;
    let busy = page.job.as_ref().is_some_and(|(name, _)| *name == e.name);
    let signed = page.signed_in.get(&e.name);
    let mut rows = vec![Row::header(format!("{} · ChatGPT plan", e.name))];
    let state = match (busy, signed) {
        (true, _) => "Working…".to_owned(),
        (false, Some(Ok(Some(email)))) => format!("Signed in as {email}"),
        (false, Some(Ok(None))) => "Signed in".to_owned(),
        (false, Some(Err(why))) => why.clone(),
        (false, None) => "Not signed in".to_owned(),
    };
    if page.signing_in.as_deref() == Some(&e.name) {
        rows.push(Row::action(id(i,CANCEL_LOGIN),"Waiting for OpenAI…","Cancel")
            .help("If OpenAI says the app is only available to workspace members, cancel and choose Use another account. Check the workspace in the new browser page."));
        return rows;
    }
    if page.revoking.iter().any(|(n, _)| n == &e.name) {
        rows.push(Row::header("Signing out…"));
        return rows;
    }
    let again = if signed.is_some() { "Sign in again" } else { "Sign in" };
    rows.push(Row::action(id(i, SIGN_IN), state, again).help("Opens OpenAI's sign-in in your browser."));
    rows.push(Row::action(id(i, ANOTHER), "Different account or workspace", "Use another account"));
    if signed.is_some() {
        rows.push(Row::action(id(i, SIGN_OUT), "This computer's sign-in", "Sign out"));
    }
    rows.push(Row::action(id(i, USAGE), "What Switch used of your plan", "Open"));
    rows.push(cold_row(i, e));
    if !crate::chatgpt_login::signed_out(&e.name) {
        rows.extend(model_rows(st, i, e));
    }
    rows.push(Row::action(id(i, REMOVE), "This endpoint and its sign-in", "Remove"));
    rows
}

/// Adds a ChatGPT endpoint and starts its sign-in.
fn add_chatgpt(st: &mut AppState) {
    let endpoints = &st.config.native_agent.endpoints;
    if endpoints.len() >= 16 {
        st.error("The endpoint was not added", "Sixteen endpoints is the most.".into());
        return;
    }
    let name = (1..)
        .map(|n| if n == 1 { "ChatGPT".to_owned() } else { format!("ChatGPT {n}") })
        .find(|n| !endpoints.iter().any(|e| same_name(&e.name, n)))
        .unwrap_or_default();
    let i = st.config.native_agent.add_endpoint(Endpoint {
        name: name.clone(),
        format: NativeFormat::Responses,
        base_url: claude_switch_agent::chatgpt::API.to_owned(),
        key_env: None,
        env_origin_unverified: false,
        chatgpt: true,
        models: Vec::new(),
        cold_minutes: None,
        speed_tiers: Default::default(),
        provider: None,
    });
    st.bump_native_endpoint_generation(&name);
    save(st);
    sign_in(st, i, true);
}

/// Opens OpenAI's sign-in in the browser and waits for it on a worker thread.
fn sign_in(st: &mut AppState, i: usize, another: bool) {
    if st.native_page.job.is_some() {
        st.toast("Wait for the read or test that is running.".into(), std::time::Instant::now());
        return;
    }
    let crate::source::Source::Real(roots) = &st.source else {
        st.toast("The demo signs in to nothing.".into(), std::time::Instant::now());
        return;
    };
    let roots = roots.clone();
    let host = match &st.config.native_agent.chatgpt_host_id {
        Some(h) => h.clone(),
        None => {
            let h = claude_switch_agent::chatgpt::new_host_id();
            st.config.native_agent.chatgpt_host_id = Some(h.clone());
            save(st);
            h
        }
    };
    let name = st.config.native_agent.endpoints[i].name.clone();
    let endpoint = name.clone();
    let job = Job::start(st.wake_fn(), move |cancel, _| {
        Done::SignIn(crate::chatgpt_login::login(&roots, &endpoint, another, &host, SIGN_IN_LIMIT, || {
            cancel.cancelled()
        }))
    });
    match job {
        Ok(job) => {
            st.native_page.signing_in = Some(name.clone());
            st.native_page.job = Some((name, PageJob::Page(job)));
        }
        Err(e) => st.error("The sign-in did not start", e.to_string()),
    }
}

/// The worker keeps the latest refresh token until OpenAI has answered.
fn sign_out(st: &mut AppState, name: &str) -> bool {
    let crate::source::Source::Real(roots) = &st.source else { return true };
    let roots = roots.clone();
    let endpoint = name.to_owned();
    match Job::start(st.wake_fn(), move |_, _| crate::chatgpt_login::logout(&roots, &endpoint)) {
        Ok(job) => {
            st.native_page.revoking.push((name.to_owned(), job));
            st.bump_native_endpoint_generation(name);
            true
        }
        Err(e) => {
            st.native_settings_error("Sign-out could not start", e.to_string());
            false
        }
    }
}

fn unconfirmed(st: &mut AppState) {
    st.warn(
        "OpenAI did not confirm sign-out",
        "The sign-in was removed here. You can disconnect the app in ChatGPT Settings.".into(),
    );
}

fn active_native_tab(st: &AppState) -> Option<(u64, bool, bool)> {
    let id = st.tabs.active?;
    let native = st.tabs.get(id)?.native.as_ref()?;
    Some((id, native.mode == NativeMode::Sandbox, native.network))
}

fn auto_mode_rows(st: &AppState, auto_offered: bool) -> Vec<Row> {
    let active = active_native_tab(st).map(|(_, auto, network)| (auto, network));
    let mut rows = auto_mode_rows_for(
        claude_switch_agent::sandbox::cached_availability(),
        st.native_page.auto_check.is_some(),
        active,
    );
    rows.extend(auto_writable_rows_for(
        &st.config.native_agent.auto_writable,
        auto_offered,
        &st.native_page.unused_folders,
    ));
    if auto_offered {
        rows.extend(cache_rows(&st.native_page.caches, &st.config.native_agent.auto_writable));
    }
    if claude_switch_agent::sandbox::SITE_LIST {
        let page = &st.native_page;
        rows.extend(extra_site_rows(&st.config.native_agent.auto_extra_sites, &page.typed_extra_sites, auto_offered));
    }
    rows
}

fn extra_site_rows(sites: &[String], typed: &str, offered: bool) -> Vec<Row> {
    if !offered && sites.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![Row::header("Extra sites that sandboxed commands may reach")];
    for (i, site) in sites.iter().enumerate().take(SHOWN_AUTO_EXTRA_SITES) {
        let label = claude_switch_agent::sandbox::allowlist::validate_site_entry(site)
            .unwrap_or_else(|_| "Invalid site (blocked)".into());
        rows.push(Row::action(AUTO_EXTRA_SITE_REMOVE + i as u32, label, "Remove"));
    }
    if offered {
        rows.push(Row::header("Local and private addresses stay blocked."));
        rows.push(
            Row::text(AUTO_EXTRA_SITE_INPUT, "Site", typed)
                .placeholder("registry.example.com")
                .help("Exact host only. Commands can send data there."),
        );
        rows.push(Row::action(AUTO_EXTRA_SITE_ADD, "Add to the site list", "Add site"));
    }
    rows
}

fn auto_writable_rows_for(folders: &[String], offered: bool, unused: &HashMap<String, String>) -> Vec<Row> {
    if !offered && folders.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![Row::header("Folders that commands may also write to in Sandbox")];
    if folders.is_empty() {
        rows.push(Row::header(
            "None yet — add build-cache folders (such as Cargo, npm, or pip caches) outside the project.",
        ));
    } else {
        for (i, folder) in folders.iter().enumerate().take(SHOWN_AUTO_WRITABLE) {
            let id = AUTO_WRITABLE_REMOVE + i as u32;
            if let Some(reason) = unused.get(folder) {
                rows.push(Row::action(id, format!("Unused · {folder}"), "Remove"));
                for sentence in reason.split_inclusive(". ") {
                    rows.push(Row::header(sentence.trim()));
                }
            } else {
                rows.push(Row::action(id, folder.clone(), "Remove"));
            }
        }
    }
    if offered {
        rows.push(
            Row::action(AUTO_WRITABLE_ADD, "Allow an extra folder in Sandbox", "Add folder…")
                .help("Never a drive root, a private folder, or a parent of one."),
        );
    }
    rows
}

/// Offers each build cache that is not allowed yet.
fn cache_rows(caches: &[claude_switch_agent::sandbox::caches::Cache], allowed: &[String]) -> Vec<Row> {
    let key = claude_switch_core::sessions::folder_key;
    let allowed: Vec<_> = allowed.iter().map(|f| key(std::path::Path::new(f))).collect();
    let mut rows = Vec::new();
    for (i, cache) in caches.iter().enumerate().take(SHOWN_CACHES) {
        if allowed.contains(&key(&cache.path)) {
            continue;
        }
        if rows.is_empty() {
            rows.push(Row::header(format!(
                "Build caches on this computer. {}",
                claude_switch_agent::sandbox::caches::SHARED
            )));
        }
        rows.push(Row::action(AUTO_WRITABLE_CACHE + i as u32, cache.name, "Allow").help(cache.path.to_string_lossy()));
    }
    rows
}

const SANDBOX_HELP: &str = if cfg!(windows) {
    "Commands can write only to the project, container temp, and allowed cache folders; project config (.git, .claude, \
     .mcp.json, .vscode, .cargo) stays read-only and listed credentials, browsers, SSH and Switch folders are blocked. \
     Existing hard links in the project or extra writable folders pointing outside are not blocked."
} else {
    "Commands can read almost all local files (including browser profiles, SSH files, and Switch settings) and write in \
     the project and shared temporary folders; project config (.git, .claude, .mcp.json, .vscode, .cargo) stays \
     read-only."
};

const NETWORK_HELP: &str = if claude_switch_agent::sandbox::SITE_LIST {
    "Off: commands reach only known package registries, Git hosts and your extra sites. On: the whole network and \
     localhost, and web tools run unasked."
} else {
    "Off: commands have no network; on Linux there is no list of known sites. On: the whole network and localhost, and \
     web tools run unasked."
};

fn auto_mode_rows_for(
    availability: claude_switch_agent::sandbox::Availability,
    checking: bool,
    active_native: Option<(bool, bool)>,
) -> Vec<Row> {
    use claude_switch_agent::sandbox::Availability;
    let mut rows = vec![Row::header("Sandbox")];
    if checking {
        rows.push(Row::header("Checking Sandbox availability…"));
        return rows;
    }
    match availability {
        Availability::Unavailable(reason) => {
            let reason = reason.replace("Auto mode", "Sandbox").replace("auto mode", "Sandbox");
            if claude_switch_agent::sandbox::is_retryable_availability_error(&reason) {
                rows.push(Row::action(AUTO_TAB, reason, "Retry"));
            } else {
                rows.push(Row::header(reason));
            }
        }
        Availability::Unchecked => match active_native {
            Some((auto, _)) => {
                let help = format!(
                    "Off by default and off after restore. Switching it on runs a one-time sandbox check. {SANDBOX_HELP}"
                );
                rows.push(Row::toggle(AUTO_TAB, "Sandbox for this tab", auto).help(help));
            }
            None => {
                rows.push(Row::action(AUTO_TAB, "Off by default per tab; switch on in a tab’s ⋯ menu", "Check"));
            }
        },
        Availability::Ready => match active_native {
            Some((auto, network)) => {
                let help = format!(
                    "Runs commands in a sandbox without asking. Off by default and off after restore. {SANDBOX_HELP}"
                );
                rows.push(Row::toggle(AUTO_TAB, "Sandbox for this tab", auto).help(help));
                if auto {
                    rows.push(
                        Row::toggle(AUTO_NETWORK_TAB, "Allow network access in Sandbox", network).help(NETWORK_HELP),
                    );
                }
            }
            None => {
                rows.push(Row::header("Available: off by default, switch it on per tab in the tab’s ⋯ menu"));
            }
        },
    }
    rows
}

/// The saved rules, newest last, each with Remove.
fn rule_location(r: &claude_switch_core::config::NativeRule) -> String {
    let place = match &r.folder {
        Some(f) => format!("In {f}"),
        None => "In every folder".to_owned(),
    };
    if r.disabled {
        format!("{place} · Switched off (uncertain rule — review or remove)")
    } else if r.folder.is_some() && r.folder_id.is_none() {
        format!("{place} · Needs one-time confirmation to bind folder identity")
    } else {
        place
    }
}

fn rule_rows(st: &AppState, auto_offered: bool) -> Vec<Row> {
    let rules = &st.config.native_agent.rules;
    let mut rows = vec![Row::header(format!("Always allowed ({})", rules.len()))];
    if rules.is_empty() {
        rows.push(Row::header("None yet: Always on a question saves one here"));
    } else {
        for (i, r) in rules.iter().enumerate().take(SHOWN_RULES) {
            let base_what = match r.kind {
                NativeRuleKind::Command => {
                    if r.match_kind == claude_switch_core::config::NativeCommandMatch::Exact {
                        format!("Exact command: {}", r.pattern)
                    } else {
                        format!("Command rule: {}", r.pattern)
                    }
                }
                NativeRuleKind::McpTool => format!("MCP tool {}", r.pattern),
                NativeRuleKind::McpServer => format!("Every tool from {}", r.pattern),
                NativeRuleKind::Shell => "All shell commands".into(),
                NativeRuleKind::AllTools => "All tools".into(),
                NativeRuleKind::Path => format!("Edits of {}", r.pattern),
                NativeRuleKind::WebDomain => format!("Fetch from {}", r.pattern),
                NativeRuleKind::WebSearch => "Web search".into(),
                NativeRuleKind::WebResearch => "Web research".into(),
                NativeRuleKind::WriteFolder => format!("Edits in {}", r.pattern),
            };
            let what = if r.disabled { format!("{base_what} (disabled)") } else { base_what };
            rows.push(Row::action(RULE + i as u32, what, "Remove"));
        }
        if rules.len() > SHOWN_RULES {
            rows.push(Row::header(format!("{} more not shown", rules.len() - SHOWN_RULES)));
        }
    }
    rows.extend(outside_rule_rows_for(&st.config.native_agent.outside_sandbox_rules, auto_offered));
    rows
}

/// Separate saved rules allowing specific non-shell prefixes outside auto mode's sandbox (C2).
fn outside_rule_rows_for(outside: &[claude_switch_core::config::NativeOutsideRule], offered: bool) -> Vec<Row> {
    if !offered && outside.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![Row::header("Always run outside the sandbox")];
    if outside.is_empty() {
        rows.push(Row::header(
            "None yet — created only by clicking Always on a sandbox refusal card (never for shells or interpreters).",
        ));
        return rows;
    }
    for (i, r) in outside.iter().enumerate().take(SHOWN_OUTSIDE_RULES) {
        // `git push` gets no prefix any more: a rule saved by an earlier version does nothing.
        let used = claude_switch_agent::rules::Rules::default().add_outside_command(&r.pattern);
        let what = if used {
            format!("Commands starting with {} (outside sandbox)", r.pattern)
        } else {
            format!("Commands starting with {} (no longer used)", r.pattern)
        };
        rows.push(Row::action(OUTSIDE_RULE + i as u32, what, "Remove"));
    }
    if outside.len() > SHOWN_OUTSIDE_RULES {
        rows.push(Row::header(format!("{} more not shown", outside.len() - SHOWN_OUTSIDE_RULES)));
    }
    rows
}

/// Reads which endpoints have a saved key when opening the page.
pub(super) fn load(st: &mut AppState) {
    sync_endpoint_rows(st);
    key_jobs::load(st);
    st.native_page.confirm_clear = false;
    st.native_page.review_job =
        st.native_private_folders().into_iter().next().and_then(|folder| {
            Job::start(st.wake_fn(), move |_, _| crate::native_chat::review_log::refresh(&folder)).ok()
        });
    st.native_page.caches.clear();
    st.native_page.unused_folders.clear();
    scan_folders(st);
}

impl AppState {
    /// Replace an in-flight scan so removing and then re-adding a repaired path cannot
    /// resurrect an old warning.
    pub(crate) fn writable_folders_changed(&mut self) {
        self.native_page.unused_folders.retain(|folder, _| self.config.native_agent.auto_writable.contains(folder));
        if self.native_page.cache_job.is_some()
            || matches!(&self.dialog, Some(Dialog::Settings(settings)) if layout::is_native(settings.category()))
        {
            scan_folders(self);
        }
    }
}

fn scan_folders(st: &mut AppState) {
    let folders = st.config.native_agent.auto_writable.clone();
    let offered = auto_mode_offered();
    st.native_page.cache_job = match st.source {
        crate::source::Source::Real(_) if offered || !folders.is_empty() => Job::start(st.wake_fn(), move |_, _| {
            let mut scan = CacheScan::default();
            for folder in folders {
                if let Err(why) = crate::native_chat::check_saved_folder(std::path::Path::new(&folder)) {
                    let reason = match why.strip_prefix(&format!("\"{folder}\" ")) {
                        Some(detail) => format!("This folder {detail}"),
                        None => why,
                    };
                    scan.unused.insert(folder, reason);
                }
            }
            if offered {
                scan.caches = claude_switch_agent::sandbox::caches::build_caches();
            }
            scan
        })
        .ok(),
        _ => None,
    };
}

/// A change or a press on the page. After one that changed the endpoints, the open native tabs'
/// points are judged again at once: a tab whose wait grew short is compacted now, and the window's
/// next timer takes the new deadline.
pub(super) fn apply(st: &mut AppState, id: u32, value: Option<Value>) {
    let Some((id, value)) = layout::route(st, id, value) else { return };
    let endpoints = st.config.native_agent.endpoints.clone();
    match (id, value) {
        (NEW_NAME..native_providers::ADD_ROWS_END, _) if st.native_page.credentials.adds() => return,
        (NEW_NAME, Some(Value::Text(t))) => {
            st.native_page.new_name = t;
            return;
        }
        (NEW_FORMAT, Some(Value::Choice(c))) => st.native_page.new_format = c.min(FORMATS.len() - 1),
        (NEW_URL, Some(Value::Text(t))) => {
            st.native_page.new_url = t;
            return;
        }
        (ADD, None) if native_providers::adding(st) => native_providers::add(st),
        (ADD, None) => add(st),
        (ADD_CHATGPT, None) => add_chatgpt(st),
        (CLEAR_REVIEWS, None) => {
            if st.native_page.confirm_clear {
                st.native_page.confirm_clear = false;
                if let Some(folder) = st.native_private_folders().into_iter().next() {
                    st.native_page.review_job =
                        Job::start(st.wake_fn(), move |_, _| crate::native_chat::review_log::clear(&folder)).ok();
                }
            } else {
                st.native_page.confirm_clear = true;
            }
        }
        (CARD_REVIEWER, Some(Value::Choice(c))) => {
            if st.config_damaged && c != 0 {
                st.sync_card_reviewers();
                return;
            }
            let models = card_reviewers(st);
            // Off stands first in every list, so it is taken whatever has changed since.
            if c != 0 && super::choices_changed(st, CARD_REVIEWER, &card_choices(st, &models).0) {
                refresh(st);
                return;
            }
            st.config.native_agent.card_reviewer = if c == 0 {
                None
            } else {
                let Some(ModelInfo { provider: name, id: model, .. }) = models.get(c - 1).cloned() else { return };
                let Some(endpoint) = st.config.native_agent.endpoints.iter().find(|e| e.name == name) else { return };
                Some((name, endpoint.identity_fingerprint(), model))
            };
            st.sync_card_reviewers();
            save(st);
        }
        (SUBAGENT_LIMIT, Some(Value::Choice(c))) if c < NativeAgent::MAX_SUBAGENTS => {
            st.config.native_agent.subagent_limit = Some(c + 1);
            save(st);
        }
        (GOAL_REVIEWER, Some(Value::Choice(c))) => {
            let models = goal_reviewers(st);
            if super::choices_changed(st, GOAL_REVIEWER, &reviewer_choices(st, &models)) {
                refresh(st);
                return;
            }
            st.config.native_agent.goal_reviewer = if c == 0 {
                None
            } else {
                let Some(model) = models.get(c - 1) else { return };
                Some((model.provider.clone(), model.id.clone()))
            };
            save(st);
        }
        (AUTO_TAB, Some(Value::Bool(_))) => {
            if let Some((id, on, _)) = active_native_tab(st) {
                st.set_native_mode(id, if on { NativeMode::Ask } else { NativeMode::Sandbox });
            }
        }
        (AUTO_TAB, None) => {
            let _ = claude_switch_agent::sandbox::clear_retryable_availability();
            let active_tab = active_native_tab(st).map(|(id, _, _)| id);
            st.start_native_auto_check(active_tab);
        }
        (AUTO_NETWORK_TAB, Some(Value::Bool(_))) => {
            if let Some((id, _, _)) = active_native_tab(st) {
                st.toggle_native_network(id);
            }
        }
        (AUTO_WRITABLE_ADD, None) => {
            if !st.source.is_demo() {
                let proxy = st.proxy.clone();
                mdshared_ui::platform::pick_folder_async(None, move |folder| {
                    if let Some(folder) = folder
                        && let Some(proxy) = proxy
                        && let Ok(proxy) = proxy.lock()
                    {
                        proxy.send(crate::state::Msg::AutoWritableFolderPicked(folder));
                    }
                });
            }
            return;
        }
        (id, None) if (AUTO_WRITABLE_REMOVE..AUTO_WRITABLE_REMOVE + SHOWN_AUTO_WRITABLE as u32).contains(&id) => {
            st.remove_auto_writable_folder((id - AUTO_WRITABLE_REMOVE) as usize);
            refresh(st);
            return;
        }
        (AUTO_EXTRA_SITE_INPUT, Some(Value::Text(t))) => {
            st.native_page.typed_extra_sites = t;
            return;
        }
        (AUTO_EXTRA_SITE_ADD, None) => {
            let typed = st.native_page.typed_extra_sites.clone();
            if st.add_auto_extra_sites(&typed) {
                st.native_page.typed_extra_sites.clear();
                refresh(st);
            }
            return;
        }
        (id, None)
            if (AUTO_EXTRA_SITE_REMOVE..AUTO_EXTRA_SITE_REMOVE + SHOWN_AUTO_EXTRA_SITES as u32).contains(&id) =>
        {
            st.remove_auto_extra_site((id - AUTO_EXTRA_SITE_REMOVE) as usize);
            refresh(st);
            return;
        }
        (id, None) if (AUTO_WRITABLE_CACHE..AUTO_WRITABLE_CACHE + SHOWN_CACHES as u32).contains(&id) => {
            if let Some(cache) = st.native_page.caches.get((id - AUTO_WRITABLE_CACHE) as usize).cloned() {
                st.keep_build_cache(&cache.path);
                refresh(st);
            }
            return;
        }
        (id, value) if (native_providers::PICK..native_providers::ADD_ROWS_END).contains(&id) => {
            if !native_providers::new_change(st, id, value) {
                return;
            }
        }
        (id, value) if native_instructions::owns(id) => {
            if !native_instructions::apply(st, id, value) {
                return;
            }
        }
        (id, value) if (SEARCH_FIRST..=ADD_SEARCH).contains(&id) => {
            if !search_change(st, id, value) {
                return;
            }
        }
        (id, value)
            if (MCP_FIRST..=BROWSER).contains(&id) || (ALLOWED..ALLOWED + SHOWN_ALLOWED as u32).contains(&id) =>
        {
            if !mcp_change(st, id, value) {
                return;
            }
        }
        (id, None) if (RULE..RULE + SHOWN_RULES as u32).contains(&id) => {
            let i = (id - RULE) as usize;
            if i >= st.config.native_agent.rules.len() {
                return;
            }
            st.config.native_agent.rules.remove(i);
            save(st);
            st.sync_native_rules(RulesFrom::Settings);
        }
        (id, None) if (OUTSIDE_RULE..OUTSIDE_RULE + SHOWN_OUTSIDE_RULES as u32).contains(&id) => {
            let i = (id - OUTSIDE_RULE) as usize;
            if i >= st.config.native_agent.outside_sandbox_rules.len() {
                return;
            }
            st.config.native_agent.outside_sandbox_rules.remove(i);
            save(st);
            st.sync_native_rules(RulesFrom::Settings);
        }
        (id, value) => {
            let Some((slot, part)) = part(id) else { return };
            let Some(i) = st
                .config
                .native_agent
                .endpoints
                .iter()
                .position(|e| st.native_page.endpoint_slots.get(&e.name) == Some(&slot))
            else {
                return;
            };
            if !endpoint_change(st, i, part, value) {
                st.native_endpoints_changed(&endpoints);
                return;
            }
        }
    }
    st.native_endpoints_changed(&endpoints);
    layout::after_action(st, id, &endpoints);
    refresh(st);
}

pub(super) fn reset_changed_windows(st: &mut AppState, i: usize, old: &str) {
    let endpoint = &mut st.config.native_agent.endpoints[i];
    if endpoint.window_identity() != old {
        for model in &mut endpoint.models {
            model.window = Default::default();
            model.image_input = None;
            model.gateway_provider = None;
        }
        let slot = st.native_page.endpoint_slots[&endpoint.name];
        st.native_page.window_edits.retain(|(index, _), _| *index != slot);
        st.config.native_agent.prune_learned_windows();
    }
}

/// One endpoint's change. False when the page needs no rebuild (typing).
fn endpoint_change(st: &mut AppState, i: usize, part: u32, value: Option<Value>) -> bool {
    if let Some(rebuild) = native_providers::change(st, i, part, &value) {
        return rebuild;
    }
    let name = st.config.native_agent.endpoints[i].name.clone();
    let secret = st.config.native_agent.endpoints[i].secret();
    match (part, value) {
        (FORMAT, Some(Value::Choice(c))) => {
            let old = st.config.native_agent.endpoints[i].window_identity();
            st.config.native_agent.endpoints[i].format = format_of(c);
            reset_changed_windows(st, i, &old);
            st.bump_native_endpoint_generation(&name);
            save(st);
        }
        (URL, Some(Value::Text(t))) => {
            // Saved as typed when it is not empty; the page is not rebuilt, so the caret stays.
            let t = t.trim();
            if !t.is_empty() && !st.native_page.origin_binding_failed {
                let origin = claude_switch_agent::providers::origin;
                let changed = origin(t) != origin(&st.config.native_agent.endpoints[i].base_url);
                let old = st.config.native_agent.endpoints[i].window_identity();
                st.config.native_agent.endpoints[i].base_url = t.to_owned();
                reset_changed_windows(st, i, &old);
                if changed {
                    if st.config.native_agent.endpoints[i].key_env.is_some() {
                        st.config.native_agent.endpoints[i].env_origin_unverified = true;
                    }
                    forget_key_draft(st, i);
                }
                st.bump_native_endpoint_generation(&name);
                save(st);
            }
            return false;
        }
        (KEY, Some(Value::Text(t))) => {
            st.native_page.typed_keys.insert(secret, t);
            return false;
        }
        (KEY_ENV, Some(Value::Text(t))) => {
            let t = t.trim();
            let var = (!t.is_empty()).then(|| t.to_owned());
            if var.as_deref().is_none_or(valid_env) {
                let e = &mut st.config.native_agent.endpoints[i];
                // Another variable is another key: this address has not been given it by hand yet.
                if var != e.key_env {
                    e.env_origin_unverified = var.is_some();
                }
                e.key_env = var;
                st.bump_native_endpoint_generation(&name);
                save(st);
            }
            return false;
        }
        // As the row's choices were made: the default, a listed wait, or the endpoint's own as it is.
        (COLD, Some(Value::Choice(c))) => {
            let Some(&minutes) = cold_values(&st.config.native_agent.endpoints[i]).get(c) else { return false };
            st.config.native_agent.endpoints[i].cold_minutes = minutes;
            save(st);
        }
        (SAVE_KEY, None) => save_key(st, &secret),
        (REMOVE_KEY, None) => {
            remove_key(st, &secret);
        }
        (CANCEL_LOGIN, None) if st.native_page.signing_in.as_ref() == Some(&name) => {
            if let Some((_, PageJob::Page(job))) = &st.native_page.job {
                job.cancel();
            }
        }
        (SIGN_IN | SIGN_OUT | ANOTHER | REMOVE, None)
            if st.native_page.signing_in.as_ref() == Some(&name)
                || st.native_page.revoking.iter().any(|(n, _)| n == &name) =>
        {
            if part == REMOVE {
                st.toast("Wait for the account change to finish, then try Remove again.".into(), Instant::now());
            }
            return false;
        }
        (SIGN_IN, None) => sign_in(st, i, false),
        (ANOTHER, None) => sign_in(st, i, true),
        (SIGN_OUT, None) => {
            sign_out(st, &name);
        }
        (USAGE, None) => {
            open_page(st, claude_switch_agent::chatgpt::USAGE_PAGE);
            return false;
        }
        (READ_MODELS, None) => start(st, i, true),
        (TEST, None) => start(st, i, false),
        (REMOVE, None) => {
            if st.config_damaged {
                st.endpoint_removal_failed("Repair the settings file first, then try again.".into());
                return false;
            }
            let chatgpt = st.config.native_agent.endpoints[i].chatgpt;
            if chatgpt && !sign_out(st, &name) {
                return false;
            }
            st.native_page.pending_endpoint_keys.push((secret, !chatgpt));
            st.config.native_agent.endpoints.remove(i);
            st.config.native_agent.prune_learned_windows();
            st.bump_native_endpoint_generation(&name);
            st.native_page.notes.remove(&name);
            st.native_page.model_notes.remove(&name);
            st.native_page.typed_models.remove(&name);
            save(st);
        }
        (p, None) if (RESET_LEARNED..RESET_LEARNED + 64).contains(&p) => {
            let k = (p - RESET_LEARNED) as usize;
            let endpoint = st.config.native_agent.endpoints[i].clone();
            if let Some(m) = endpoint.models.get(k) {
                let model_id = m.id.clone();
                if st.config.native_agent.clear_learned_window(&endpoint, &model_id) {
                    save(st);
                }
                let restored = st.effective_window_for(&endpoint, &model_id);
                st.sync_native_model_window(&endpoint, &model_id, restored);
            }
        }
        (p, Some(Value::Text(t))) if (MODEL..MODEL + 64).contains(&p) => {
            let k = (p - MODEL) as usize;
            if let Some(m) = st.config.native_agent.endpoints[i].models.get(k) {
                let key = (st.native_page.endpoint_slots[&name], m.id.clone());
                if let Some(window) = parse_window(&t) {
                    st.native_page.window_edits.insert(key, (Instant::now() + Duration::from_millis(500), window));
                } else {
                    st.native_page.window_edits.remove(&key);
                }
            }
            return false;
        }
        _ => return false,
    }
    true
}

pub(super) fn forget_key_draft(st: &mut AppState, i: usize) {
    let e = &st.config.native_agent.endpoints[i];
    if st.native_page.typed_keys.remove(&e.secret()).is_some()
        && let Some(&slot) = st.native_page.endpoint_slots.get(&e.name)
        && let Some(Dialog::Settings(settings)) = &mut st.dialog
    {
        settings.form.set_value(id(slot, KEY), Value::Text(String::new()));
    }
}

pub(super) fn open_page(st: &mut AppState, url: &str) {
    if let Err(e) = crate::shell_open::open_url("Could not open the link", url) {
        st.error("The page did not open", e.to_string());
    }
}

/// Credential Manager keeps one entry for names that differ only by case: their keys would
/// overwrite each other. The same on every system, since the settings may move to another.
pub(super) fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Why a new endpoint cannot be called `name`, if it cannot.
pub(super) fn name_problem(st: &AppState, name: &str) -> Option<&'static str> {
    let endpoints = &st.config.native_agent.endpoints;
    if name.is_empty() {
        Some("Give it a name.")
    } else if endpoints.iter().any(|e| same_name(&e.name, name)) {
        Some("An endpoint has that name already.")
    } else if endpoints.len() >= SHOWN_ENDPOINTS {
        Some("Sixteen endpoints is the most.")
    } else if name.chars().any(char::is_control) || name.len() > 64 {
        Some("The name is too long or has a control character.")
    } else if ["provider/", "search/", "chatgpt/"].iter().any(|kept| name.to_lowercase().starts_with(kept)) {
        // The store has the keys of those under such names.
        Some("The name cannot begin with provider/, search/ or chatgpt/.")
    } else {
        None
    }
}

impl AppState {
    pub(crate) fn native_window_edit_deadline(&self) -> Option<Instant> {
        self.native_page.window_edits.values().map(|(at, _)| *at).min()
    }

    pub(crate) fn apply_native_window_edits(&mut self, now: Instant) {
        let mut changed = false;
        let mut updated = Vec::new();
        for ((slot, model), (_, window)) in self.native_page.window_edits.extract_if(|_, (at, _)| *at <= now) {
            let Some(endpoint) = self
                .config
                .native_agent
                .endpoints
                .iter_mut()
                .find(|e| self.native_page.endpoint_slots.get(&e.name) == Some(&slot))
            else {
                continue;
            };
            if let Some(index) = endpoint.models.iter().position(|m| m.id == model) {
                let before = endpoint.clone();
                let m = &mut endpoint.models[index];
                m.window.edit(window);
                changed |= m.window != before.models[index].window;
                if window.is_none() && !self.native_page.window_reads.iter().any(|e| e.fits(endpoint)) {
                    self.native_page.window_reads.push(endpoint.clone());
                }
                updated.push((before, model));
            }
        }
        for (before, model) in updated {
            let Some(endpoint) = self.config.native_agent.endpoints.iter().find(|e| e.name == before.name).cloned()
            else {
                continue;
            };
            if endpoint.models.iter().any(|m| m.id == model && m.window.typed.is_some()) {
                changed |= self.config.native_agent.clear_learned_window(&endpoint, &model);
            }
            let window = self.effective_window_for(&endpoint, &model);
            self.sync_changed_native_windows(&before, &endpoint);
            // A same-size edit still invalidates a pending refusal.
            if self.effective_window_for(&before, &model) == window {
                self.sync_native_model_window(&endpoint, &model, window);
            }
        }
        if changed {
            save(self);
        }
        self.read_reset_windows();
    }

    // Share the Settings worker with Read models. A second endpoint or
    // an edit during a read waits until the previous result was handled.
    fn read_reset_windows(&mut self) {
        while self.native_page.job.is_none() && !self.native_page.window_reads.is_empty() {
            let next = self.native_page.window_reads.remove(0);
            if let Some(i) = self
                .config
                .native_agent
                .endpoints
                .iter()
                .position(|e| e.fits(&next) && crate::native_chat_tab::model_refresh::refreshable(e))
            {
                start(self, i, true);
                self.native_page.reading_reset_window = self.native_page.job.is_some();
                refresh(self);
            }
        }
    }

    pub(crate) fn flush_native_window_edits(&mut self) {
        if let Some(latest) = self.native_page.window_edits.values().map(|(at, _)| *at).max() {
            self.apply_native_window_edits(latest);
        }
    }
}

pub(super) fn save(st: &mut AppState) {
    if !st.config_damaged {
        st.save_config();
    }
}

fn add(st: &mut AppState) {
    let name = st.native_page.new_name.trim().to_owned();
    let url = st.native_page.new_url.trim().to_owned();
    let why = if name.is_empty() || url.is_empty() {
        Some("Give it a name and an address.")
    } else {
        name_problem(st, &name)
    };
    if let Some(why) = why {
        st.error("The endpoint was not added", why.to_owned());
        return;
    }
    st.config.native_agent.add_endpoint(Endpoint {
        name: name.clone(),
        format: format_of(st.native_page.new_format),
        base_url: url,
        key_env: None,
        env_origin_unverified: false,
        chatgpt: false,
        models: Vec::new(),
        cold_minutes: None,
        speed_tiers: Default::default(),
        provider: None,
    });
    st.bump_native_endpoint_generation(&name);
    st.native_page.new_name.clear();
    st.native_page.new_url.clear();
    st.native_page.saved.insert(name, false);
    save(st);
}

pub(super) fn save_key(st: &mut AppState, name: &str) {
    key_jobs::save(st, name, None);
}

pub(super) fn remove_key(st: &mut AppState, name: &str) -> bool {
    key_jobs::remove(st, name, None)
}

/// Count every owner because older configurations may have names differing only by case.
fn key_users(agent: &claude_switch_core::config::NativeAgent, name: &str) -> usize {
    let endpoints = agent.endpoints.iter().filter(|e| !e.chatgpt).map(Endpoint::secret);
    let search = agent.search.iter().filter(|p| p.kind != SearchKind::SearXng);
    endpoints
        .chain(search.map(|p| claude_switch_core::config::search_secret(&p.name)))
        .filter(|other| claude_switch_core::secret::same_entry(other, name))
        .count()
}

/// Reads the models (`models`) or tests the endpoint on a worker thread.
pub(super) fn start(st: &mut AppState, i: usize, models: bool) {
    if st.native_page.job.is_some() {
        st.toast("Wait for the read or test that is running.".into(), std::time::Instant::now());
        return;
    }
    let e = st.config.native_agent.endpoints[i].clone();
    if st.native_page.credentials.changing(&e.secret()) {
        st.toast("Wait for the key change to finish.".into(), std::time::Instant::now());
        return;
    }
    let model = match e.models.first() {
        Some(m) => m.id.clone(),
        None if models => String::new(),
        None => {
            st.native_page.notes.insert(e.name.clone(), "Test: read the models first".into());
            return;
        }
    };
    sync_endpoint_rows(st);
    let generation = st.native_model_refresh.generation_of(&e);
    let snapshot = (e.clone(), st.native_page.endpoint_slots[&e.name], generation);
    let source = st.source.clone();
    let name = e.name.clone();
    // Reuse an identical in-flight background model read instead of firing a second one.
    // Settings "Test" leaves any in-flight background model refresh untouched.
    let job = if models {
        match st.take_matching_native_model_refresh(&e) {
            Some(reused) => Ok(PageJob::Models(reused)),
            None => Job::start(st.wake_fn(), move |_, _| {
                Done::Models(crate::native_chat_tab::model_refresh::read_endpoint_models_checked(&source, &e))
            })
            .map(PageJob::Page),
        }
    } else {
        Job::start(st.wake_fn(), move |_, _| {
            // At "Default", as a new tab sends it: an endpoint that refuses that request shows here.
            Done::Test(
                crate::native_chat_tab::config_for(&source, &e, &model, None)
                    .and_then(|config| claude_switch_agent::probe::test(&config)),
            )
        })
        .map(PageJob::Page)
    };
    match job {
        Ok(job) => {
            if models {
                st.native_page.model_notes.remove(&name);
            } else {
                st.native_page.notes.remove(&name);
            }
            st.native_page.job = Some((name, job));
            st.native_page.model_job_endpoint = Some(snapshot);
        }
        Err(e) => st.error("The endpoint was not asked", e.to_string()),
    }
}

/// Shows what a read or test found. True when one ended.
pub(crate) fn take_job(st: &mut AppState) -> bool {
    let mut revoked = false;
    while let Some(i) = st.native_page.revoking.iter().position(|(_, job)| !job.running()) {
        let (name, job) = st.native_page.revoking.swap_remove(i);
        match job.take() {
            Some(Ok(confirmed)) => {
                st.native_page.signed_in.remove(&name);
                st.native_page.model_notes.remove(&name);
                st.sync_open_native_models();
                if !confirmed {
                    unconfirmed(st);
                }
            }
            Some(Err(why)) => st.native_settings_error("Sign-out did not finish", why),
            None => st.native_settings_error("Sign-out did not finish", "Try signing out again.".into()),
        }
        refresh(st);
        super::refresh_search(st);
        revoked = true;
    }
    let reviews = st.native_page.review_job.as_ref().is_some_and(|job| !job.running());
    if reviews {
        st.native_page.review_job = None;
        refresh(st);
    }
    let caches = st.native_page.cache_job.as_ref().and_then(|job| job.finished());
    let loaded = caches.is_some();
    if let Some(caches) = caches {
        st.native_page.cache_job = None;
        let scan = caches.unwrap_or_default();
        st.native_page.caches = scan.caches;
        st.native_page.unused_folders = scan.unused;
        refresh(st);
    }
    let changed = reviews | loaded | revoked | key_jobs::take(st) | take_endpoint_job(st) | take_auto_check_job(st);
    st.read_reset_windows();
    changed
}

pub(crate) fn refresh_open(st: &mut AppState) {
    refresh(st);
}

#[cfg(test)]
pub(super) fn test_set_url(st: &mut AppState, i: usize, url: &str) {
    sync_endpoint_rows(st);
    let slot = st.native_page.endpoint_slots[&st.config.native_agent.endpoints[i].name];
    apply(st, id(slot, URL), Some(Value::Text(url.to_owned())));
}

#[cfg(test)]
pub(super) fn test_set_key_env(st: &mut AppState, i: usize, name: &str) {
    sync_endpoint_rows(st);
    let slot = st.native_page.endpoint_slots[&st.config.native_agent.endpoints[i].name];
    apply(st, id(slot, KEY_ENV), Some(Value::Text(name.to_owned())));
}

#[cfg(test)]
pub(super) fn test_set_typed_models(st: &mut AppState, i: usize, text: &str) {
    sync_endpoint_rows(st);
    let slot = st.native_page.endpoint_slots[&st.config.native_agent.endpoints[i].name];
    apply(st, id(slot, native_providers::TYPED), Some(Value::Text(text.to_owned())));
    apply(st, id(slot, native_providers::USE_TYPED), None);
}

fn take_auto_check_job(st: &mut AppState) -> bool {
    let Some(result) = st.native_page.auto_check.as_ref().and_then(|(_, job)| job.finished()) else {
        return false;
    };
    let (req, _) = st.native_page.auto_check.take().unwrap();
    // B7: apply result ONLY if the generation, tab, and tab's folder are still current.
    if req.generation != st.native_page.auto_check_generation {
        refresh(st);
        return true;
    }
    if let Some(id) = req.tab_id {
        let still_current = st.tabs.get(id).is_some_and(|t| t.native.is_some() && t.folder == req.folder);
        if !still_current {
            refresh(st);
            return true;
        }
    }
    match result {
        Some(Ok(())) => {
            if let Some(id) = req.tab_id {
                st.put_native_mode(id, NativeMode::Sandbox);
            }
        }
        Some(Err(AutoCheckError::Folder(why))) => {
            st.note("Sandbox cannot run in this folder", why);
        }
        Some(Err(AutoCheckError::Unavailable(why))) => {
            st.note("Sandbox is not available", why);
        }
        None => {
            st.note("Sandbox is not available", "The sandbox check did not finish.".into());
        }
    }
    refresh(st);
    true
}

fn take_endpoint_job(st: &mut AppState) -> bool {
    let Some(result) = st.native_page.job.as_ref().and_then(|(_, job)| job.finished()) else {
        return false;
    };
    let (name, job) = st.native_page.job.take().unwrap();
    let reset = std::mem::take(&mut st.native_page.reading_reset_window);
    let cancelled = matches!(job,PageJob::Page(ref job) if job.cancelled());
    st.native_page.signing_in = None;
    if let Some((mut endpoint, slot, started_gen)) = st.native_page.model_job_endpoint.take() {
        // A reset reads the whole list. Merge against today's overrides even
        // if the user edited another size while the request was in flight.
        if reset && let Some(current) = st.config.native_agent.endpoints.iter().find(|e| e.name == name) {
            for (old, now) in endpoint.models.iter_mut().zip(&current.models) {
                old.window = now.window;
            }
        }
        if !st.config.native_agent.endpoints.contains(&endpoint)
            || st.native_page.endpoint_slots.get(&name) != Some(&slot)
            || st.native_model_refresh.generation_of(&endpoint) != started_gen
        {
            refresh(st);
            return true;
        }
    }
    let endpoints = st.config.native_agent.endpoints.clone();
    let mut models = true;
    let note = match result {
        Some(Done::Models(Ok(read))) if reset && (read.fallback || read.models.is_empty()) => {
            "Models not updated".to_owned()
        }
        Some(Done::Models(Ok(read))) => {
            if let Some(index) = st.config.native_agent.endpoints.iter().position(|e| e.name == name) {
                let found = read.models.len();
                let fallback = read.fallback;
                super::merge_native_models(&mut st.config.native_agent, index, read);
                let e = &mut st.config.native_agent.endpoints[index];
                // The list came from the built-in catalogue when the address did not answer.
                e.env_origin_unverified &= fallback;
                let n = e.models.len();
                let updated = e.clone();
                if !fallback {
                    st.note_native_models_read(&updated, Instant::now());
                }
                save(st);
                if found > n {
                    format!("Read {n} of {found} models")
                } else {
                    format!("Read {n} model{}", if n == 1 { "" } else { "s" })
                }
            } else {
                return true;
            }
        }
        Some(Done::Models(Err(why))) => {
            st.warn(&format!("The models of {name} were not read"), why);
            "Models not read".to_owned()
        }
        Some(Done::Test(Ok(_))) => {
            models = false;
            if let Some(e) = st.config.native_agent.endpoints.iter_mut().find(|e| e.name == name)
                && e.env_origin_unverified
            {
                e.env_origin_unverified = false;
                save(st);
            }
            "Test: answered".to_owned()
        }
        Some(Done::Test(Err(why))) => {
            models = false;
            st.warn(&format!("{name} did not answer the test"), why);
            "Test failed".to_owned()
        }
        Some(Done::SignIn(Ok(stored))) => {
            if !stored.previous_ended {
                unconfirmed(st);
            }
            st.native_page.signed_in.insert(name.clone(), Ok(stored.email));
            super::refresh_search(st);
            st.bump_native_endpoint_generation(&name);
            st.sync_open_native_models();
            // Its models next, read with the new sign-in.
            if let Some(i) = st.config.native_agent.endpoints.iter().position(|e| e.name == name) {
                start(st, i, true);
            }
            refresh(st);
            return true;
        }
        Some(Done::SignIn(Err(why))) => {
            if !cancelled {
                st.warn("You were not signed in to ChatGPT", why);
            }
            refresh(st);
            return true;
        }
        None => "The read stopped before it ended.".to_owned(),
    };
    if models {
        st.native_page.model_notes.insert(name, note);
    } else {
        st.native_page.notes.insert(name, note);
    }
    // A read that changed the models (their context windows) is judged again too.
    st.native_endpoints_changed(&endpoints);
    refresh(st);
    true
}

/// A typed key, for the page's pictures.
#[cfg(test)]
pub(super) fn type_key_for_pictures(st: &mut AppState, endpoint: &str, key: &str) {
    st.native_page.typed_keys.insert(endpoint.to_owned(), key.to_owned());
}

fn refresh(st: &mut AppState) {
    sync_endpoint_rows(st);
    if let Some(Dialog::Settings(settings)) = &st.dialog
        && is_native(settings.category())
    {
        let category = settings.category();
        if layout::return_if_removed(st, category) {
            return;
        }
        let old_models = st.native_page.shown_models.take();
        let mut rows = layout::section(st, category);
        let models = st.native_page.shown_models.borrow().clone();
        if let Some(Dialog::Settings(settings)) = &mut st.dialog {
            let focused_model = settings
                .form
                .focused_text_id()
                .and_then(|fid| Some((part(fid)?.0, fid, old_models.get(&fid)?.as_str())));
            keep_window_text(
                (&mut rows, &models),
                (settings.form.rows(), &old_models),
                settings.form.focused_text_id(),
                &st.native_page.window_edits,
            );
            settings.form.set_rows(rows);
            if let Some((slot, old_fid, model)) = focused_model {
                match model_row(&models, slot, model) {
                    Some(new_fid) if new_fid != old_fid => {
                        settings.form.focus_row(new_fid);
                    }
                    None => {
                        // The edited model disappeared; move focus off the stale row index so
                        // keystrokes never overwrite a different model that shifted into it.
                        settings.form.focus_row(id(slot, READ_MODELS));
                    }
                    _ => {}
                }
            }
        }
        if let Some(Dialog::Settings(mut settings)) = st.dialog.take() {
            mark(st, category, &mut settings.form);
            st.dialog = Some(Dialog::Settings(settings));
        }
    }
}

fn parse_window(text: &str) -> Option<Option<u64>> {
    let text = text.trim().replace(['_', ',', '.', ' '], "");
    if text.is_empty() {
        return Some(None);
    }
    let (digits, scale) = if let Some(n) = text.strip_suffix(['k', 'K']) {
        (n, 1_000u64)
    } else if let Some(n) = text.strip_suffix(['m', 'M']) {
        (n, 1_000_000u64)
    } else {
        (text.as_str(), 1u64)
    };
    let window = digits.parse::<u64>().ok()?.checked_mul(scale)?;
    (1_000..=10_000_000).contains(&window).then_some(Some(window))
}

/// The row that holds the window of `model` of the endpoint at `slot`.
fn model_row(models: &ShownModels, slot: usize, model: &str) -> Option<u32> {
    models.iter().find(|(id, m)| *m == model && part(**id).is_some_and(|(s, _)| s == slot)).map(|(id, _)| *id)
}

/// Unfinished context-window text stays on its model, wherever that is in the new list and
/// whatever its row is called there.
fn keep_window_text(
    (rows, models): (&mut [Row], &ShownModels),
    (old, old_models): (&[Row], &ShownModels),
    focused: Option<u32>,
    edits: &WindowEdits,
) {
    for row in old {
        let Row::Text { id, value: typed, .. } = row else { continue };
        let (Some((slot, _)), Some(model)) = (part(*id), old_models.get(id)) else { continue };
        if focused != Some(*id)
            && parse_window(typed).is_some()
            && !edits.keys().any(|(edit_slot, edited)| *edit_slot == slot && edited == model)
        {
            continue;
        }
        let Some(new_id) = model_row(models, slot, model) else { continue };
        if let Some(Row::Text { value, .. }) = rows.iter_mut().find(|r| r.id() == Some(new_id)) {
            value.clone_from(typed);
        }
    }
}

pub(super) fn sync_endpoint_rows(st: &mut AppState) {
    let endpoints = &st.config.native_agent.endpoints;
    let page = &mut st.native_page;
    page.endpoint_slots.retain(|name, _| endpoints.iter().any(|e| e.name == *name));
    for e in endpoints {
        if !page.endpoint_slots.contains_key(&e.name) {
            page.endpoint_slots.insert(e.name.clone(), page.next_endpoint_slot);
            page.next_endpoint_slot += 1;
        }
    }
}

pub(super) fn refresh_after_save(st: &mut AppState, before: &[Endpoint]) {
    removal::finish_key_removals(st);
    if st.config.native_agent.endpoints == before {
        return;
    }
    for old in before {
        let same_gateway = st.config.native_agent.endpoints.iter().any(|e| {
            e.name == old.name && e.base_url == old.base_url && e.format == old.format && e.chatgpt == old.chatgpt
        });
        if !same_gateway {
            st.native_page.endpoint_slots.remove(&old.name);
            st.native_page.typed_keys.remove(&old.secret());
        }
    }
    if matches!(&st.dialog, Some(Dialog::Settings(settings)) if settings.category() == NATIVE_AGENT) {
        load(st);
    }
    refresh(st);
}

#[cfg(test)]
mod tests {
    #[test]
    fn sandbox_actions_are_routed_to_native_settings() {
        for action in [
            AUTO_WRITABLE_ADD,
            AUTO_WRITABLE_REMOVE,
            AUTO_WRITABLE_REMOVE + SHOWN_AUTO_WRITABLE as u32 - 1,
            OUTSIDE_RULE,
            OUTSIDE_RULE + SHOWN_OUTSIDE_RULES as u32 - 1,
        ] {
            assert!(owns(action), "missing sandbox action {action}");
        }
    }
    #[test]
    fn native_sections_group_every_control_and_route_actions() {
        let mut st = demo();
        st.config.native_agent.auto_writable.push("/test/cache".into());
        let ids = |rows: Vec<Row>| rows.iter().filter_map(Row::id).collect::<Vec<_>>();
        let models = ids(super::rows(&st));
        let permissions = ids(permissions(&st));
        let tools = ids(tools(&st));
        let instructions = ids(instructions(&st));
        assert!(models.contains(&GOAL_REVIEWER) && models.contains(&layout::NEW_PROVIDER));
        assert!(permissions.contains(&AUTO_WRITABLE_REMOVE));
        assert!(tools.contains(&IMPORT_MCP) && tools.contains(&layout::SERVER) && tools.contains(&layout::SEARCH));
        assert!(instructions.contains(&native_instructions::SOURCE));
        let mut seen = std::collections::HashSet::new();
        for row in [models, permissions, tools, instructions].into_iter().flatten() {
            assert!(owns(row) && seen.insert(row), "unrouted or repeated control {row}");
        }
        st.dialog = Some(super::super::settings_page(&mut st, Some(TOOLS)));
        apply(&mut st, layout::SERVER, None);
        assert!(ids(super::tools(&st)).contains(&ADD_MCP));
        apply(&mut st, NEW_MCP_NAME, Some(Value::Text("example".into())));
        apply(&mut st, NEW_MCP_COMMAND, Some(Value::Text("worker --key private-value".into())));
        apply(&mut st, ADD_MCP, None);
        assert!(ids(super::tools(&st)).contains(&mcp_id(0, MCP_ON)));
        assert!(index_rows(&st, TOOLS).iter().all(|(r, _)| !format!("{r:?}").contains("private-value")));
        apply(&mut st, mcp_id(0, MCP_ON), None);
        assert!(!st.config.native_agent.mcp[0].enabled);
        apply(&mut st, layout::SEARCH, None);
        assert!(ids(super::tools(&st)).contains(&ADD_SEARCH));
    }

    #[test]
    fn provider_navigation_preserves_drafts() {
        let mut st = demo();
        add_one(&mut st, "Test", "http://gw.invalid", 0);
        st.dialog = Some(super::super::settings_page(&mut st, Some(NATIVE_AGENT)));
        let open = id(0, layout::OPEN_PROVIDER);
        let has = |st: &AppState, row: u32| super::rows(st).iter().any(|r| r.id() == Some(row));
        assert!(has(&st, open) && !has(&st, id(0, KEY)));
        apply(&mut st, open, None);
        assert!(has(&st, id(0, KEY)));
        apply(&mut st, id(0, KEY), Some(Value::Text("test-key".into())));
        apply(&mut st, layout::BACK, None);
        assert!(has(&st, open) && !has(&st, id(0, KEY)));
        assert!(index_rows(&st, NATIVE_AGENT).iter().all(|(r, _)| !format!("{r:?}").contains("test-key")));
        apply(&mut st, open, None);
        assert!(super::rows(&st).iter().any(|r| matches!(r,Row::Text{value,secret:true,..} if value=="test-key")));
        st.config.native_agent.endpoints.clear();
        refresh(&mut st);
        assert!(has(&st, layout::NEW_PROVIDER) && !has(&st, id(0, KEY)));
        apply(&mut st, layout::NEW_PROVIDER, None);
        assert!(has(&st, native_providers::PICK));
    }
    use super::*;
    use crate::source::Source;
    use claude_switch_core::config::NativeModel;

    fn rows(st: &AppState) -> Vec<Row> {
        rows_with_auto_offered(st, auto_mode_offered())
    }

    fn demo() -> AppState {
        AppState::new(Source::Demo, None, Default::default())
    }

    #[test]
    fn an_old_model_read_is_discarded_after_the_address_changes() {
        let mut st = demo();
        add_one(&mut st, "Gateway", "http://old.invalid", 0);
        let snapshot = st.config.native_agent.endpoints[0].clone();
        let slot = st.native_page.endpoint_slots[&snapshot.name];
        let generation = st.native_model_refresh.generation_of(&snapshot);
        st.native_page.model_job_endpoint = Some((snapshot.clone(), slot, generation));
        let job = Job::start(st.wake_fn(), |_, _| {
            Done::Models(Ok(claude_switch_agent::probe::ModelRead {
                kept: Vec::new(),
                base_windows: Default::default(),
                speed_tiers: Default::default(),
                models: vec![claude_switch_agent::probe::Listed {
                    id: "old-model".into(),
                    window: Some(8192),
                    live_window: true,
                    efforts: Vec::new(),
                    image_input: None,
                    gateway_provider: None,
                    default_effort: None,
                }],
                fallback: false,
            }))
        })
        .unwrap();
        st.native_page.job = Some((snapshot.name, PageJob::Page(job)));
        st.config.native_agent.endpoints[0].base_url = "http://new.invalid".into();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !take_job(&mut st) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(st.config.native_agent.endpoints[0].models.is_empty());
    }

    #[test]
    fn a_refresh_keeps_the_unfinished_window_text_for_the_same_model() {
        let shown = |models: &[&str]| -> ShownModels {
            models.iter().enumerate().map(|(k, m)| (super::id(0, MODEL + k as u32), (*m).to_owned())).collect()
        };
        let text = |row: &Row| match row {
            Row::Text { value, .. } => value.clone(),
            _ => panic!("a text row"),
        };
        let id = id(0, MODEL);
        let model = shown(&["model"]);
        let old = vec![Row::text(id, "model", "8")];
        let mut fresh = vec![Row::text(id, "model", "128000")];
        // The key button can have focus by the time its job finishes.
        keep_window_text((&mut fresh, &model), (&old, &model), None, &WindowEdits::new());
        assert_eq!(text(&fresh[0]), "8");
        let mut replaced = vec![Row::text(id, "other", "4000")];
        keep_window_text((&mut replaced, &shown(&["other"])), (&old, &model), Some(id), &WindowEdits::new());
        assert_eq!(text(&replaced[0]), "4000");
        let old = vec![Row::text(id, "model", "8,192")];
        let edits = WindowEdits::from([((0, "model".into()), (Instant::now(), Some(8192)))]);
        keep_window_text((&mut fresh, &model), (&old, &model), None, &edits);
        assert_eq!(text(&fresh[0]), "8,192");
        // The row's label says more than the model, and something else after the read.
        let mut renamed = vec![Row::text(id, "Claude · model · images", "128000")];
        keep_window_text((&mut renamed, &model), (&old, &model), None, &edits);
        assert_eq!(text(&renamed[0]), "8,192");

        // Reordered models keep unfinished text on the same model, never on the old index.
        let id1 = super::id(0, MODEL + 1);
        let old = vec![Row::text(id, "alpha", "64000"), Row::text(id1, "beta", "32")];
        let mut reordered = vec![Row::text(id, "beta", "128000"), Row::text(id1, "alpha", "64000")];
        keep_window_text(
            (&mut reordered, &shown(&["beta", "alpha"])),
            (&old, &shown(&["alpha", "beta"])),
            Some(id1),
            &WindowEdits::new(),
        );
        assert_eq!((text(&reordered[0]), text(&reordered[1])), ("32".into(), "64000".into()));
    }

    #[test]
    fn manual_refresh_moves_focus_with_reordered_model_and_off_vanished_model() {
        let mut st = demo();
        add_one(&mut st, "Gateway", "http://gw.invalid", 0);
        st.config.native_agent.endpoints[0].models = vec![
            NativeModel {
                id: "alpha".into(),
                window: claude_switch_core::config::ModelWindow { reported: Some(64_000), ..Default::default() },
                ..NativeModel::default()
            },
            NativeModel {
                id: "beta".into(),
                window: claude_switch_core::config::ModelWindow { reported: Some(128_000), ..Default::default() },
                ..NativeModel::default()
            },
        ];
        crate::dialogs::open_native_settings(&mut st);
        apply(&mut st, id(0, layout::OPEN_PROVIDER), None);
        let slot = st.native_page.endpoint_slots["Gateway"];
        let id0 = id(slot, MODEL);
        let id1 = id(slot, MODEL + 1);
        let Some(Dialog::Settings(settings)) = &mut st.dialog else { panic!("settings open") };
        assert!(settings.form.focus_row(id1));
        assert_eq!(settings.form.focused_text_id(), Some(id1));

        // Reorder so beta moves from index 1 to index 0: focus follows beta.
        st.config.native_agent.endpoints[0].models.reverse();
        refresh(&mut st);
        let Some(Dialog::Settings(settings)) = &st.dialog else { panic!("settings open") };
        assert_eq!(settings.form.focused_text_id(), Some(id0), "focus followed beta to index 0");

        // Remove beta while gamma takes index 0: focus leaves the model row so typing cannot edit gamma.
        st.config.native_agent.endpoints[0].models = vec![NativeModel {
            id: "gamma".into(),
            window: claude_switch_core::config::ModelWindow { reported: Some(32_000), ..Default::default() },
            ..NativeModel::default()
        }];
        refresh(&mut st);
        let Some(Dialog::Settings(settings)) = &st.dialog else { panic!("settings open") };
        assert_ne!(settings.form.focused_text_id(), Some(id0), "focus moved off stale index when beta vanished");
    }

    fn add_one(st: &mut AppState, name: &str, url: &str, format: usize) {
        apply(st, NEW_NAME, Some(Value::Text(name.into())));
        apply(st, NEW_FORMAT, Some(Value::Choice(format)));
        apply(st, NEW_URL, Some(Value::Text(url.into())));
        apply(st, ADD, None);
    }

    #[test]
    fn an_endpoint_is_added_changed_and_removed() {
        let mut st = demo();
        add_one(&mut st, "", "http://gw", 0);
        assert!(st.config.native_agent.endpoints.is_empty() && st.info.is_some(), "a name is needed");
        st.info = None;
        add_one(&mut st, "Claude", " http://gw:8080 ", 1);
        let e = &st.config.native_agent.endpoints[0];
        assert_eq!(
            (e.name.as_str(), e.base_url.as_str(), e.format),
            ("Claude", "http://gw:8080", NativeFormat::Anthropic)
        );
        add_one(&mut st, "Claude", "http://other", 0);
        assert_eq!(st.config.native_agent.endpoints.len(), 1, "names are unique");
        st.info = None;
        apply(&mut st, id(0, URL), Some(Value::Text("http://gw:9090/v1".into())));
        apply(&mut st, id(0, URL), Some(Value::Text("   ".into())));
        assert_eq!(st.config.native_agent.endpoints[0].base_url, "http://gw:9090/v1", "an empty address is not saved");
        apply(&mut st, id(0, KEY_ENV), Some(Value::Text("GATEWAY_KEY".into())));
        apply(&mut st, id(0, KEY_ENV), Some(Value::Text("not a; name".into())));
        assert_eq!(st.config.native_agent.endpoints[0].key_env.as_deref(), Some("GATEWAY_KEY"));
        apply(&mut st, id(0, FORMAT), Some(Value::Choice(2)));
        assert_eq!(st.config.native_agent.endpoints[0].format, NativeFormat::Responses);
        apply(&mut st, id(0, FORMAT), Some(Value::Choice(0)));
        assert_eq!(st.config.native_agent.endpoints[0].format, NativeFormat::OpenAi);
        apply(&mut st, id(0, REMOVE), None);
        assert!(st.config.native_agent.endpoints.is_empty());
    }

    #[test]
    fn the_cold_wait_is_each_endpoints_own_and_an_unlisted_value_is_shown_as_itself() {
        let mut st = demo();
        add_one(&mut st, "Claude", "http://gw", 1);
        add_one(&mut st, "GPT", "http://gw", 0);
        let choices = |st: &AppState, i: usize| match rows(st).into_iter().find(|r| r.id() == Some(id(i, COLD))) {
            Some(Row::Choice { options, value, .. }) => (options, value),
            _ => panic!("endpoint {i} has no cold-wait row"),
        };
        // Unset: the first choice is the format's default, with its number of minutes.
        let (options, at) = choices(&st, 0);
        assert_eq!((options[0].as_str(), at), ("Default (55 minutes)", 0));
        assert!(options.contains(&"28 minutes".to_owned()) && options.contains(&"55 minutes".to_owned()));
        assert_eq!(choices(&st, 1).0[0], "Default (28 minutes)", "the OpenAI format's default");
        assert_eq!(options.len(), 1 + COLD_CHOICES.len());
        // A choice is that endpoint's own; the first choice is the default again.
        let five = options.iter().position(|o| o == "5 minutes").unwrap();
        apply(&mut st, id(0, COLD), Some(Value::Choice(five)));
        assert_eq!(st.config.native_agent.endpoints[0].cold_minutes, Some(5));
        assert_eq!(st.config.native_agent.endpoints[1].cold_minutes, None);
        assert_eq!(choices(&st, 0).1, five);
        apply(&mut st, id(0, COLD), Some(Value::Choice(0)));
        assert_eq!(st.config.native_agent.endpoints[0].cold_minutes, None);
        // A Responses endpoint with a key never lands an early compaction, so it has no row; the
        // wait saved for it stays, and is shown again when the format changes back.
        apply(&mut st, id(0, COLD), Some(Value::Choice(five)));
        apply(&mut st, id(0, FORMAT), Some(Value::Choice(2)));
        assert!(!rows(&st).iter().any(|r| r.id() == Some(id(0, COLD))), "no row for a Responses endpoint with a key");
        assert_eq!(st.config.native_agent.endpoints[0].cold_minutes, Some(5), "its saved wait stays");
        apply(&mut st, id(0, FORMAT), Some(Value::Choice(1)));
        let (options, at) = choices(&st, 0);
        assert_eq!((options[0].as_str(), at), ("Default (55 minutes)", five));
        // A saved value that is not among the choices is shown as itself, and the page leaves it be.
        st.config.native_agent.endpoints[1].cold_minutes = Some(37);
        let before = st.config.native_agent.clone();
        let (options, at) = choices(&st, 1);
        assert_eq!((options[at].as_str(), options.len()), ("37 minutes", 2 + COLD_CHOICES.len()));
        load(&mut st);
        assert_eq!(st.config.native_agent, before, "opening the page changes nothing");
        apply(&mut st, id(1, COLD), Some(Value::Choice(at)));
        assert_eq!(st.config.native_agent.endpoints[1].cold_minutes, Some(37), "chosen again: as it was");
        apply(&mut st, id(1, COLD), Some(Value::Choice(options.len() + 3)));
        assert_eq!(st.config.native_agent.endpoints[1].cold_minutes, Some(37), "no such choice: nothing");
    }

    /// A state on a real settings folder whose file holds one Anthropic endpoint on `model` and
    /// compacts in place, automatically, from 160K tokens; and a folder for its tabs.
    /// A native tab opens its session in the background: waits until those `tabs` have.
    fn opened(st: &mut AppState, tabs: &[u64]) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !tabs.iter().all(|id| st.native_ready(*id)) {
            assert!(std::time::Instant::now() < deadline, "the native tabs did not open");
            st.drain_opencode_chats(std::time::Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        st.drain_opencode_chats(std::time::Instant::now());
    }

    fn real_state(name: &str, model: &claude_switch_agent::fake::FakeModel) -> (AppState, std::path::PathBuf) {
        use claude_switch_core::compact::{AutoHandover, ContinueIn, HardPoint};
        let scratch = crate::testing::Scratch::created(&format!("cs-native-cold-{name}"));
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut file = claude_switch_core::config::load(&roots);
        file.native_agent.endpoints = vec![Endpoint {
            name: "Claude".into(),
            format: NativeFormat::Anthropic,
            base_url: model.url.clone(),
            key_env: None,
            env_origin_unverified: false,
            chatgpt: false,
            models: vec![NativeModel {
                id: "sonnet".into(),
                window: claude_switch_core::config::ModelWindow { typed: Some(200_000), ..Default::default() },
                efforts: Vec::new(),
                image_input: None,
                gateway_provider: None,
                default_effort: None,
            }],
            cold_minutes: None,
            speed_tiers: Default::default(),
            provider: None,
        }];
        claude_switch_core::config::save(&roots, &file).unwrap();
        claude_switch_core::config::update_compact(&roots, |p| {
            p.auto_point = HardPoint::Tokens(160_000);
            p.auto = AutoHandover::Automatic;
            p.set_continue_in(ContinueIn::SameSession);
            Ok(())
        })
        .unwrap();
        let dir = scratch.join("work");
        std::fs::create_dir_all(&dir).unwrap();
        std::mem::forget(scratch);
        let mut st = AppState::new(Source::Real(roots), None, Default::default());
        sync_endpoint_rows(&mut st);
        (st, dir)
    }

    #[test]
    fn the_permission_reviewer_log_can_be_deleted_after_confirmation() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, _) = real_state("review-delete", &model);
        let folder = st.native_private_folders().remove(0);
        crate::native_chat::review_log::record(&folder, "Write", Some(false), true);
        let path = folder.join("review-comparisons.json");
        assert!(owns(CLEAR_REVIEWS));
        apply(&mut st, CLEAR_REVIEWS, None);
        assert!(path.exists());
        apply(&mut st, CLEAR_REVIEWS, None);
        let deadline = Instant::now() + Duration::from_secs(10);
        while st.native_page.review_job.is_some() {
            assert!(Instant::now() < deadline);
            take_job(&mut st);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!path.exists());
    }

    fn merge_from_other_window(st: &mut AppState, other: &mut AppState) {
        other.save_config();
        other.drain_config();
        // Saving an unrelated edit picks up the other window's changes while Settings is open.
        st.config.show_hidden = !st.config.show_hidden;
        st.save_config();
        st.drain_config();
    }

    #[test]
    fn merged_rule_removal_revokes_an_open_tabs_permission() {
        use claude_switch_agent::command_safety::Shell;
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, dir) = real_state("merge-rule", &model);
        st.config.native_agent.rules.push(claude_switch_core::config::NativeRule {
            folder: None,
            folder_id: None,
            kind: NativeRuleKind::Command,
            pattern: "cargo build".into(),
            match_kind: Default::default(),
            fingerprint: None,
            disabled: false,
        });
        st.save_config();
        st.drain_config();
        let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
        opened(&mut st, &[tab]);
        st.set_native_mode(tab, NativeMode::Ask);
        st.drain_config();
        let rules = st.native_live_rules(tab).unwrap();
        let allowed =
            || rules.read().unwrap().allows(&dir, Shell::here(), "Bash", &serde_json::json!({"command":"cargo build"}));
        assert!(allowed());
        st.dialog = Some(super::super::settings_page(&mut st, Some(PERMISSIONS)));
        let mut other = AppState::new(st.source.clone(), None, Default::default());
        other.config.native_agent.rules.clear();
        merge_from_other_window(&mut st, &mut other);
        assert!(st.config.native_agent.rules.is_empty());
        assert!(!allowed(), "the tab still allows a removed rule");
    }

    #[test]
    fn merged_native_lists_redraw_the_open_settings_page() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        for (case, page) in [("server", TOOLS), ("search", TOOLS), ("site", PERMISSIONS), ("reviewer", PERMISSIONS)] {
            let (mut st, _) = real_state(case, &model);
            st.dialog = Some(super::super::settings_page(&mut st, Some(page)));
            let mut other = AppState::new(st.source.clone(), None, Default::default());
            let agent = &mut other.config.native_agent;
            match case {
                "server" => agent.mcp.push(NativeMcpServer {
                    name: "fixture".into(),
                    command: "never-launched".into(),
                    enabled: false,
                    ..Default::default()
                }),
                "search" => agent.search.push(SearchProvider {
                    name: "fixture".into(),
                    kind: SearchKind::SearXng,
                    base_url: "https://fixture.invalid".into(),
                    key_env: None,
                }),
                "site" => {
                    agent.auto_extra_sites.push("registry.example.com".into());
                    // No site controls on Linux. An empty form also lets us observe the redraw there.
                    if !claude_switch_agent::sandbox::SITE_LIST
                        && let Some(Dialog::Settings(s)) = &mut st.dialog
                    {
                        s.form.set_rows(Vec::new());
                    }
                }
                "reviewer" => {
                    agent.card_reviewer =
                        Some(("Claude".into(), agent.endpoints[0].identity_fingerprint(), "sonnet".into()))
                }
                _ => unreachable!(),
            }
            merge_from_other_window(&mut st, &mut other);
            let Some(Dialog::Settings(s)) = &st.dialog else { panic!() };
            let rows = s.form.rows();
            let changed = match case {
                "server" => rows.iter().any(|r| r.id() == Some(mcp_id(0, MCP_ON))),
                "search" => rows.iter().any(|r| matches!(r,Row::Action {label,..} if label=="fixture")),
                "site" if claude_switch_agent::sandbox::SITE_LIST => {
                    rows.iter().any(|r| r.id() == Some(AUTO_EXTRA_SITE_REMOVE))
                }
                "site" => !rows.is_empty(),
                "reviewer" => rows.iter().any(|r| matches!(r, Row::Choice { id: CARD_REVIEWER, value: 1, .. })),
                _ => unreachable!(),
            };
            assert!(changed, "the {case} change was not drawn");
        }
    }

    #[test]
    fn another_window_turning_off_the_permission_reviewer_reaches_an_open_tab() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, dir) = real_state("review-windows", &model);
        apply(&mut st, CARD_REVIEWER, Some(Value::Choice(1)));
        st.drain_config();
        let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
        opened(&mut st, &[tab]);
        let rules = st.native_live_rules(tab).unwrap();
        assert!(rules.read().unwrap().card_reviewer.is_some());
        let mut other = AppState::new(st.source.clone(), None, Default::default());
        apply(&mut other, CARD_REVIEWER, Some(Value::Choice(0)));
        other.drain_config();
        // The open page shows it too.
        st.dialog = Some(super::super::settings_page(&mut st, Some(PERMISSIONS)));
        let shown = |st: &AppState| match &st.dialog {
            Some(Dialog::Settings(page)) => page.form.value(CARD_REVIEWER),
            _ => None,
        };
        assert_eq!(shown(&st), Some(Value::Choice(1)));
        st.follow_native_settings();
        st.drain_config();
        assert!(st.config.native_agent.card_reviewer.is_none());
        assert!(rules.read().unwrap().card_reviewer.is_none());
        assert_eq!(shown(&st), Some(Value::Choice(0)));
    }

    #[test]
    fn a_failed_save_reverts_a_new_permission_reviewer() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, dir) = real_state("review-fail", &model);
        let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
        opened(&mut st, &[tab]);
        let rules = st.native_live_rules(tab).unwrap();
        st.config_damaged = true;
        apply(&mut st, CARD_REVIEWER, Some(Value::Choice(1)));
        assert!(rules.read().unwrap().card_reviewer.is_none());
    }

    #[test]
    fn changing_the_permission_reviewer_updates_open_tabs_without_a_call() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, dir) = real_state("card-reviewer", &model);
        let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
        opened(&mut st, &[tab]);
        let rules = st.native_live_rules(tab).unwrap();
        let revision = rules.revision();
        assert!(rules.read().unwrap().card_reviewer.is_none());
        apply(&mut st, CARD_REVIEWER, Some(Value::Choice(1)));
        let fingerprint = st.config.native_agent.endpoints[0].identity_fingerprint();
        assert_eq!(rules.read().unwrap().card_reviewer, Some((fingerprint, "sonnet".into())));
        apply(&mut st, CARD_REVIEWER, Some(Value::Choice(0)));
        assert!(rules.read().unwrap().card_reviewer.is_none());
        assert_eq!(rules.revision(), revision, "Logging does not change tool permissions");
        assert!(model.model_requests().is_empty());
    }

    #[test]
    fn a_wait_changed_on_the_page_is_judged_at_once_for_the_open_native_tabs() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, dir) = real_state("setting", &model);
        let a = st.open_native_agent_tab(&dir, None, None).unwrap();
        let b = st.open_native_agent_tab(&dir, None, None).unwrap();
        opened(&mut st, &[a, b]);
        let minutes = |m: u64| std::time::Duration::from_secs(m * 60);
        // Past half the point: idle for twenty minutes, and for five.
        let now = std::time::Instant::now();
        for (id, idle) in [(a, 20), (b, 5)] {
            let meter = st.native_meter(id).unwrap();
            meter.idle.store(true, std::sync::atomic::Ordering::Relaxed);
            *meter.idle_since.lock().unwrap() = Some(now - minutes(idle));
            meter.tokens.store(90_000, std::sync::atomic::Ordering::Relaxed);
        }
        st.check_native_points(now);
        assert_eq!(st.native_cold_deadline(), Some(now - minutes(20) + minutes(55)), "55 minutes: not yet");
        // Settings: 55 → 15. Twenty minutes idle is past it: compacted now, not at the wake its
        // old deadline asked for; the tab idle for five gets an earlier deadline.
        apply(&mut st, id(0, COLD), Some(Value::Choice(2)));
        assert_eq!(st.config.native_agent.endpoints[0].cold_minutes, Some(15));
        assert!(st.native_writing(a), "past the shorter wait: compacted at once");
        assert!(!st.native_writing(b), "five minutes idle: not yet");
        assert_eq!(st.native_cold_deadline(), Some(now - minutes(5) + minutes(15)));
        // 15 → 60: the tab still waiting waits longer.
        apply(&mut st, id(0, COLD), Some(Value::Choice(7)));
        assert!(!st.native_writing(b));
        assert_eq!(st.native_cold_deadline(), Some(now - minutes(5) + minutes(60)), "a later deadline");
        // 60 → 5: past it as well.
        apply(&mut st, id(0, COLD), Some(Value::Choice(1)));
        assert!(st.native_writing(b), "compacted too");
        assert_eq!(st.native_cold_deadline(), None);
    }

    #[test]
    fn a_save_rebuilds_the_open_endpoint_rows_and_keeps_actions_bound_to_their_endpoint() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, _) = real_state("endpoint-rows", &model);
        let crate::source::Source::Real(roots) = st.source.clone() else { unreachable!() };
        // Use fixture names so opening the page cannot look up an existing account's key.
        let mut original = claude_switch_core::config::load(&roots);
        original.native_agent.endpoints[0].name = "Row test first endpoint".into();
        let mut second = original.native_agent.endpoints[0].clone();
        second.name = "Row test second endpoint".into();
        original.native_agent.endpoints.push(second);
        claude_switch_core::config::save(&roots, &original).unwrap();
        st = AppState::new(crate::source::Source::Real(roots.clone()), None, Default::default());
        st.dialog = Some(super::super::settings_page(&mut st, Some(NATIVE_AGENT)));
        apply(&mut st, id(1, layout::OPEN_PROVIDER), None);
        let first = id(0, COLD);
        let second = id(1, COLD);

        // Another window removed the first endpoint and changed the second's wait.
        original.native_agent.endpoints.remove(0);
        original.native_agent.endpoints[0].cold_minutes = Some(15);
        claude_switch_core::config::save(&roots, &original).unwrap();
        st.config.show_hidden = !st.config.show_hidden;
        st.save_config();
        let Some(Dialog::Settings(settings)) = &st.dialog else { panic!("settings stayed open") };
        assert_eq!(settings.form.value(first), None, "the removed endpoint's row is gone");
        assert_eq!(settings.form.value(second), Some(Value::Choice(2)), "the new wait is on the existing row");
        apply(&mut st, first, Some(Value::Choice(1)));
        assert_eq!(st.config.native_agent.endpoints[0].cold_minutes, Some(15), "an old row cannot change its neighbor");
        apply(&mut st, second, Some(Value::Choice(1)));
        assert_eq!(st.config.native_agent.endpoints[0].cold_minutes, Some(5), "the moved row still works");
    }

    #[test]
    fn mcp_servers_are_added_switched_and_removed_and_allowed_ones_removed() {
        let mut st = demo();
        let add = |st: &mut AppState, name: &str, command: &str| {
            apply(st, NEW_MCP_NAME, Some(Value::Text(name.into())));
            apply(st, NEW_MCP_COMMAND, Some(Value::Text(command.into())));
            apply(st, ADD_MCP, None);
        };
        add(&mut st, "bad name", "x");
        assert!(st.config.native_agent.mcp.is_empty());
        add(&mut st, "files", r#"npx -y "server with space" /tmp"#);
        let s = &st.config.native_agent.mcp[0];
        assert_eq!((s.name.as_str(), s.command.as_str()), ("files", "npx"));
        assert_eq!(s.args, ["-y", "server with space", "/tmp"]);
        assert!(s.enabled);
        add(&mut st, "files", "other");
        assert_eq!(st.config.native_agent.mcp.len(), 1, "names are unique");
        apply(&mut st, mcp_id(0, MCP_ON), Some(Value::Bool(false)));
        assert!(!st.config.native_agent.mcp[0].enabled);
        apply(&mut st, mcp_id(0, MCP_REMOVE), None);
        assert!(st.config.native_agent.mcp.is_empty());
        assert!(owns(mcp_id(SHOWN_MCP - 1, MCP_REMOVE)) && owns(IMPORT_MCP) && owns(ALLOWED));
        // No overlap with the endpoints' rows.
        assert!(part(mcp_id(0, MCP_ON)).is_none() && part(ALLOWED).is_none());

        st.config.native_agent.mcp_allowed.push(claude_switch_core::config::AllowedMcp {
            folder: "/p".into(),
            folder_id: None,
            name: "x".into(),
            fingerprint: "f".into(),
        });
        apply(&mut st, ALLOWED, None);
        assert!(st.config.native_agent.mcp_allowed.is_empty());
    }

    #[test]
    fn search_providers_are_added_chosen_and_removed() {
        let mut st = demo();
        let add = |st: &mut AppState, name: &str, kind: usize, url: &str| {
            apply(st, NEW_SEARCH_NAME, Some(Value::Text(name.into())));
            apply(st, NEW_SEARCH_KIND, Some(Value::Choice(kind)));
            apply(st, NEW_SEARCH_URL, Some(Value::Text(url.into())));
            apply(st, ADD_SEARCH, None);
        };
        add(&mut st, "Home", 0, "");
        assert!(st.config.native_agent.search.is_empty(), "SearXNG needs its address");
        add(&mut st, "Home", 0, "http://nas:8888");
        add(&mut st, "Brave", 1, "");
        add(&mut st, "Brave", 2, "");
        let agent = &st.config.native_agent;
        assert_eq!(agent.search.len(), 2, "names are unique");
        add(&mut st, "BRAVE", 2, "");
        let agent = &st.config.native_agent;
        assert_eq!(agent.search.len(), 2, "also by case: Windows keeps one key for both");
        assert_eq!(agent.search[1].kind, SearchKind::Brave);
        assert_eq!(agent.search_provider().unwrap().name, "Home", "the first until one is chosen");
        let rows = rows(&st);
        assert!(rows.iter().any(|row| matches!(row, Row::Header(line) if line.contains("SearXNG") && line.contains("Brave") && line.contains("retry"))));
        assert!(!rows.iter().any(|r| r.id() == Some(SEARCH_FIRST + S_KEY)), "SearXNG has no key row");
        assert!(rows.iter().any(|r| r.id() == Some(SEARCH_FIRST + SEARCH_STRIDE + S_KEY)), "Brave has one");
        apply(&mut st, SEARCH_FIRST + SEARCH_STRIDE + S_DEFAULT, Some(Value::Bool(true)));
        assert_eq!(st.config.native_agent.search_provider().unwrap().name, "Brave");
        apply(&mut st, SEARCH_FIRST + SEARCH_STRIDE + S_DEFAULT, Some(Value::Bool(false)));
        assert_eq!(st.config.native_agent.search_provider().unwrap().name, "Home");
        apply(&mut st, SEARCH_FIRST + S_REMOVE, None);
        assert_eq!(st.config.native_agent.search.len(), 1);
        assert_eq!(st.config.native_agent.search_provider().unwrap().name, "Brave");
        assert!(owns(ADD_SEARCH) && owns(SEARCH_FIRST) && ALLOWED + SHOWN_ALLOWED as u32 <= SEARCH_FIRST);
        assert!(SEARCH_FIRST + SEARCH_STRIDE * SHOWN_SEARCH as u32 <= NEW_SEARCH_NAME);
    }

    #[test]
    fn the_browser_switch_turns_an_imported_browse_on_and_off_with_one_tool_per_action() {
        let mut st = demo();
        assert!(!rows(&st).iter().any(|r| r.id() == Some(BROWSER)), "not installed: no switch");
        st.config.native_agent.mcp.push(NativeMcpServer {
            name: "browse".into(),
            command: "/home/k/.local/bin/browse".into(),
            args: vec!["mcp".into()],
            env: Vec::new(),
            enabled: false,
        });
        assert!(rows(&st).iter().any(|r| r.id() == Some(BROWSER)));
        apply(&mut st, BROWSER, Some(Value::Bool(true)));
        let s = &st.config.native_agent.mcp[0];
        assert!(s.enabled);
        assert_eq!(s.args, ["mcp", "--tools", "plain"]);
        apply(&mut st, BROWSER, Some(Value::Bool(false)));
        assert!(!st.config.native_agent.mcp[0].enabled);
        assert_eq!(st.config.native_agent.mcp.len(), 1, "kept, off");
    }

    #[test]
    fn remove_chatgpt_refuses_before_signing_out_when_settings_cannot_be_saved() {
        let mut st = demo();
        apply(&mut st, ADD_CHATGPT, None);
        st.config_damaged = true;
        st.info = None;
        apply(&mut st, id(0, REMOVE), None);
        assert_eq!(st.config.native_agent.endpoints.len(), 1);
        assert_eq!(st.info.as_ref().unwrap().title(), "The endpoint was not removed");
        assert_eq!(st.info_over_dialog.title, Some("The endpoint was not removed"));
    }

    #[test]
    fn sign_in_with_chatgpt_adds_a_responses_endpoint_with_no_key_rows() {
        let mut st = demo();
        apply(&mut st, ADD_CHATGPT, None);
        let e = &st.config.native_agent.endpoints[0];
        assert_eq!((e.name.as_str(), e.chatgpt, e.format), ("ChatGPT", true, NativeFormat::Responses));
        assert_eq!(e.base_url, claude_switch_agent::chatgpt::API);
        assert!(st.native_page.job.is_none(), "the demo signs in to nothing");
        let ids: Vec<u32> = rows(&st).iter().filter_map(Row::id).collect();
        assert!(ids.contains(&id(0, SIGN_IN)) && ids.contains(&id(0, USAGE)));
        assert!(!ids.contains(&id(0, KEY)) && !ids.contains(&id(0, URL)) && !ids.contains(&id(0, SIGN_OUT)));
        assert!(
            matches!(
                rows(&st).into_iter().find(|r| r.id() == Some(id(0, COLD))),
                Some(Row::Choice { options, .. }) if options[0] == "Default (30 minutes)"
            ),
            "a ChatGPT endpoint has the cold wait too"
        );
        apply(&mut st, ADD_CHATGPT, None);
        assert_eq!(st.config.native_agent.endpoints[1].name, "ChatGPT 2");
        apply(&mut st, id(0, REMOVE), None);
        assert_eq!(st.config.native_agent.endpoints.len(), 1);
    }

    #[test]
    fn the_name_given_to_a_chatgpt_endpoint_is_not_taken_in_other_case() {
        let mut st = demo();
        add_one(&mut st, "chatgpt", "http://gw", 0);
        apply(&mut st, ADD_CHATGPT, None);
        assert_eq!(st.config.native_agent.endpoints[1].name, "ChatGPT 2");
    }

    /// Windows keeps one key for names that differ only by case, and earlier versions gave such
    /// names. A removal is written down before anything else, so that file tells which keys would
    /// go. The store is not asked for them, and every name is the guard's own: signing out does
    /// reach the store.
    #[test]
    fn removing_an_endpoint_leaves_a_key_another_one_uses() {
        use claude_switch_core::{config::search_secret, secret::removal_pending};
        let scratch = crate::testing::Scratch::created("cs-shared-key");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let keys = claude_switch_core::secret::testing::Keys::new(&roots);
        let own = |short: &str| keys.endpoint(short);
        let mut st = demo();
        let brave = search_secret(&own("Brave"));
        for (name, chatgpt) in [
            (own("plan"), false),
            (own("Plan"), true),
            (own("Gate"), false),
            (own("gate"), false),
            (brave.clone(), false),
        ] {
            let base_url = "http://gw".into();
            st.config.native_agent.endpoints.push(Endpoint { name, base_url, chatgpt, ..Endpoint::default() });
        }
        for (name, kind) in [("Brave", SearchKind::Brave), ("Exa", SearchKind::Exa), ("exa", SearchKind::SearXng)] {
            st.config.native_agent.search.push(SearchProvider { name: own(name), kind, ..Default::default() });
        }
        st.source = Source::Real(roots.clone());
        let hold = key_jobs::tests::hold(&mut st);
        // Whether its key goes with the endpoint.
        let remove = |st: &mut AppState, name: &str| {
            sync_endpoint_rows(st);
            let slot = st.native_page.endpoint_slots[name];
            apply(st, id(slot, REMOVE), None);
            assert!(!st.config.native_agent.endpoints.iter().any(|e| e.name == name), "{name} is still there");
            removal_pending(&roots, name)
        };
        assert!(!remove(&mut st, &own("Plan")), "it has no key; the entry is the other one's");
        assert_eq!(remove(&mut st, &own("Gate")), !cfg!(windows), "the other one still uses it");
        assert!(!remove(&mut st, &brave), "the search provider still uses it");
        assert!(remove(&mut st, &own("plan")) && remove(&mut st, &own("gate")), "the last one takes its key along");
        apply(&mut st, SEARCH_FIRST + 2 * SEARCH_STRIDE + S_REMOVE, None);
        assert_eq!(st.config.native_agent.search.len(), 2);
        assert!(!removal_pending(&roots, &search_secret(&own("exa"))), "SearXNG has no key");
        apply(&mut st, SEARCH_FIRST + SEARCH_STRIDE + S_REMOVE, None);
        assert!(removal_pending(&roots, &search_secret(&own("Exa"))));
        // What waits is not carried out.
        st.source = Source::Demo;
        drop(hold);
    }

    /// The store has the search providers' keys under `search/…`, and so on.
    #[test]
    fn an_endpoint_cannot_have_the_name_of_another_kind_of_key() {
        let mut st = demo();
        for name in ["search/Brave", "Provider/x", "chatgpt/ChatGPT#n"] {
            add_one(&mut st, name, "http://gw", 0);
            assert!(st.config.native_agent.endpoints.is_empty() && st.info.take().is_some(), "{name}");
        }
        add_one(&mut st, "research/Brave", "http://gw", 0);
        assert_eq!(st.config.native_agent.endpoints.len(), 1);
    }

    #[test]
    fn a_typed_key_stays_out_of_the_settings_and_the_rows_show_dots() {
        let mut st = demo();
        add_one(&mut st, "GPT", "http://gw:8080", 0);
        apply(&mut st, id(0, KEY), Some(Value::Text("sk-secret-typed-123".into())));
        assert!(!format!("{:?}", st.config.native_agent).contains("sk-secret"));
        let key_row = rows(&st).into_iter().find(|r| r.id() == Some(id(0, KEY))).unwrap();
        assert!(matches!(key_row, Row::Text { secret: true, .. }));
        // The demo keeps no key: Save says so and the typed text stays only in the page.
        apply(&mut st, id(0, SAVE_KEY), None);
        assert_eq!(st.native_page.saved.get("GPT"), Some(&false));
        assert!(format!("{:?}", st.native_page).find("sk-secret").is_none());
    }

    /// On Linux the store is a file beside the settings, so the whole path runs here.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_saved_key_is_in_the_store_and_never_in_the_settings_file() {
        let scratch = crate::testing::Scratch::created("cs-native-key");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        let mut st = demo();
        st.source = Source::Real(roots.clone());
        add_one(&mut st, "GPT", "http://gw:8080", 0);
        apply(&mut st, id(0, KEY), Some(Value::Text(" sk-secret-typed-456 ".into())));
        apply(&mut st, id(0, SAVE_KEY), None);
        let wait = |st: &mut AppState| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !key_jobs::take(st) {
                assert!(std::time::Instant::now() < deadline, "the key job did not finish");
                std::thread::yield_now();
            }
        };
        wait(&mut st);
        assert_eq!(
            claude_switch_core::secret::read_at(&roots, "GPT", "http://gw:8080").unwrap().as_deref(),
            Some("sk-secret-typed-456"),
        );
        let old = st.config.native_agent.endpoints[0].clone();
        let changed = Endpoint { base_url: "http://new.invalid".into(), ..old };
        assert!(crate::native_chat_tab::key_of(&st.source, &changed).is_err());
        assert_eq!(st.native_page.saved.get("GPT"), Some(&true));
        assert!(st.native_page.typed_keys.is_empty(), "the typed key is dropped once saved");
        let file = std::fs::read_to_string(roots.config_file()).unwrap();
        assert!(file.contains("\"nativeAgent\"") && !file.contains("sk-secret"), "{file}");
        apply(&mut st, id(0, REMOVE_KEY), None);
        wait(&mut st);
        assert_eq!(claude_switch_core::secret::read(&roots, "GPT").unwrap(), None);
    }

    #[test]
    fn permission_reviewer_is_separate_opt_in_and_bound_to_the_destination() {
        let mut st = demo();
        add_one(&mut st, "Review", "http://example.invalid", 1);
        st.config.native_agent.endpoints[0].models = vec![NativeModel { id: "small".into(), ..Default::default() }];
        assert!(owns(CARD_REVIEWER));
        assert!(st.config.native_agent.card_reviewer.is_none());
        let shown = |st: &AppState| match rows(st).into_iter().find(|row| row.id() == Some(CARD_REVIEWER)) {
            Some(Row::Choice { options, value, .. }) => (options, value),
            _ => panic!("missing permission reviewer"),
        };
        assert_eq!(shown(&st).0, ["Off", "Review · small"], "the goal reviewer's entries stay out of this list");
        apply(&mut st, CARD_REVIEWER, Some(Value::Choice(1)));
        assert_eq!(shown(&st).1, 1, "the picked model is the one shown");
        let fingerprint = st.config.native_agent.endpoints[0].identity_fingerprint();
        assert_eq!(st.config.native_agent.card_reviewer_for("Review"), Some((fingerprint, "small".into())));
        assert!(st.config.native_agent.goal_reviewer.is_none());
        apply(&mut st, id(0, URL), Some(Value::Text("https://other.invalid".into())));
        assert!(st.config.native_agent.card_reviewer_for("Review").is_none());
        apply(&mut st, CARD_REVIEWER, Some(Value::Choice(0)));
        assert!(st.config.native_agent.card_reviewer.is_none());
    }

    #[test]
    fn signed_out_plan_is_not_a_reviewer_and_a_saved_choice_is_marked() {
        let mut st = AppState::new(crate::source::Source::Demo, None, Default::default());
        st.config.native_agent.endpoints = crate::native_chat_tab::signed_out_first();
        let name = st.config.native_agent.endpoints[0].name.clone();
        assert_eq!(goal_reviewers(&st).iter().map(reviewer_label).collect::<Vec<_>>(), ["gateway · local"]);
        st.config.native_agent.goal_reviewer = Some((name.clone(), "plan-model".into()));
        let Some(Row::Choice { options, value, .. }) =
            rows(&st).into_iter().find(|row| row.id() == Some(GOAL_REVIEWER))
        else {
            panic!("missing reviewer")
        };
        assert!(
            options[value].contains(&name)
                && options[value].contains("plan-model")
                && options[value].contains("unavailable")
        );
    }

    /// Finding: both reviewer lists named gateway models without their backend and offered floating
    /// aliases. One that is saved stays selected and in use until another is picked.
    #[test]
    fn the_reviewers_are_the_models_of_the_picker_and_a_saved_alias_stays() {
        let mut st = demo();
        st.config.native_agent.endpoints = crate::native_chat_tab::listed_endpoints();
        let shown = |st: &AppState, id: u32| match rows(st).into_iter().find(|row| row.id() == Some(id)) {
            Some(Row::Choice { options, value, .. }) => (options, value),
            _ => panic!("missing reviewer"),
        };
        let models =
            ["Gateway · claude-opus-4-8 · Claude", "Gateway · gpt-6-luna · Codex", "ChatGPT plan · gpt-6.2-sol"];
        let list = |first: &str, alias: bool| {
            let alias = alias.then_some("Gateway · opus · Claude");
            [first].into_iter().chain(alias).chain(models).map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(shown(&st, GOAL_REVIEWER), (list("Tab’s model", false), 0), "and no faster version");
        assert_eq!(shown(&st, CARD_REVIEWER), (list("Off", false), 0));

        let alias = ("Gateway".to_owned(), "opus".to_owned());
        let identity = st.config.native_agent.endpoints[0].identity_fingerprint();
        st.config.native_agent.goal_reviewer = Some(alias.clone());
        st.config.native_agent.card_reviewer = Some((alias.0.clone(), identity.clone(), alias.1.clone()));
        assert_eq!(shown(&st, GOAL_REVIEWER), (list("Tab’s model", true), 1));
        assert_eq!(shown(&st, CARD_REVIEWER), (list("Off", true), 1));
        assert_eq!(st.config.native_agent.card_reviewer_for("Gateway"), Some((identity.clone(), "opus".into())));

        // The rows of the list that has the alias, clicked: the one below it.
        for id in [GOAL_REVIEWER, CARD_REVIEWER] {
            apply(&mut st, id, Some(Value::Choice(2)));
        }
        let opus = "claude-opus-4-8".to_owned();
        assert_eq!(st.config.native_agent.goal_reviewer, Some((alias.0.clone(), opus.clone())));
        assert_eq!(st.config.native_agent.card_reviewer, Some((alias.0, identity, opus)));
        assert_eq!(shown(&st, GOAL_REVIEWER), (list("Tab’s model", false), 1), "nobody uses the alias any more");
        assert_eq!(shown(&st, CARD_REVIEWER), (list("Off", false), 1));
    }

    #[test]
    fn new_chat_subagent_limit_uses_every_choice() {
        let mut st = demo();
        assert!(owns(SUBAGENT_LIMIT));
        for n in 1..=NativeAgent::MAX_SUBAGENTS {
            apply(&mut st, SUBAGENT_LIMIT, Some(Value::Choice(n - 1)));
            assert_eq!(st.config.native_agent.new_chat_subagent_limit(), n);
        }
        apply(&mut st, SUBAGENT_LIMIT, Some(Value::Choice(usize::MAX)));
        assert_eq!(st.config.native_agent.new_chat_subagent_limit(), NativeAgent::MAX_SUBAGENTS);
    }

    #[test]
    fn native_goal_reviewer_follows_the_tab_or_a_named_endpoint_and_model() {
        let mut st = demo();
        add_one(&mut st, "Review", "http://example.invalid", 1);
        st.config.native_agent.endpoints[0].models = vec![NativeModel {
            id: "small".into(),
            window: Default::default(),
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }];
        assert!(owns(GOAL_REVIEWER));
        assert!(st.config.native_agent.goal_reviewer.is_none());
        apply(&mut st, GOAL_REVIEWER, Some(Value::Choice(1)));
        assert_eq!(st.config.native_agent.goal_reviewer, Some(("Review".into(), "small".into())));
        apply(&mut st, GOAL_REVIEWER, Some(Value::Choice(0)));
        assert!(st.config.native_agent.goal_reviewer.is_none());
    }

    mod window_sources {
        use super::*;
        use claude_switch_agent::fake::FakeModel;
        use serde_json::json;

        const BASE: &str = "claude-opus-5-5";
        const HIGH: &str = "claude-opus-5-5-high";

        fn read(st: &mut AppState, server: &FakeModel, data: serde_json::Value) {
            server.set_models(200, json!({"data": data}));
            apply(st, id(0, READ_MODELS), None);
            assert!(st.native_page.job.is_some());
            finish_reset(st);
        }

        fn edit(st: &mut AppState, name: &str, text: &str) {
            let index = st.config.native_agent.endpoints[0].models.iter().position(|m| m.id == name).unwrap();
            apply(st, id(0, MODEL + index as u32), Some(Value::Text(text.into())));
            st.flush_native_window_edits();
        }

        fn used(st: &AppState, name: &str) -> Option<u64> {
            st.effective_window_for(&st.config.native_agent.endpoints[0], name)
        }

        fn restart(st: &mut AppState) {
            st.drain_config();
            let Source::Real(roots) = st.source.clone() else { unreachable!() };
            let mut file = claude_switch_core::config::load(&roots);
            file.native_agent = st.config.native_agent.clone();
            claude_switch_core::config::save(&roots, &file).unwrap();
            *st = AppState::new(Source::Real(roots), None, Default::default());
            sync_endpoint_rows(st);
        }

        #[test]
        fn clearing_both_windows_releases_the_borrowed_size() {
            let server = FakeModel::start(vec![]);
            let (mut st, _) = real_state("both", &server);
            read(&mut st, &server, json!([{"id":BASE},{"id":HIGH}]));
            for (name, value) in [(BASE, "32000"), (HIGH, "32000"), (HIGH, ""), (BASE, "")] {
                edit(&mut st, name, value);
                finish_reset(&mut st);
            }
            for _ in 0..2 {
                assert_eq!(used(&st, BASE), Some(1_000_000));
                assert_eq!(used(&st, HIGH), Some(1_000_000));
                restart(&mut st);
            }
        }

        #[test]
        fn an_omitted_effort_variant_never_owns_the_base_override() {
            let server = FakeModel::start(vec![]);
            let (mut st, _) = real_state("borrowed", &server);
            let both = json!([{"id":BASE},{"id":HIGH}]);
            read(&mut st, &server, both.clone());
            edit(&mut st, BASE, "32000");
            read(&mut st, &server, json!([{"id":BASE}]));
            read(&mut st, &server, both);
            assert_eq!(used(&st, HIGH), Some(32_000));
            edit(&mut st, BASE, "");
            finish_reset(&mut st);
            assert_eq!(used(&st, HIGH), Some(1_000_000));
        }

        #[test]
        fn a_named_model_can_release_an_override_after_being_removed() {
            let mut st = demo();
            let text = |st: &mut AppState, field, s: &str| {
                apply(st, field, Some(Value::Text(s.into())));
            };
            text(&mut st, native_providers::PICK, "Azure AI Foundry");
            text(&mut st, native_providers::NEW_FIELD, "https://r.services.ai.azure.com");
            text(&mut st, native_providers::NEW_DEPLOYMENTS, "gpt-5");
            apply(&mut st, ADD, None);
            edit(&mut st, "gpt-5", "32000");
            test_set_typed_models(&mut st, 0, "other");
            test_set_typed_models(&mut st, 0, "gpt-5");
            assert_eq!(used(&st, "gpt-5"), Some(32_000));
            edit(&mut st, "gpt-5", "");
            assert_eq!(used(&st, "gpt-5"), Some(400_000));
        }

        #[test]
        fn an_unlisted_chat_prefers_its_own_report_to_its_base() {
            let server = FakeModel::start(vec![]);
            let (mut st, dir) = real_state("unlisted-high", &server);
            read(&mut st, &server, json!([{"id":HIGH, "context_window":180000},{"id":BASE,"context_window":60000}]));
            let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
            opened(&mut st, &[tab]);
            let session = st.native_meter(tab).unwrap().session().unwrap();
            assert_eq!(session.effective_window(), Some(180_000));
            read(&mut st, &server, json!([{"id":BASE,"context_window":60000}]));
            st.check_native_points(Instant::now());
            assert_eq!(session.effective_window(), Some(180_000));
            assert_eq!(used(&st, HIGH), Some(180_000));
        }

        #[test]
        fn a_second_edit_does_not_discard_the_first_reset_read() {
            let server = FakeModel::start(vec![]);
            let (mut st, _) = real_state("two-edits", &server);
            st.config.native_agent.endpoints[0].models.push(NativeModel { id: "other".into(), ..Default::default() });
            server.set_models(
                200,
                json!({"data":[{"id":"sonnet","context_window":95000},{"id":"other","context_window":80000}]}),
            );
            edit(&mut st, "sonnet", "");
            assert!(st.native_page.job.is_some());
            edit(&mut st, "other", "123000");
            finish_reset(&mut st);
            assert_eq!(used(&st, "sonnet"), Some(95_000));
            assert_eq!(used(&st, "other"), Some(123_000));
        }

        #[test]
        fn window_source_table_with_and_without_restart() {
            for name in [BASE, HIGH] {
                for reload in [false, true] {
                    let server = FakeModel::start(vec![]);
                    let (mut st, _) = real_state("source-table", &server);
                    for (step, expected) in [
                        ("listed", 1_000_000),
                        ("typed", 1_200_000),
                        ("cleared", 1_200_000),
                        ("reported", 96_000),
                        ("typed over report", 32_000),
                        ("cleared over report", 96_000),
                        ("unlisted", 96_000),
                        ("re-added", 96_000),
                    ] {
                        match step {
                            "typed" => edit(&mut st, name, "1200000"),
                            "typed over report" => edit(&mut st, name, "32000"),
                            "cleared" | "cleared over report" => {
                                server.set_models(200, json!({"data":[{"id":name}]}));
                                edit(&mut st, name, "");
                                finish_reset(&mut st);
                            }
                            "reported" => read(&mut st, &server, json!([{"id":name,"context_window":96000}])),
                            "unlisted" => read(&mut st, &server, json!([{"id":"other"}])),
                            _ => read(&mut st, &server, json!([{"id":name}])),
                        }
                        if reload {
                            restart(&mut st);
                        }
                        assert_eq!(used(&st, name), Some(expected), "{name} {step} reload={reload}");
                    }
                }
            }
        }
    }

    #[test]
    fn clearing_a_small_override_uses_the_larger_catalogue_until_a_live_size_arrives() {
        use claude_switch_agent::fake::FakeModel;
        let server = FakeModel::start(vec![]);
        server.set_models(200, serde_json::json!({"data":[{"id":"gpt-5","context_window":64000}]}));
        let known = claude_switch_agent::providers::listed("openai", "gpt-5").window.unwrap();
        assert!(known > 32_000);
        for typed in [1_000_000, 32_000] {
            let (mut st, _) = real_state("reset-catalogue", &server);
            let e = &mut st.config.native_agent.endpoints[0];
            e.format = NativeFormat::OpenAi;
            e.models[0].id = "gpt-5".into();

            apply(&mut st, id(0, MODEL), Some(Value::Text(typed.to_string())));
            st.flush_native_window_edits();
            assert_eq!(st.effective_window_for(&st.config.native_agent.endpoints[0], "gpt-5"), Some(typed));
            apply(&mut st, id(0, MODEL), Some(Value::Text(String::new())));
            st.flush_native_window_edits();
            assert_eq!(st.effective_window_for(&st.config.native_agent.endpoints[0], "gpt-5"), Some(typed.max(known)));
            finish_reset(&mut st);
            assert_eq!(st.effective_window_for(&st.config.native_agent.endpoints[0], "gpt-5"), Some(64_000));
        }
    }

    #[test]
    fn clearing_an_effort_window_uses_the_saved_base_or_its_catalogue_across_restart() {
        use claude_switch_agent::fake::FakeModel;
        use serde_json::json;
        const BASE: &str = "claude-opus-5-5";
        const HIGH: &str = "claude-opus-5-5-high";
        let known = claude_switch_agent::providers::listed("anthropic", BASE).window.unwrap();
        assert!(known > 320_000);
        for (base, typed, live, expected) in [
            (Some(320_000), 32_000, None, 320_000),
            (None, 32_000, None, known),
            (Some(128_000), 200_000, None, 200_000),
            (Some(320_000), 32_000, Some(64_000), 64_000),
        ] {
            let server = FakeModel::start(vec![]);
            server.set_models(200, json!({"data":[{"id":BASE},{"id":HIGH,"context_window":live}]}));
            let (mut st, _) = real_state("reset-effort", &server);
            st.config.native_agent.endpoints[0].models = vec![
                NativeModel {
                    id: BASE.into(),
                    window: claude_switch_core::config::ModelWindow { reported: base, ..Default::default() },
                    ..Default::default()
                },
                NativeModel { id: HIGH.into(), ..Default::default() },
            ];
            for text in [typed.to_string(), String::new()] {
                apply(&mut st, id(0, MODEL + 1), Some(Value::Text(text)));
                st.flush_native_window_edits();
            }
            let before = &st.config.native_agent.endpoints[0];
            assert_eq!(st.effective_window_for(before, HIGH), Some(typed.max(base.unwrap_or(known))));
            finish_reset(&mut st);
            let endpoint = &st.config.native_agent.endpoints[0];
            assert_eq!(st.effective_window_for(endpoint, HIGH), Some(expected));
            assert!(endpoint.models.iter().find(|m| m.id == HIGH).unwrap().window.typed.is_none());
            let Source::Real(roots) = &st.source else { unreachable!() };
            let mut file = claude_switch_core::config::load(roots);
            file.native_agent = st.config.native_agent.clone();
            claude_switch_core::config::save(roots, &file).unwrap();
            let loaded = claude_switch_core::config::load(roots).native_agent;
            assert_eq!(
                claude_switch_agent::providers::model_window(Some(&loaded), &loaded.endpoints[0], HIGH),
                Some(expected)
            );
        }
    }

    #[test]
    fn a_window_reset_ignores_an_empty_live_list() {
        let server = claude_switch_agent::fake::FakeModel::start(vec![]);
        server.set_models(200, serde_json::json!({"data":[]}));
        let (mut st, _) = real_state("reset-empty", &server);
        st.config.native_agent.endpoints[0].models.push(NativeModel { id: "other".into(), ..Default::default() });
        apply(&mut st, id(0, MODEL), Some(Value::Text(String::new())));
        st.flush_native_window_edits();
        let before = st.config.native_agent.endpoints[0].models.clone();
        assert!(st.native_page.job.is_some());
        finish_reset(&mut st);
        assert_eq!(st.config.native_agent.endpoints[0].models, before);
    }

    fn finish_reset(st: &mut AppState) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while st.native_page.job.is_some() {
            take_job(st);
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_window_reset_never_asks_an_unverified_origin() {
        let server = claude_switch_agent::fake::FakeModel::start(vec![]);
        let (mut st, _) = real_state("reset-unverified", &server);
        let e = &mut st.config.native_agent.endpoints[0];
        e.key_env = Some("CS_TEST_UNSET_GATEWAY".into());
        e.env_origin_unverified = true;
        apply(&mut st, id(0, MODEL), Some(Value::Text(String::new())));
        st.flush_native_window_edits();
        assert!(st.native_page.job.is_none());
        assert!(server.requests().is_empty());
        assert!(st.config.native_agent.endpoints[0].env_origin_unverified);
    }

    #[test]
    fn a_window_reset_does_not_replace_the_list_with_a_fallback() {
        let server = claude_switch_agent::fake::FakeModel::start(vec![]);
        let (mut st, _) = real_state("reset-fallback", &server);
        st.config.native_agent.endpoints[0].models.push(NativeModel { id: "other".into(), ..Default::default() });
        apply(&mut st, id(0, MODEL), Some(Value::Text(String::new())));
        st.flush_native_window_edits();
        let before = st.config.native_agent.endpoints[0].models.clone();
        let fallback = Job::start(st.wake_fn(), |_, _| {
            Done::Models(Ok(claude_switch_agent::probe::ModelRead {
                kept: Vec::new(),
                base_windows: Default::default(),
                speed_tiers: Default::default(),
                fallback: true,
                models: vec![claude_switch_agent::providers::listed("openai", "gpt-5")],
            }))
        })
        .unwrap();
        st.native_page.job.as_mut().unwrap().1 = PageJob::Page(fallback);
        finish_reset(&mut st);
        assert_eq!(st.config.native_agent.endpoints[0].models, before);
    }

    #[test]
    fn clearing_a_window_reads_again_and_keeps_the_last_size_across_restarts() {
        use serde_json::json;
        for (status, body, expected) in [
            (500, json!({}), 200_000),
            (200, json!({"data":[{"id":"sonnet"}]}), 200_000),
            (200, json!({"data":[{"id":"different"}]}), 200_000),
            (200, json!({"data":[{"id":"sonnet","context_window":95000}]}), 95_000),
        ] {
            let model = claude_switch_agent::fake::FakeModel::start(vec![]);
            model.set_models(status, body);
            let (mut st, dir) = real_state("clear-window", &model);
            let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
            opened(&mut st, &[tab]);
            let saved = crate::resume_tabs::saved_text(&st.tabs);
            let session = st.native_meter(tab).unwrap().session().unwrap();
            for _ in 0..2 {
                apply(&mut st, id(0, MODEL), Some(Value::Text(String::new())));
                st.flush_native_window_edits();
                assert_eq!(session.effective_window(), Some(200_000));
                assert!(st.config.native_agent.endpoints[0].models[0].window.typed.is_none());
            }
            assert!(st.native_page.job.is_some());
            finish_reset(&mut st);
            st.check_native_points(Instant::now());
            assert_eq!(session.effective_window(), Some(expected));
            drop(session);
            st.close_tab_now(tab);
            let Source::Real(roots) = st.source.clone() else { unreachable!() };
            let mut file = claude_switch_core::config::load(&roots);
            file.native_agent = st.config.native_agent.clone();
            claude_switch_core::config::save(&roots, &file).unwrap();
            let mut reopened = AppState::new(Source::Real(roots), None, Default::default());
            crate::resume_tabs::restore_native_rows(&mut reopened, &saved);
            let id = reopened.tabs.list[0].id;
            opened(&mut reopened, &[id]);
            assert_eq!(reopened.native_meter(id).unwrap().session().unwrap().effective_window(), Some(expected));
        }
    }

    #[test]
    fn changing_format_or_removing_the_endpoint_discards_its_windows() {
        let mut st = demo();
        add_one(&mut st, "Claude", "http://gw", 1);
        for action in [FORMAT, REMOVE] {
            let cfg = &mut st.config.native_agent;
            let model = NativeModel {
                id: "saved".into(),
                window: claude_switch_core::config::ModelWindow { reported: Some(250_000), ..Default::default() },
                ..Default::default()
            };
            cfg.endpoints[0].models = vec![model.clone()];
            cfg.replace_models(0, vec![NativeModel { id: "active".into(), ..model }]);
            assert_eq!(cfg.unlisted_windows.len(), 1);
            let ep = cfg.endpoints[0].clone();
            assert!(cfg.set_learned_window(&ep, "active", 100_000));
            apply(&mut st, id(0, action), (action == FORMAT).then_some(Value::Choice(2)));
            let cfg = &st.config.native_agent;
            assert!(cfg.unlisted_windows.is_empty() && cfg.learned_windows.is_empty());
            if action == FORMAT {
                assert_eq!(cfg.endpoints[0].window_of("active"), None);
            } else {
                assert!(cfg.endpoints.is_empty());
            }
        }
    }

    #[test]
    fn a_changed_address_does_not_keep_the_previous_window() {
        let model = claude_switch_agent::fake::FakeModel::start(vec![]);
        let (mut st, _) = real_state("address-window", &model);
        st.config.native_agent.endpoints[0].models[0].image_input = Some(true);
        apply(&mut st, id(0, URL), Some(Value::Text("http://localhost:7123/v1".into())));
        assert_eq!(st.config.native_agent.endpoints[0].window_of("sonnet"), None);
        assert_eq!(st.config.native_agent.endpoints[0].models[0].image_input, None);
        st.config.native_agent.endpoints[0].models[0].image_input = Some(false);
        apply(&mut st, id(0, FORMAT), Some(Value::Choice(0)));
        assert_eq!(st.config.native_agent.endpoints[0].models[0].image_input, None);
    }

    #[test]
    fn a_changed_address_or_format_forgets_the_gateway_backend() {
        let model = claude_switch_agent::fake::FakeModel::start(vec![]);
        let (mut st, _) = real_state("address-backend", &model);
        let changes = [(URL, Value::Text("http://localhost:7123/v1".into())), (FORMAT, Value::Choice(0))];
        for (part, value) in changes {
            st.config.native_agent.endpoints[0].models[0].gateway_provider =
                Some(claude_switch_core::config::GatewayProvider::Claude);
            assert!(st.native_models()[0].2.hidden_alias);
            apply(&mut st, id(0, part), Some(value));
            let shown = st.native_models()[0].2.clone();
            assert_eq!((shown.name.as_str(), shown.hidden_alias), ("sonnet", false), "another server's own model");
            assert_eq!(st.config.native_agent.endpoints[0].models[0].gateway_provider, None);
        }
    }

    #[test]
    fn context_windows_take_numbers_and_empty() {
        let mut st = demo();
        add_one(&mut st, "Claude", "http://gw", 1);
        st.config.native_agent.endpoints[0].models = vec![NativeModel {
            id: "sonnet[1m]".into(),
            window: Default::default(),
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None,
        }];
        apply(&mut st, id(0, MODEL), Some(Value::Text("1,000,000".into())));
        st.check_native_points(st.native_window_edit_deadline().unwrap());
        assert_eq!(st.config.native_agent.endpoints[0].models[0].window.typed, Some(1_000_000));
        apply(&mut st, id(0, MODEL), Some(Value::Text("12".into())));
        assert_eq!(st.config.native_agent.endpoints[0].models[0].window.typed, Some(1_000_000), "too small");
        apply(&mut st, id(0, MODEL), Some(Value::Text(String::new())));
        st.check_native_points(st.native_window_edit_deadline().unwrap());
        assert_eq!(st.config.native_agent.endpoints[0].models[0].window.cleared, Some(1_000_000));
        assert!(st.config.native_agent.endpoints[0].models[0].window.typed.is_none());
    }

    #[test]
    fn a_partial_context_window_cannot_trigger_compaction() {
        use claude_switch_core::compact::HardPoint;
        use std::sync::atomic::Ordering;
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, dir) = real_state("typing-context-window", &model);
        let Source::Real(roots) = &st.source else { unreachable!() };
        st.config.compact = claude_switch_core::config::update_compact(roots, |prefs| {
            prefs.auto_point = HardPoint::Percent(50);
            Ok(())
        })
        .unwrap();
        let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
        opened(&mut st, &[tab]);
        let meter = st.native_meter(tab).unwrap();
        meter.idle.store(true, Ordering::Relaxed);
        meter.tokens.store(10_000, Ordering::Relaxed);
        for partial in ["2000", "20000", "200000"] {
            apply(&mut st, id(0, MODEL), Some(Value::Text(partial.into())));
            st.check_native_points(st.native_window_edit_deadline().unwrap() - Duration::from_millis(1));
            assert!(!st.native_writing(tab));
            assert_eq!(st.config.native_agent.endpoints[0].models[0].window.typed, Some(200_000));
        }
        apply(&mut st, id(0, MODEL), Some(Value::Text("18000".into())));
        st.check_native_points(st.native_window_edit_deadline().unwrap());
        assert_eq!(st.config.native_agent.endpoints[0].models[0].window.typed, Some(18_000));
        assert!(st.native_writing(tab));
    }

    #[test]
    fn models_are_read_and_tested_against_the_endpoint() {
        use claude_switch_agent::fake::{self, FakeModel, Tokens};
        let model = FakeModel::start(vec![fake::anthropic_turn(&["OK"], &[], Tokens::default())]);
        model.set_models(200, serde_json::json!({"data": [{"id": "sonnet[1m]", "context_window": 1_000_000}]}));
        let mut st = demo();
        add_one(&mut st, "Claude", &model.url, 1);
        st.config.native_agent.endpoints[0].models =
            vec![NativeModel { id: "sonnet[1m]".into(), ..NativeModel::default() }];
        apply(&mut st, id(0, MODEL), Some(Value::Text("900000".into())));
        st.apply_native_window_edits(st.native_window_edit_deadline().unwrap());
        let wait = |st: &mut AppState| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !take_job(st) {
                assert!(std::time::Instant::now() < deadline, "the job did not end");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        apply(&mut st, id(0, READ_MODELS), None);
        wait(&mut st);
        let e = &st.config.native_agent.endpoints[0];
        assert_eq!(
            e.models,
            vec![NativeModel {
                id: "sonnet[1m]".into(),
                window: claude_switch_core::config::ModelWindow {
                    typed: Some(900_000),
                    reported: Some(1_000_000),
                    ..Default::default()
                },
                efforts: Vec::new(),
                image_input: None,
                gateway_provider: None,
                default_effort: None,
            }],
            "typed wins"
        );
        assert_eq!(st.native_page.model_notes["Claude"], "Read 1 model");
        apply(&mut st, id(0, TEST), None);
        wait(&mut st);
        assert_eq!(st.native_page.notes["Claude"], "Test: answered");
    }

    #[test]
    fn provider_read_context_window_is_editable_resettable_and_scoped_to_endpoint_identity() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, dir) = real_state("provider-window-edit", &model);
        // Provider reported 1,000,000, and a refusal stored a separate learned limit.
        st.config.native_agent.endpoints[0].models[0].window.reported = Some(1_000_000);
        st.config.native_agent.endpoints[0].models[0].window.typed = None;
        let ep = st.config.native_agent.endpoints[0].clone();
        let model_id = ep.models[0].id.clone();
        assert!(st.config.native_agent.set_learned_window(&ep, &model_id, 160_000));
        // Provider-discovered Model.window.reported stays untouched.
        assert_eq!(st.config.native_agent.endpoints[0].models[0].window.reported, Some(1_000_000));
        let tab = st.open_native_agent_tab(&dir, None, None).unwrap();
        opened(&mut st, &[tab]);
        assert_eq!(st.native_meter(tab).unwrap().session().unwrap().effective_window(), Some(160_000));

        // Settings shows both the provider-reported window and the Reset learned limit action.
        let built = rows(&st);
        let model_row = built.iter().find(|r| r.id() == Some(id(0, MODEL))).unwrap();
        assert!(matches!(model_row, Row::Text { value, help, .. } if value == "1000000" && help.contains("160000")));
        assert!(built.iter().any(|r| r.id() == Some(id(0, RESET_LEARNED))), "Reset learned limit button shown");

        // Clicking Reset clears the learned limit and immediately restores 1,000,000 in the open tab.
        apply(&mut st, id(0, RESET_LEARNED), None);
        assert_eq!(st.config.native_agent.learned_window(&ep, &model_id), None);
        assert_eq!(st.native_meter(tab).unwrap().session().unwrap().effective_window(), Some(1_000_000));

        // Typing a manual override flushes immediately and bumps window_version so a late stale
        // overflow event cannot override it.
        apply(&mut st, id(0, MODEL), Some(Value::Text("200k".into())));
        st.flush_native_window_edits();
        let m = &st.config.native_agent.endpoints[0].models[0];
        assert_eq!(m.window.typed, Some(200_000));
        assert_eq!(st.native_meter(tab).unwrap().session().unwrap().effective_window(), Some(200_000));
        // Simulate a late ContextWindowLowered from version 0 (before the user edit).
        *st.native_meter(tab).unwrap().lowered_window.lock().unwrap() = Some((120_000, 0));
        st.check_native_points(Instant::now());
        assert_eq!(st.native_meter(tab).unwrap().session().unwrap().effective_window(), Some(200_000));
        assert_eq!(st.config.native_agent.learned_window(&ep, &model_id), None);

        // Clearing releases the override and restores the last report while the endpoint is read.
        apply(&mut st, id(0, MODEL), Some(Value::Text(String::new())));
        st.flush_native_window_edits();
        assert_eq!(st.config.native_agent.endpoints[0].models[0].window.reported, Some(1_000_000));
        assert_eq!(st.native_meter(tab).unwrap().session().unwrap().effective_window(), Some(1_000_000));

        // A learned limit is dropped when the endpoint's address changes under the same display name.
        assert!(st.config.native_agent.set_learned_window(&ep, &model_id, 150_000));
        assert_eq!(
            st.config.native_agent.learned_window(&st.config.native_agent.endpoints[0], &model_id),
            Some(150_000)
        );
        apply(&mut st, id(0, URL), Some(Value::Text("http://127.0.0.1:9999".into())));
        assert_eq!(st.config.native_agent.learned_window(&st.config.native_agent.endpoints[0], &model_id), None);
        assert!(st.config.native_agent.learned_windows.is_empty());
    }

    #[test]
    fn auto_mode_settings_rows_cover_all_states_and_reasons() {
        use claude_switch_agent::sandbox::Availability;
        for reason in [
            "Auto mode is not available on Windows yet",
            "Windows is too old for auto mode (ProcessContainer unavailable)",
            "Windows sandbox policy check failed: outside file was modified",
        ] {
            let rows = auto_mode_rows_for(Availability::Unavailable(reason.into()), false, Some((false, false)));
            assert!(rows.iter().all(|r| r.id().is_none()), "permanent reason must not offer retry: {reason}");
            assert!(rows.len() == 2);
        }
        for retryable in [
            "Windows sandbox launch check timed out (slow start on this PC); click Retry to check again.",
            "Windows sandbox launch check could not run because Windows PowerShell is restricted by system policy; click Retry.",
            "Sign in to Windows to load your user profile",
        ] {
            let rows = auto_mode_rows_for(Availability::Unavailable(retryable.into()), false, Some((false, false)));
            assert!(rows.iter().any(|r| r.id() == Some(AUTO_TAB)), "retryable reason must offer Retry: {retryable}");
        }
        let checking = auto_mode_rows_for(Availability::Unchecked, true, Some((false, false)));
        assert!(checking.iter().all(|r| r.id().is_none()));

        let unchecked_tab = auto_mode_rows_for(Availability::Unchecked, false, Some((false, false)));
        assert!(unchecked_tab.iter().any(|r| r.id() == Some(AUTO_TAB)));
        assert!(!unchecked_tab.iter().any(|r| r.id() == Some(AUTO_NETWORK_TAB)));

        let ready_off = auto_mode_rows_for(Availability::Ready, false, Some((false, false)));
        assert!(ready_off.iter().any(|r| r.id() == Some(AUTO_TAB)));
        assert!(!ready_off.iter().any(|r| r.id() == Some(AUTO_NETWORK_TAB)));

        let ready_on = auto_mode_rows_for(Availability::Ready, false, Some((true, false)));
        assert!(ready_on.iter().any(|r| r.id() == Some(AUTO_TAB)));
        assert!(ready_on.iter().any(|r| r.id() == Some(AUTO_NETWORK_TAB)));
    }

    #[test]
    fn extra_sites_are_added_whole_and_removed() {
        let has = |rows: &[Row], id| rows.iter().any(|r| r.id() == Some(id));
        assert!(owns(AUTO_EXTRA_SITE_INPUT) && owns(AUTO_EXTRA_SITE_ADD) && owns(AUTO_EXTRA_SITE_REMOVE));
        assert!(extra_site_rows(&[], "", false).is_empty());
        let invalid = extra_site_rows(&["user:password@invalid.example".into()], "", true);
        assert!(matches!(&invalid[1], Row::Action { label, .. } if label == "Invalid site (blocked)"));
        let locked = extra_site_rows(&["registry.corp.example".into()], "", false);
        assert!(has(&locked, AUTO_EXTRA_SITE_REMOVE) && !has(&locked, AUTO_EXTRA_SITE_ADD));
        assert!(has(&extra_site_rows(&[], "", true), AUTO_EXTRA_SITE_INPUT));

        let mut st = demo();
        let add = |st: &mut AppState, text: &str| {
            apply(st, AUTO_EXTRA_SITE_INPUT, Some(Value::Text(text.into())));
            apply(st, AUTO_EXTRA_SITE_ADD, None);
        };
        add(&mut st, "good.example.com https://bad.example.com");
        assert!(st.config.native_agent.auto_extra_sites.is_empty());
        assert_eq!(st.native_page.typed_extra_sites, "good.example.com https://bad.example.com", "kept to correct");
        add(&mut st, "*.corp.example.com");
        assert!(st.config.native_agent.auto_extra_sites.is_empty());
        add(&mut st, "mirror.corp.example.com");
        assert_eq!(st.config.native_agent.auto_extra_sites, ["mirror.corp.example.com"]);
        assert!(st.native_page.typed_extra_sites.is_empty());
        let many: Vec<String> = (0..SHOWN_AUTO_EXTRA_SITES).map(|i| format!("s{i}.example.org")).collect();
        add(&mut st, &many.join(" "));
        assert_eq!(st.config.native_agent.auto_extra_sites.len(), 1, "one too many: none is added");
        apply(&mut st, AUTO_EXTRA_SITE_REMOVE, None);
        assert!(st.config.native_agent.auto_extra_sites.is_empty());
    }

    #[test]
    fn outside_rule_remove_actions_reach_the_native_page() {
        let mut st = demo();
        st.config.native_agent.outside_sandbox_rules = (0..SHOWN_OUTSIDE_RULES)
            .map(|i| claude_switch_core::config::NativeOutsideRule { folder: None, pattern: format!("tool{i}") })
            .collect();
        for slot in (0..SHOWN_OUTSIDE_RULES).rev() {
            let id = OUTSIDE_RULE + slot as u32;
            assert!(owns(id), "Remove must reach the native settings page");
            apply(&mut st, id, None);
        }
        assert!(st.config.native_agent.outside_sandbox_rules.is_empty());
    }

    #[test]
    fn saved_writable_folder_shows_why_cargo_home_is_unused() {
        let model = claude_switch_agent::fake::FakeModel::start(Vec::new());
        let (mut st, dir) = real_state("unused-folder", &model);
        let path = dir.join(".cargo");
        std::fs::create_dir(&path).unwrap();
        let folder = path.to_string_lossy().to_string();
        st.config.native_agent.auto_writable.push(folder.clone());
        load(&mut st);
        let deadline = Instant::now() + Duration::from_secs(20);
        while st.native_page.cache_job.is_some() {
            assert!(Instant::now() < deadline);
            take_job(&mut st);
            std::thread::sleep(Duration::from_millis(10));
        }
        let rows = auto_mode_rows(&st, true);
        assert!(rows.iter().any(|row| matches!(row, Row::Action { id, label, .. }
            if *id == AUTO_WRITABLE_REMOVE && label.starts_with("Unused") && label.contains(&folder))));
        assert!(rows.iter().any(|row| matches!(row, Row::Header(line) if line.contains("registry or git"))));
        assert_eq!(st.config.native_agent.auto_writable, [folder]);
        apply(&mut st, AUTO_WRITABLE_REMOVE, None);
        assert!(st.native_page.unused_folders.is_empty());
        assert!(st.config.native_agent.auto_writable.is_empty());
    }

    #[test]
    fn auto_writable_and_outside_rules_hide_when_locked_unless_entries_are_saved() {
        // Locked (not offered) with no saved entries: neither section is shown.
        assert!(auto_writable_rows_for(&[], false, &HashMap::new()).is_empty());
        assert!(outside_rule_rows_for(&[], false).is_empty());

        // Locked (not offered) with saved entries: still shows Remove rows so the user can clean
        // them up, without offering Add folder.
        let saved_folders = vec!["C:\\cache\\cargo".to_owned()];
        let locked_saved = auto_writable_rows_for(&saved_folders, false, &HashMap::new());
        assert!(locked_saved.iter().any(|r| r.id() == Some(AUTO_WRITABLE_REMOVE)));
        assert!(!locked_saved.iter().any(|r| r.id() == Some(AUTO_WRITABLE_ADD)));

        let saved_rules =
            vec![claude_switch_core::config::NativeOutsideRule { folder: None, pattern: "windows-ci".into() }];
        let locked_outside = outside_rule_rows_for(&saved_rules, false);
        assert!(locked_outside.iter().any(|r| r.id() == Some(OUTSIDE_RULE)));

        // Offered (unlocked build): shows Add folder and headers even with no saved entries.
        let offered_empty = auto_writable_rows_for(&[], true, &HashMap::new());
        assert!(offered_empty.iter().any(|r| r.id() == Some(AUTO_WRITABLE_ADD)));
        let offered_saved = auto_writable_rows_for(&saved_folders, true, &HashMap::new());
        assert!(offered_saved.iter().any(|r| r.id() == Some(AUTO_WRITABLE_REMOVE)));
        assert!(offered_saved.iter().any(|r| r.id() == Some(AUTO_WRITABLE_ADD)));
        assert!(!outside_rule_rows_for(&[], true).is_empty());
    }

    /// The open page's rows.
    fn rows_of(st: &AppState) -> Vec<Row> {
        let Some(Dialog::Settings(page)) = &st.dialog else { panic!("Settings must be open") };
        page.form.rows().to_vec()
    }

    /// The Brave row as the user sees it, light and dark: a masked key field, the help line that
    /// says what the key adds. With CLAUDE_SWITCH_SEARCH_SHOTS set, the pictures go there.
    #[test]
    fn the_brave_key_row_is_masked_and_draws_in_both_themes() {
        use mdshared_text::Bitmap;
        use mdshared_ui::anim::Animator;
        use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};

        for (dark, theme) in [(false, "light"), (true, "dark")] {
            let mut st = AppState::new(Source::Demo, Some(dark), Default::default());
            apply(&mut st, NEW_SEARCH_NAME, Some(Value::Text("Home".into())));
            apply(&mut st, NEW_SEARCH_KIND, Some(Value::Choice(0)));
            apply(&mut st, NEW_SEARCH_URL, Some(Value::Text("http://nas:8888".into())));
            apply(&mut st, ADD_SEARCH, None);
            apply(&mut st, NEW_SEARCH_NAME, Some(Value::Text("Brave".into())));
            apply(&mut st, NEW_SEARCH_KIND, Some(Value::Choice(1)));
            apply(&mut st, ADD_SEARCH, None);
            st.native_page.saved.insert(claude_switch_core::config::search_secret("Brave"), true);
            let key = SEARCH_FIRST + SEARCH_STRIDE + S_KEY;
            apply(&mut st, key, Some(Value::Text("typed-not-a-real-key".into())));
            let row = rows(&st).into_iter().find(|r| r.id() == Some(key)).expect("Brave has a key row");
            assert!(
                matches!(&row, Row::Text { secret: true, help, .. } if help.contains("WebResearch")),
                "the key is masked and the row says what it adds"
            );
            st.dialog = Some(super::super::settings_page(&mut st, Some(TOOLS)));
            let open = rows_of(&st).iter().position(|r| matches!(r, Row::Action { label, .. } if label == "Brave"));
            let open = rows_of(&st)[open.expect("Tools lists Brave")].id().unwrap();
            apply(&mut st, open, None);
            let Some(super::super::Dialog::Settings(mut page)) = st.dialog.take() else {
                panic!("Settings must be open")
            };
            let window = Rect::new(0.0, 0.0, 900.0, 900.0);
            let (mut gfx, mut anim) = (Gfx::new(), Animator::new());
            let mut bmp = Bitmap::new(window.w as u32, window.h as u32);
            {
                let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
                p.fill(window, st.pal().page);
                anim.begin_frame(Instant::now());
                page.draw(&mut p, &st, window, 1.0, &mut anim);
                // The page is long: its rows have places only once it was drawn, then it scrolls.
                let at = page.form.rows().iter().position(|r| r.id() == Some(key)).unwrap();
                let body = page.form.body_rect();
                page.form.wheel(body.cx(), body.cy(), page.form.control_rect(at).y - body.y - 260.0);
                p.fill(window, st.pal().page);
                page.draw(&mut p, &st, window, 1.0, &mut anim);
                let control = page.form.control_rect(at);
                assert!(control.y > body.y && control.bottom() < body.bottom(), "the key row is in view: {control:?}");
                let room = control.x - page.form.rect_of_row(at).x - 28.0;
                let Row::Text { help, .. } = &page.form.rows()[at] else { panic!("the key is a text row") };
                assert!(p.measure(Face::Ui, 11.5, help) <= room, "{help} (room {room})");
                anim.end_frame();
            }
            if let Some(dir) = std::env::var_os("CLAUDE_SWITCH_SEARCH_SHOTS") {
                let dir = std::path::PathBuf::from(dir);
                let _ = std::fs::create_dir_all(&dir);
                bmp.write_png(&dir.join(format!("settings-brave-{theme}.png"))).unwrap();
            }
        }
    }

    #[test]
    fn a_found_build_cache_is_allowed_with_one_click_and_no_longer_offered() {
        use claude_switch_agent::sandbox::caches::Cache;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cargo-build");
        std::fs::create_dir(&path).unwrap();
        // As `build_caches` gives it: on a Mac the temporary folder is behind a link.
        let path = claude_switch_agent::sandbox::validate_extra_writable_folder(&path).unwrap();
        let mut st = AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        st.native_page.caches = vec![Cache { name: "Cargo builds", path }];
        let offered = |st: &AppState| {
            let rows = cache_rows(&st.native_page.caches, &st.config.native_agent.auto_writable);
            rows.iter().any(|r| r.id() == Some(AUTO_WRITABLE_CACHE))
        };
        assert!(owns(AUTO_WRITABLE_ADD) && owns(AUTO_WRITABLE_REMOVE) && owns(AUTO_WRITABLE_CACHE));
        assert!(offered(&st));
        apply(&mut st, AUTO_WRITABLE_CACHE, None);
        assert_eq!(st.config.native_agent.auto_writable.len(), 1);
        assert!(!offered(&st) && cache_rows(&st.native_page.caches, &st.config.native_agent.auto_writable).is_empty());
        // Nothing is offered where auto mode is not.
        assert!(rows_with_auto_offered(&st, false).iter().all(|r| r.id() != Some(AUTO_WRITABLE_CACHE)));
    }

    #[test]
    fn build_cache_rows_fit_their_page() {
        use claude_switch_agent::sandbox::caches::Cache;
        use mdshared_text::Bitmap;
        use mdshared_ui::gfx::{Face, Gfx, Painter, Rect};
        let shots = std::env::var_os("CS_SANDBOX_SHOTS").map(std::path::PathBuf::from);
        let caches = [
            ("Cargo builds", "D:\\cargo-build"),
            ("Cargo downloads from Git", "C:\\Users\\someone\\.cargo\\git"),
            ("npm downloads", "C:\\Users\\someone\\AppData\\Local\\npm-cache\\_cacache"),
        ];
        let caches = caches.map(|(name, path)| Cache { name, path: path.into() });
        let index = super::super::pages().iter().position(|(n, _)| *n == NATIVE_AGENT).unwrap();
        let mut gfx = Gfx::new();
        for dark in [true, false] {
            let mut st = AppState::new(crate::source::Source::Demo, Some(dark), Default::default());
            st.config.native_agent.auto_writable = vec!["D:\\other-cache".into()];
            let mut page = super::super::Settings::new(&st, index);
            st.native_page.caches = caches.to_vec();
            page.form = mdshared_ui::settings::Form::new(NATIVE_AGENT, rows_with_auto_offered(&st, true)).single_page();
            for (w, h) in [(760.0, 480.0), (1280.0, 800.0)] {
                let win = Rect::new(0.0, 0.0, w, h);
                let mut bmp = Bitmap::new(w as u32, h as u32);
                let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
                let mut anim = mdshared_ui::anim::Animator::new();
                anim.begin_frame(std::time::Instant::now());
                page.draw(&mut p, &st, win, 1.0, &mut anim);
                page.form.focus_row(AUTO_WRITABLE_CACHE + 2);
                page.draw(&mut p, &st, win, 1.0, &mut anim);
                for (row, item) in page.form.rows().iter().enumerate() {
                    let Row::Action { id, label, .. } = item else { continue };
                    if !(AUTO_WRITABLE_CACHE..AUTO_WRITABLE_CACHE + 3).contains(id) {
                        continue;
                    }
                    let room = page.form.control_rect(row).x - page.form.rect_of_row(row).x - 28.0;
                    assert!(p.measure(Face::Ui, 13.5, label) <= room, "{w}: {label}");
                }
                if let Some(dir) = &shots {
                    let theme = if dark { "dark" } else { "light" };
                    p.bmp.write_png(&dir.join(format!("build-caches-{theme}-{w}.png"))).unwrap();
                }
            }
        }
    }
}
