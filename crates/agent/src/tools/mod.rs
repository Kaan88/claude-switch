//! The agent's tools, under Claude Code's names and input shapes (docs/NATIVE-AGENT-PLAN.md,
//! section 5), so Switch's cards and its handover read their calls as they read Claude Code's.
//! One fixed list for the whole session: the gateway starts a fresh run when the list changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::operation::Emitter;
use oi_kit_agent::tool::ToolProvider;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, JsonObject, Tool};
use serde_json::Value;

use crate::store::Loaded;

pub mod bash;
mod capture;
mod capture_budget;
pub(crate) mod capture_space;
mod edit;
pub mod fetch;
mod git_ssh;
mod glob;
pub use glob::walker_for;
mod grep;
mod loads;
pub mod question;
mod read;
pub(crate) mod read_media;
pub(crate) mod recall;
pub mod search;
pub mod shells;
mod todo;
mod write;

pub use edit::Edit;
pub use fetch::WebFetch;
pub use glob::Glob;
pub use grep::Grep;
pub use loads::{Folders, Open, Text};
pub use read::Read;
pub use search::{SearchKind, SearchProvider, WebSearch};
pub use todo::TodoWrite;
pub use write::Write;
pub(crate) use write::write_atomic;

/// Output of one call. `Err` is shown to the model as the call's error.
pub type Output = std::result::Result<String, String>;

/// What the tools of one session share: the folder, and what was read (for Write and Edit).
pub struct Context {
    pub cwd: PathBuf,
    read: Mutex<HashMap<PathBuf, Stamp>>,
    /// Background shells: they end with the session.
    pub shells: Arc<shells::Shells>,
    /// Where Write and Edit keep files as they were, for undo; none in a bare context.
    undo: Option<Arc<crate::undo::Undo>>,
    /// The prompt whose turn the tools run in (its message id).
    anchor: Mutex<Option<String>>,
    parent_anchor: Mutex<Option<String>>,
    /// When this context belongs to a subagent sharing its parent's `shells` ledger, holds the
    /// parent Task call id and launch identity that started (or resumed) this subagent.
    child_call: Mutex<Option<(String, Option<String>)>>,
    /// Stable session id of the session that owns this tool context (parent or child).
    session_id: String,
    /// True when this tool context belongs to a subagent; restricts shell access to own entries.
    child: bool,
    pub(crate) bash_approvals: Option<Arc<Mutex<crate::bash_approval::Approvals>>>,
    pub(crate) bash_rules: Option<crate::rules::SharedRules>,
    /// Write and Edit calls a rule let run unasked, by call id: checked again just before they
    /// write, since a link made after the decision could lead out of the folder.
    folder_calls: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Folders the tools never read: Switch's settings folder, which holds the keys on Linux.
    pub private: Vec<PathBuf>,
    capture_space: capture_space::CaptureSpace,
    pub(crate) command_output: crate::redact::CommandOutput,
    pub(crate) read_files: Option<Vec<PathBuf>>,
    /// What the tools may read although it is in a private folder: Switch's own global
    /// instructions and skills.
    pub(crate) readable: Vec<PathBuf>,
    /// Where a file of the project may lead to although it is outside the project: the global
    /// places the user chose ([`Context::with_places`]).
    places: Vec<PathBuf>,
    /// The model hears of the end of background work, so long calls move there (`Config::wake`).
    pub wake: bool,
    read_images: bool,
    #[cfg(feature = "fake")]
    pdf_test_worker: Option<&'static str>,
    #[cfg(test)]
    pub(crate) capture_root: Option<PathBuf>,
}

/// A file as it was when read: its size and modification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    pub fn of(path: &Path) -> Option<Stamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(Stamp { len: m.len(), modified: m.modified().ok() })
    }
}

