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
mod edit;
pub mod fetch;
mod glob;
pub use glob::walker_for;
mod grep;
mod loads;
pub mod question;
mod read;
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
    /// The session's rules: whether the tab is in auto mode, so Bash runs sandboxed.
    rules: Option<crate::rules::SharedRules>,
    /// Bash calls that ran unasked only because of auto mode, by call id: they run in the sandbox
    /// or not at all, even if auto mode was turned off between the decision and the run.
    sandboxed_calls: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Write and Edit calls a rule let run unasked, by call id: checked again just before they
    /// write, since a link made after the decision could lead out of the folder.
    folder_calls: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Folders the tools never read: Switch's settings folder, which holds the keys on Linux.
    pub private: Vec<PathBuf>,
    pub(crate) read_files: Option<Vec<PathBuf>>,
    /// What the tools may read although it is in a private folder: Switch's own global
    /// instructions and skills.
    pub(crate) readable: Vec<PathBuf>,
    /// Where a file of the project may lead to although it is outside the project: the global
    /// places the user chose ([`Context::with_places`]).
    places: Vec<PathBuf>,
    /// The model hears of the end of background work, so long calls move there (`Config::wake`).
    pub wake: bool,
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
            rules: None,
            sandboxed_calls: Arc::default(),
            folder_calls: Arc::default(),
            private: Vec::new(),
            read_files: None,
            readable: Vec::new(),
            places: Vec::new(),
            wake: false,
        }
    }

    pub fn with_wake(mut self, wake: bool) -> Context {
        self.wake = wake;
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

    pub fn with_rules(mut self, rules: crate::rules::SharedRules) -> Context {
        self.rules = Some(rules);
        self
    }

    /// The sandbox a Bash call runs in: the tab's in auto mode, unless the call asked to run
    /// outside it (and so was asked about). None outside auto mode, or where there is no sandbox.
    pub fn sandbox_for(
        &self,
        request_id: &str,
        input: &serde_json::Map<String, Value>,
    ) -> std::result::Result<Option<crate::sandbox::Sandbox>, String> {
        let required = self.sandboxed_calls.lock().unwrap().remove(request_id);
        let network = self.rules.as_ref().is_some_and(|r| r.read().unwrap().auto_network);
        if required {
            crate::sandbox::available()
                .map_err(|why| format!("This command was allowed for the sandbox only, and {why}"))?;
            return Ok(Some(crate::sandbox::Sandbox::for_folder(&self.cwd, network)));
        }
        let auto = self.rules.as_ref().is_some_and(|r| r.read().unwrap().auto);
        if !auto || bash::outside(&Value::Object(input.clone())) {
            return Ok(None);
        }
        #[cfg(windows)]
        crate::sandbox::available()?;
        #[cfg(not(windows))]
        if crate::sandbox::available().is_err() {
            return Ok(None);
        }
        Ok(Some(crate::sandbox::Sandbox::for_folder(&self.cwd, network)))
    }

    pub(crate) fn sandboxed_calls(&self) -> Arc<Mutex<std::collections::HashSet<String>>> {
        self.sandboxed_calls.clone()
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

    pub fn set_anchor(&self, anchor: Option<String>) {
        *self.anchor.lock().unwrap() = anchor;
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
        let Value::Object(schema) = crate::subagents::schema(models) else { unreachable!() };
        let at = self.definitions.iter().position(|t| t.name == bash::NAME).map_or(self.definitions.len(), |i| i + 1);
        self.definitions.insert(
            at,
            Tool::new(crate::subagents::NAME, crate::subagents::description(models, agents), Arc::new(schema)),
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

    /// Adds WebSearch, after WebFetch, when Settings choose a search provider (M5 L9).
    pub(crate) fn with_search(mut self, provider: Option<search::SearchProvider>) -> Tools {
        let Some(provider) = provider else { return self };
        if self.only.as_ref().is_some_and(|o| !o.iter().any(|n| n == search::NAME)) {
            return self;
        }
        let handler = search::WebSearch(provider);
        let Value::Object(schema) = handler.schema() else { unreachable!() };
        let at = self.definitions.iter().position(|t| t.name == fetch::NAME).map_or(self.definitions.len(), |i| i + 1);
        self.definitions.insert(at, Tool::new(search::NAME, handler.description(), Arc::new(schema)));
        self.handlers.push(Arc::new(handler));
        self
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
        self
    }

    pub fn context(&self) -> &Arc<Context> {
        &self.cx
    }

    pub fn names(&self) -> Vec<String> {
        self.definitions.iter().map(|t| t.name.to_string()).collect()
    }
}

#[async_trait]
impl ToolProvider<Loaded> for Tools {
    async fn tools(&self, _session: &Loaded) -> Result<Vec<Tool>> {
        let mut all = self.definitions.clone();
        if let Some(mcp) = &self.mcp {
            // The first call starts the servers; the list is the same from then on. A server keeps
            // its instructions when the first of its tools as listed is held back.
            mcp.start().await;
            let offered = |name: &str| {
                self.only.as_ref().is_none_or(|o| o.iter().any(|n| n == name))
                    && !self.without.iter().any(|n| n == name)
            };
            all.extend(mcp.tools(offered));
        }
        Ok(all)
    }

    async fn call(
        &self,
        session: &Loaded,
        request_id: &str,
        call: CallToolRequestParams,
        _emit: &Emitter,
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
            return Ok(match bash::run_in_step(&self.cx, request_id, &input, env_remove, Some(session)).await {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
            });
        }
        if call.name.starts_with(crate::mcp::PREFIX)
            && let Some(mcp) = &self.mcp
        {
            let shells = self.cx.wake.then_some(&self.cx.shells);
            return Ok(mcp.call(&call.name, call.arguments, request_id, shells, session).await);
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
            return Ok(match subagents.run(session.conversation(), request_id).await {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
            });
        }
        if call.name == "Write" || call.name == "Edit" {
            // The prompt whose turn this is: undo files the change under it.
            use oi_kit_agent::machine::MachineSession as _;
            let anchor = session.conversation().and_then(|c| {
                crate::shown::shown(c).into_iter().rev().find_map(|s| match s.kind {
                    crate::shown::ShownKind::Prompt(_) => s.message_id,
                    _ => None,
                })
            });
            self.cx.set_anchor(anchor);
        }
        let Some(handler) = self.handlers.iter().find(|h| h.name() == call.name).cloned() else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!("No tool named {}.", call.name))]));
        };
        let cx = self.cx.clone();
        let input = call.arguments.unwrap_or_default();
        if (call.name == "Write" || call.name == "Edit")
            && let Err(why) = cx.still_inside(request_id, &input)
        {
            return Ok(CallToolResult::error(vec![ContentBlock::text(why)]));
        }
        let output = if call.name == "BashOutput" {
            shells::BashOutput::read(&cx, &input, request_id, &mut session.reads())
        } else {
            let killed = if call.name == "KillShell" { string(&input, "shell_id").map(str::to_owned) } else { None };
            let output = tokio::task::spawn_blocking(move || handler.call(&cx, &input))
                .await
                .unwrap_or_else(|e| Err(format!("The tool failed: {e}")));
            if let Some(id) = killed
                && output.is_ok()
            {
                let mut reads = session.reads();
                let to = reads.offset(&id);
                reads.read(request_id, &id, to, true);
            }
            output
        };
        Ok(match output {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
        })
    }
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

#[cfg(test)]
mod sandbox_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_auto_does_not_fall_back_if_unavailable() {
        if crate::sandbox::available().is_err() {
            let mut rules = crate::rules::Rules::default();
            rules.auto = true;
            let cx = Context::new(std::env::temp_dir()).with_rules(rules.shared());
            assert!(cx.sandbox_for("unavailable", &serde_json::Map::new()).is_err());
        }
    }

    /// A call allowed only by auto mode runs in the sandbox even when auto mode was turned off
    /// before it ran (the window replaces the rules when Settings or a switch change).
    #[test]
    fn a_call_allowed_by_auto_mode_stays_sandboxed_or_does_not_run() {
        let rules = crate::rules::Rules::new(&[], &[], false).shared();
        let cx = Context::new(std::env::temp_dir()).with_rules(rules);
        cx.sandboxed_calls().lock().unwrap().insert("t1".into());
        let input = serde_json::Map::new();
        match crate::sandbox::available() {
            Ok(()) => assert!(cx.sandbox_for("t1", &input).unwrap().is_some()),
            Err(_) => assert!(cx.sandbox_for("t1", &input).is_err()),
        }
        assert!(cx.sandbox_for("t2", &input).unwrap().is_none(), "auto mode is off for other calls");
    }
}