/// Whether `path`, taken as it is, is in a `private` folder and not under a `readable` path of it.
pub(crate) fn barred(private: &[PathBuf], readable: &[PathBuf], path: &Path) -> bool {
    let up = path.components().any(|c| c == std::path::Component::ParentDir);
    private.iter().any(|p| path.starts_with(p)) && (up || !readable.iter().any(|r| path.starts_with(r)))
}

impl Context {
    pub fn new(cwd: PathBuf) -> Context {
        Context {
            cwd,
            read: Mutex::default(),
            shells: Arc::default(),
            undo: None,
            anchor: Mutex::default(),
            parent_anchor: Mutex::default(),
            child_call: Mutex::default(),
            session_id: String::new(),
            child: false,
            bash_approvals: None,
            bash_rules: None,
            folder_calls: Arc::default(),
            private: Vec::new(),
            capture_space: capture_space::CaptureSpace::new(&[uuid::Uuid::new_v4()]),
            command_output: Default::default(),
            read_files: None,
            readable: Vec::new(),
            places: Vec::new(),
            wake: false,
            read_images: false,
            #[cfg(feature = "fake")]
            pdf_test_worker: None,
            #[cfg(test)]
            capture_root: None,
        }
    }

    pub fn with_wake(mut self, wake: bool) -> Context {
        self.wake = wake;
        self
    }

    pub(crate) fn with_child_shells(
        mut self,
        shells: Arc<shells::Shells>,
        call: String,
        launch: Option<String>,
    ) -> Context {
        self.shells = shells;
        *self.child_call.lock().unwrap() = Some((call, launch));
        self
    }

    pub(crate) fn set_child_call(&self, call: String, launch: Option<String>) {
        *self.child_call.lock().unwrap() = Some((call, launch));
    }

    pub(crate) fn child_call(&self) -> Option<(String, Option<String>)> {
        self.child_call.lock().unwrap().clone()
    }

    pub(crate) fn with_session_id(mut self, session_id: String, child: bool) -> Context {
        self.session_id = session_id;
        self.child = child;
        self
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Filter for shell ledger queries: `None` on a parent (sees all entries including children),
    /// `Some(child_session_id)` on a subagent (sees and ends only entries it started itself).
    pub(crate) fn shell_owner_filter(&self) -> Option<&str> {
        self.child.then_some(self.session_id.as_str())
    }

    pub(crate) fn with_capture_scope(mut self, scope: &[uuid::Uuid]) -> Context {
        self.capture_space = capture_space::CaptureSpace::new(scope);
        self
    }

    #[cfg(feature = "fake")]
    pub fn with_pdf_test_worker(mut self, worker: &'static str) -> Context {
        self.pdf_test_worker = Some(worker);
        self
    }

    pub(crate) fn with_read_images(mut self, supported: bool) -> Context {
        self.read_images = supported;
        self
    }

    /// Folders the tools never read, as given and as the system resolves them.
    pub fn with_private(mut self, folders: &[PathBuf]) -> Context {
        for f in folders {
            self.private.push(f.clone());
            if let Ok(real) = std::fs::canonicalize(f) {
                self.private.push(real);
            }
        }
        self
    }

    /// Lets the tools read the global instructions and the skills in Switch's settings folder
    /// `own`. A link there that leads to another file of the folder stays private.
    pub fn with_own(mut self, own: Option<&Path>) -> Context {
        use crate::instructions::{OWN_FILE, OWN_SKILLS};
        for dir in own.into_iter().flat_map(|d| [Some(d.to_path_buf()), std::fs::canonicalize(d).ok()]).flatten() {
            self.readable.extend([dir.join(OWN_FILE), dir.join(OWN_SKILLS)]);
        }
        self
    }

    /// Whether `path` is in one of the private folders, links resolved where it exists.
    pub fn is_private(&self, path: &Path) -> bool {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        [real.as_path(), path].iter().any(|p| barred(&self.private, &self.readable, p))
    }

    pub(crate) fn require_bash_approval(mut self) -> Self {
        self.bash_approvals = Some(Arc::default());
        self
    }

    pub(crate) fn bash_execution(
        &self,
        request_id: &str,
        input: &JsonObject,
    ) -> std::result::Result<(PathBuf, Option<crate::sandbox::Sandbox>), String> {
        let Some(approvals) = &self.bash_approvals else { return Ok((self.cwd.clone(), None)) };
        let rules = self.bash_rules.as_ref().map(|rules| rules.read().unwrap());
        let scope = approvals.lock().unwrap().ready.remove(request_id).ok_or("This command needs a fresh approval.")?;
        let scope = match scope {
            crate::bash_approval::Ready::ByAnswer(scope) => scope,
            crate::bash_approval::Ready::ByRule(scope) => match &rules {
                Some(rules) => scope.tighten(rules),
                None => scope,
            },
        };
        scope.execution(&self.cwd, &Value::Object(input.clone()))
    }

    pub(crate) fn folder_calls(&self) -> Arc<Mutex<std::collections::HashSet<String>>> {
        self.folder_calls.clone()
    }

    /// For a Write or Edit a rule let run unasked: whether its path is still inside the folder.
    pub(crate) fn still_inside(&self, request_id: &str, input: &serde_json::Map<String, Value>) -> Output {
        if !self.folder_calls.lock().unwrap().remove(request_id) {
            return Ok(String::new());
        }
        let path = string(input, "file_path").unwrap_or_default();
        match crate::rules::inside(&self.cwd, path) {
            Some(_) => Ok(String::new()),
            None => Err(format!(
                "{path} now leads outside the working folder (a link changed after it was allowed), so it was \
                 not written. Ask again with a path inside the folder."
            )),
        }
    }

    pub fn with_undo(mut self, undo: Arc<crate::undo::Undo>) -> Context {
        self.undo = Some(undo);
        self
    }

    pub(crate) fn with_parent_undo(mut self, undo: Arc<crate::undo::Undo>, anchor: String) -> Context {
        self.undo = Some(undo);
        self.parent_anchor = Mutex::new(Some(anchor));
        self
    }

    pub(crate) fn resume_on(&self, anchor: Option<String>) {
        *self.parent_anchor.lock().unwrap() = anchor;
    }

    pub fn set_anchor(&self, anchor: Option<String>) {
        *self.anchor.lock().unwrap() = self.parent_anchor.lock().unwrap().clone().or(anchor);
    }

    /// Before Write or Edit changes `path`: undo keeps the file as it is.
    pub fn before_change(&self, path: &Path) -> std::result::Result<(), String> {
        let anchor = self.anchor.lock().unwrap().clone();
        match (&self.undo, anchor) {
            (Some(undo), Some(anchor)) => undo.before_change(&anchor, path),
            _ => Ok(()),
        }
    }

    /// After Write or Edit changed `path`.
    pub fn after_change(&self, path: &Path) {
        let anchor = self.anchor.lock().unwrap().clone();
        if let (Some(undo), Some(anchor)) = (&self.undo, anchor) {
            undo.after_change(&anchor, path);
        }
    }

    /// An absolute path, or one taken from the tab's folder.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let p = Path::new(path);
        if p.is_absolute() { p.to_path_buf() } else { self.cwd.join(p) }
    }

    pub fn note_read(&self, path: &Path) {
        if let Some(stamp) = Stamp::of(path) {
            self.read.lock().unwrap().insert(path.to_path_buf(), stamp);
        }
    }

    /// The stamp recorded when the file was last read, if it was.
    pub fn read_stamp(&self, path: &Path) -> Option<Stamp> {
        self.read.lock().unwrap().get(path).copied()
    }
}

/// One tool: its definition and what a call does. Calls that block run on the blocking pool.
pub trait Handler: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    /// The JSON schema of the input. The same text on every request.
    fn schema(&self) -> Value;
    fn call(&self, cx: &Context, input: &JsonObject) -> Output;

    fn content(&self, cx: &Context, input: &JsonObject) -> std::result::Result<Vec<ContentBlock>, String> {
        self.call(cx, input).map(|text| vec![ContentBlock::text(text)])
    }
}

#[derive(Clone)]
struct ActiveSearch {
    provider: search::SearchProvider,
    tool: Tool,
    handler: Arc<dyn Handler>,
}

/// Versioned snapshot of the live-reconfigurable tools (MCP servers and WebSearch) offered to the
/// model for a single inference request.
#[derive(Clone, Default)]
struct OfferedSnapshot {
    version: u64,
    mcp: Vec<crate::mcp::OfferedServer>,
    search: Option<ActiveSearch>,
}

#[derive(Clone)]
enum BoundCall {
    Mcp(Option<crate::mcp::OfferedServer>),
    Search(Option<ActiveSearch>),
}

/// The tools as an oi-kit tool provider.
pub struct Tools {
    pub(crate) cx: Arc<Context>,
    mcp: Option<Arc<crate::mcp::Mcp>>,
    /// An agent file's tool list, which MCP tools are held to as well.
    only: Option<Vec<String>>,
    /// Tools not offered, MCP ones included (`Config::tools_without`).
    without: Vec<String>,
    /// The skills the Skill tool loads; none: no Skill tool.
    skills: Vec<crate::skills::SkillFile>,
    subagents: Option<Arc<crate::subagents::Subagents>>,
    /// Every key the session used, shared with it: what SessionHistory returns hides them.
    history_redactor: Arc<Mutex<crate::redact::Redactor>>,
    handlers: Vec<Arc<dyn Handler>>,
    /// Whether Bash is offered, and the variables its commands run without.
    shell: Option<Vec<String>>,
    /// Live WebSearch provider, updated from Settings on the next request without disturbing the
    /// tool list when unchanged.
    search: Mutex<Option<ActiveSearch>>,
    /// Versioned tool snapshot captured right before each inference request.
    offered: Mutex<OfferedSnapshot>,
    /// Monotonic counter of offered snapshots on this tool provider.
    snapshot_version: std::sync::atomic::AtomicU64,
    /// Per-call binding recorded at approval time so execution runs on the exact server or search
    /// provider the model was offered, even if Settings changes while an approval waits.
    bound_calls: Mutex<std::collections::HashMap<String, BoundCall>>,
    definitions: Vec<Tool>,
}

/// The tools that change something, and so ask first (docs/NATIVE-AGENT-PLAN.md, section 5).
pub const ASKING: [&str; 6] = ["Write", "Edit", bash::NAME, question::NAME, fetch::NAME, search::NAME];

impl Tools {
    pub fn new(cx: Arc<Context>, handlers: Vec<Arc<dyn Handler>>, shell: Option<Vec<String>>) -> Tools {
        let mut definitions: Vec<Tool> = handlers
            .iter()
            .map(|h| {
                let Value::Object(schema) = h.schema() else { panic!("{} schema is an object", h.name()) };
                Tool::new(h.name(), h.description(), Arc::new(schema))
            })
            .collect();
        if shell.is_some() {
            let Value::Object(schema) = bash::schema(cx.wake) else { unreachable!() };
            definitions
                .insert(3.min(definitions.len()), Tool::new(bash::NAME, bash::description(cx.wake), Arc::new(schema)));
        }
        Tools {
            cx,
            handlers,
            shell,
            search: Mutex::default(),
            offered: Mutex::default(),
            snapshot_version: std::sync::atomic::AtomicU64::new(0),
            bound_calls: Mutex::default(),
            definitions,
            subagents: None,
            history_redactor: Default::default(),
            mcp: None,
            only: None,
            without: Vec::new(),
            skills: Vec::new(),
        }
    }

    /// The read-only tools (N3).
    pub fn reading(cx: Arc<Context>) -> Tools {
        Tools::new(cx, vec![Arc::new(read::Read), Arc::new(grep::Grep), Arc::new(glob::Glob)], None)
    }

    /// All seven, in Claude Code's order: Read, Write, Edit, Bash, Grep, Glob, TodoWrite. `env_remove` are the
    /// variables commands run without (Switch's sanitized shell environment).
    pub fn all(cx: Arc<Context>, env_remove: Vec<String>) -> Tools {
        Tools::new(
            cx,
            vec![
                Arc::new(read::Read),
                Arc::new(write::Write),
                Arc::new(edit::Edit),
                Arc::new(grep::Grep),
                Arc::new(glob::Glob),
                Arc::new(fetch::WebFetch),
                Arc::new(todo::TodoWrite),
                Arc::new(question::AskUserQuestion),
                Arc::new(shells::BashOutput),
                Arc::new(shells::KillShell),
            ],
            Some(env_remove),
        )
    }

    pub(crate) fn with_history(mut self, used: Arc<Mutex<crate::redact::Redactor>>) -> Self {
        self.history_redactor = used;
        let Value::Object(schema) = recall::schema() else { unreachable!() };
        self.definitions.push(Tool::new(recall::NAME, recall::DESCRIPTION, Arc::new(schema)));
        self
    }

    /// Keeps only the tools named in `names` (an agent file's list).
    pub(crate) fn only(mut self, names: &[String]) -> Tools {
        let keep = |n: &str| names.iter().any(|x| x == n);
        self.definitions.retain(|t| keep(&t.name));
        self.handlers.retain(|h| keep(h.name()));
        if !keep(bash::NAME) {
            self.shell = None;
        }
        self.only = Some(names.to_vec());
        self
    }

    /// Adds the Task tool, after Bash: its subagents run with `subagents`.
    pub(crate) fn with_subagents(
        mut self,
        subagents: Arc<crate::subagents::Subagents>,
        models: &[String],
        agents: &[crate::agents::AgentFile],
    ) -> Tools {
        let Value::Object(schema) = crate::subagents::schema(models, self.cx.wake) else { unreachable!() };
        let at = self.definitions.iter().position(|t| t.name == bash::NAME).map_or(self.definitions.len(), |i| i + 1);
        self.definitions.insert(
            at,
            Tool::new(
                crate::subagents::NAME,
                crate::subagents::description(models, agents, self.cx.wake),
                Arc::new(schema),
            ),
        );
        self.subagents = Some(subagents);
        self
    }

    /// Adds the Skill tool, after the session's own tools, when there are skills (M5 L6).
    pub(crate) fn with_skills(mut self, skills: Vec<crate::skills::SkillFile>) -> Tools {
        if skills.is_empty() || self.only.as_ref().is_some_and(|o| !o.iter().any(|n| n == crate::skills::NAME)) {
            return self;
        }
        let Value::Object(schema) = crate::skills::schema(&skills) else { unreachable!() };
        self.definitions.push(Tool::new(crate::skills::NAME, crate::skills::description(&skills), Arc::new(schema)));
        self.skills = skills;
        self
    }

    pub(crate) fn skills(&self) -> &[crate::skills::SkillFile] {
        &self.skills
    }

    fn search_allowed(&self) -> bool {
        self.only.as_ref().is_none_or(|o| o.iter().any(|n| n == search::NAME))
            && !self.without.iter().any(|n| n == search::NAME)
    }

    /// Adds WebSearch, after WebFetch, when Settings choose a search provider (M5 L9).
    pub(crate) fn with_search(self, provider: Option<search::SearchProvider>) -> Tools {
        self.set_search(provider);
        self
    }

    /// Updates WebSearch for the next request. Returns `false` when unchanged so the tool list
    /// stays identical and the prompt cache holds.
    pub(crate) fn set_search(&self, provider: Option<search::SearchProvider>) -> bool {
        let provider = provider.filter(|_| self.search_allowed());
        let mut slot = self.search.lock().unwrap();
        if slot.as_ref().map(|s| &s.provider) == provider.as_ref() {
            return false;
        }
        *slot = provider.map(|provider| {
            let handler: Arc<dyn Handler> = Arc::new(search::WebSearch(provider.clone()));
            let Value::Object(schema) = handler.schema() else { unreachable!("WebSearch schema is an object") };
            let tool = Tool::new(search::NAME, handler.description(), Arc::new(schema));
            ActiveSearch { provider, tool, handler }
        });
        true
    }

    fn base_definitions_with(&self, search: Option<&ActiveSearch>) -> Vec<Tool> {
        let mut all = self.definitions.clone();
        if self.search_allowed()
            && let Some(active) = search
        {
            let at = all.iter().position(|t| t.name == fetch::NAME).map_or(all.len(), |i| i + 1);
            all.insert(at, active.tool.clone());
        }
        all
    }

    fn base_definitions(&self) -> Vec<Tool> {
        let search = self.search.lock().unwrap().clone();
        self.base_definitions_with(search.as_ref())
    }

    /// Binds `call_id` to the exact MCP server or WebSearch provider that was offered to the model
    /// in the inference that produced it, and returns `true` only when the call is an MCP quiet
    /// tool whose server spec has NOT changed since it was offered.
    pub(crate) fn bind_and_check_quiet(&self, call_id: &str, call_name: &str) -> bool {
        let snap = self.offered.lock().unwrap().clone();
        if call_name == search::NAME {
            let search = if snap.version > 0 { snap.search } else { self.search.lock().unwrap().clone() };
            self.bound_calls.lock().unwrap().insert(call_id.to_owned(), BoundCall::Search(search));
            return false;
        }
        if call_name.starts_with(crate::mcp::PREFIX) {
            let Some(mcp) = &self.mcp else {
                return false;
            };
            let offered = if snap.version > 0 {
                snap.mcp.into_iter().find(|s| s.tool_name(call_name).is_some())
            } else {
                mcp.snapshot().into_iter().find(|s| s.tool_name(call_name).is_some())
            };
            let quiet =
                offered.as_ref().is_some_and(|s| s.is_quiet(call_name) && mcp.is_current(s.generation, &s.spec));
            self.bound_calls.lock().unwrap().insert(call_id.to_owned(), BoundCall::Mcp(offered));
            return quiet;
        }
        false
    }

    /// `(server_name, server_fingerprint)` pairs for the currently offered (or active) MCP
    /// servers that have not changed since they were offered, used to verify persisted MCP grants.
    pub(crate) fn active_server_fingerprints(&self) -> Option<Vec<(String, String)>> {
        let mcp = self.mcp.as_ref()?;
        let snap = self.offered.lock().unwrap().clone();
        let list = if snap.version > 0 { snap.mcp } else { mcp.snapshot() };
        Some(
            list.into_iter()
                .filter(|s| mcp.is_current(s.generation, &s.spec))
                .map(|s| (s.spec.name.clone(), s.spec.fingerprint()))
                .collect(),
        )
    }

    /// Adds the MCP servers' tools, which come after the session's own.
    pub(crate) fn with_mcp(mut self, mcp: Arc<crate::mcp::Mcp>) -> Tools {
        self.mcp = Some(mcp);
        self
    }

    /// Takes the tools named in `names` away. Called last, so it holds for every tool.
    pub(crate) fn without(mut self, names: &[String]) -> Tools {
        self.definitions.retain(|t| !names.iter().any(|n| *n == t.name));
        self.without = names.to_vec();
        if !self.search_allowed() {
            *self.search.lock().unwrap() = None;
        }
        self
    }

    pub fn context(&self) -> &Arc<Context> {
        &self.cx
    }

    pub fn names(&self) -> Vec<String> {
        self.base_definitions().into_iter().map(|t| t.name.to_string()).collect()
    }
}

#[async_trait]
impl ToolProvider<Loaded> for Tools {
    async fn tools(&self, _session: &Loaded) -> Result<Vec<Tool>> {
        if let Some(mcp) = &self.mcp {
            // Starts any pending servers; already-started servers and unchanged settings leave
            // the tool list identical from turn to turn. A server keeps its instructions when the
            // first of its tools as listed is held back.
            mcp.start().await;
        }
        let search = if self.search_allowed() { self.search.lock().unwrap().clone() } else { None };
        let mcp_snap = self.mcp.as_ref().map(|m| m.snapshot()).unwrap_or_default();
        let version = self.snapshot_version.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        *self.offered.lock().unwrap() = OfferedSnapshot { version, mcp: mcp_snap.clone(), search: search.clone() };
        let mut all = self.base_definitions_with(search.as_ref());
        if self.mcp.is_some() {
            let offered = |name: &str| {
                self.only.as_ref().is_none_or(|o| o.iter().any(|n| n == name))
                    && !self.without.iter().any(|n| n == name)
            };
            all.extend(crate::mcp::Mcp::offered_tools(&mcp_snap, offered));
        }
        Ok(all)
    }

    async fn call(
        &self,
        session: &Loaded,
        request_id: &str,
        call: CallToolRequestParams,
        emit: &Emitter,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        if call.name == recall::NAME && self.definitions.iter().any(|t| t.name == recall::NAME) {
            use oi_kit_agent::machine::MachineSession as _;
            let input = call.arguments.unwrap_or_default();
            let child = input.get("task").and_then(Value::as_str).and_then(|id| self.subagents.as_ref()?.history(id));
            let source = if input.contains_key("task") { child.as_ref() } else { session.conversation() };
            return Ok(
                match source
                    .ok_or_else(|| "No such Task in this session.".to_owned())
                    .and_then(|c| recall::read(c, &input, &self.history_redactor.lock().unwrap()))
                {
                    Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                    Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
                },
            );
        }
        if call.name == bash::NAME
            && let Some(env_remove) = &self.shell
        {
            let input = call.arguments.unwrap_or_default();
            return Ok(
                match bash::run_in_step(
                    &self.cx,
                    request_id,
                    &input,
                    env_remove,
                    Some(session),
                    Some(emit.cancel_token()),
                )
                .await
                {
                    Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                    Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
                },
            );
        }
        if call.name.starts_with(crate::mcp::PREFIX)
            && let Some(mcp) = &self.mcp
        {
            let shells = self.cx.wake.then_some(&self.cx.shells);
            let bound = self.bound_calls.lock().unwrap().remove(request_id);
            return Ok(match bound {
                Some(BoundCall::Mcp(Some(server))) => {
                    mcp.call_bound(&server, &call.name, call.arguments, request_id, shells, session).await
                }
                Some(BoundCall::Mcp(None)) => {
                    CallToolResult::error(vec![ContentBlock::text(format!("No MCP tool named {}.", call.name))])
                }
                _ => {
                    let snap = self.offered.lock().unwrap().clone();
                    if snap.version > 0 {
                        match snap.mcp.into_iter().find(|s| s.tool_name(&call.name).is_some()) {
                            Some(server) => {
                                mcp.call_bound(&server, &call.name, call.arguments, request_id, shells, session).await
                            }
                            None => CallToolResult::error(vec![ContentBlock::text(format!(
                                "No MCP tool named {}.",
                                call.name
                            ))]),
                        }
                    } else {
                        mcp.call(&call.name, call.arguments, request_id, shells, session).await
                    }
                }
            });
        }
        if call.name == crate::skills::NAME && !self.skills.is_empty() {
            let input = call.arguments.unwrap_or_default();
            return Ok(match crate::skills::run(&self.cx, &self.skills, &input) {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
            });
        }
        if call.name == crate::subagents::NAME
            && let Some(subagents) = &self.subagents
        {
            use oi_kit_agent::machine::MachineSession as _;
            let conversation = session.conversation();
            return Ok(
                match subagents.run(conversation, request_id, last_prompt(conversation), emit.cancel_token()).await {
                    Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                    Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
                },
            );
        }
        if call.name == "Write" || call.name == "Edit" {
            // The prompt whose turn this is: undo files the change under it.
            use oi_kit_agent::machine::MachineSession as _;
            self.cx.set_anchor(last_prompt(session.conversation()));
        }
        let handler = if call.name == search::NAME && self.search_allowed() {
            match self.bound_calls.lock().unwrap().remove(request_id) {
                Some(BoundCall::Search(active)) => active.map(|s| s.handler),
                _ => {
                    let snap = self.offered.lock().unwrap().clone();
                    if snap.version > 0 {
                        snap.search.map(|s| s.handler)
                    } else {
                        self.search.lock().unwrap().as_ref().map(|s| s.handler.clone())
                    }
                }
            }
        } else {
            self.handlers.iter().find(|h| h.name() == call.name).cloned()
        };
        let Some(handler) = handler else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!("No tool named {}.", call.name))]));
        };
        let cx = self.cx.clone();
        let input = call.arguments.unwrap_or_default();
        if (call.name == "Write" || call.name == "Edit")
            && let Err(why) = cx.still_inside(request_id, &input)
        {
            return Ok(CallToolResult::error(vec![ContentBlock::text(why)]));
        }
        if call.name == "BashOutput" {
            let result = shells::BashOutput::read(&cx, &input, request_id, &mut session.reads());
            return Ok(match result {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
            });
        }
        let killed = if call.name == "KillShell" { string(&input, "shell_id").map(str::to_owned) } else { None };
        let edit = matches!(call.name.as_ref(), "Write" | "Edit");
        let cancel = emit.cancel_token().clone();
        let output = tokio::task::spawn_blocking(move || {
            let _edit = if edit { cx.undo.as_ref().map(|undo| undo.edits.lock().unwrap()) } else { None };
            if cancel.is_cancelled() {
                return Err("The tool was stopped before it ran.".into());
            }
            handler.content(&cx, &input)
        })
        .await
        .unwrap_or_else(|e| Err(format!("The tool failed: {e}")));
        if let Some(id) = killed
            && output.is_ok()
        {
            let mut reads = session.reads();
            let to = reads.offset(&id);
            reads.read(request_id, &id, to, true);
        }
        Ok(match output {
            Ok(content) => CallToolResult::success(content),
            Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
        })
    }
}

fn last_prompt(conversation: Option<&oi_kit_provider_types::conversation::Conversation>) -> Option<String> {
    crate::shown::shown(conversation?).into_iter().rev().find_map(|s| match s.kind {
        crate::shown::ShownKind::Prompt(_) => s.message_id,
        _ => None,
    })
}

/// A string field of the input.
pub fn string<'a>(input: &'a JsonObject, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// A whole-number field of the input; models send numbers as strings now and then.
pub fn number(input: &JsonObject, key: &str) -> Option<u64> {
    match input.get(key)? {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn flag(input: &JsonObject, key: &str) -> Option<bool> {
    match input.get(key)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Cuts text to `max` characters, saying how much was left out.
pub fn cap(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let dropped = text.len() - end;
    text.truncate(end);
    text.push_str(&format!("\n\n[Output cut: {dropped} more bytes not shown]"));
    text
}

/// A path as shown to the model: with the system's separators.
pub fn shown(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(all(test, windows))]
mod sandbox_tests {
    use super::*;

    #[test]
    fn windows_auto_does_not_fall_back_if_unavailable() {
        if crate::sandbox::available().is_err() {
            let mut rules = crate::rules::Rules::default();
            rules.auto = true;
            let cx = Context::new(std::env::temp_dir()).require_bash_approval();
            let input = serde_json::json!({"command": "echo test"});
            let scope = crate::bash_approval::Scope::new(&cx.cwd, &rules, &input).unwrap();
            cx.bash_approvals
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .ready
                .insert("unavailable".into(), crate::bash_approval::Ready::ByAnswer(scope));
            assert!(cx.bash_execution("unavailable", input.as_object().unwrap()).is_err());
        }
    }
}
