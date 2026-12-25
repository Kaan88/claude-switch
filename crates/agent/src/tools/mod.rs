//! The agent's tools, under Claude Code's names and input shapes (docs/NATIVE-AGENT-PLAN.md,
//! section 5), so Switch's cards and its handover read their calls as they read Claude Code's.
//! One fixed list for the whole session: the gateway starts a fresh run when the list changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::operation::Emitter;
use oi_kit_agent::tool::ToolProvider;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, JsonObject, Tool};
use serde_json::Value;

use crate::panics::{Held as _, Mutex};
use crate::store::Loaded;

pub mod bash;
pub(crate) mod capture;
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
pub mod research;
pub(crate) mod sandbox_budget;
pub mod search;
pub mod shells;
mod sleeping;
mod todo;
mod write;

pub use edit::Edit;
pub use fetch::WebFetch;
pub use glob::Glob;
pub use grep::Grep;
pub use loads::{Folders, Open, Text};
pub use read::Read;
pub use research::WebResearch;
pub use search::{SearchKind, SearchProvider, WebSearch};
pub use todo::TodoWrite;
pub use write::Write;
pub(crate) use write::{write_atomic, write_atomic_if};

/// Output of one call. `Err` is shown to the model as the call's error.
pub type Output = std::result::Result<String, String>;

/// What the tools of one session share: the folder, and what was read (for Write and Edit).
pub struct Context {
    pub cwd: PathBuf,
    read: Mutex<HashMap<PathBuf, Stamp>>,
    /// Background shells: they end with the session.
    pub shells: Arc<shells::Shells>,
    /// Where Write and Edit keep files as they were, for undo; none in a bare context.
    pub(crate) undo: Option<Arc<crate::undo::Undo>>,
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
    /// A subagent that has `BashOutput` and so can wait for its background commands. Known once its
    /// tools are ([`Tools::settled`]).
    can_wait: std::sync::atomic::AtomicBool,
    pub(crate) bash_approvals: Option<Arc<std::sync::Mutex<crate::bash_approval::Approvals>>>,
    pub(crate) bash_rules: Option<crate::rules::SharedRules>,
    /// Write and Edit calls a rule let run unasked, by call id: checked again just before they
    /// write, since a link made after the decision could lead out of the folder.
    folder_calls: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Read/Grep/Glob calls explicitly approved by the user after a private/.env prompt,
    /// bound to the resolved path that was approved.
    approved_reads: Arc<Mutex<HashMap<String, PathBuf>>>,
    /// Where the path of each Write and Edit call led when it was decided on, by call id: an answer
    /// is for that file.
    asked_targets: Mutex<HashMap<String, PathBuf>>,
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
    /// Nobody is available to answer approval prompts (headless mode).
    pub unattended: bool,
    pub(crate) read_images: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "fake")]
    pdf_test_worker: Option<&'static str>,
    #[cfg(test)]
    pub(crate) capture_root: Option<PathBuf>,
}

/// A file as it was when read: its size and modification time, and what it held, since a save may
/// leave both as they were.
#[derive(Debug, Clone, Copy)]
pub struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    held: Option<crate::undo::Sum>,
}

impl Stamp {
    /// Of a file whose content is not looked at.
    pub fn of(path: &Path) -> Option<Stamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(Stamp { len: m.len(), modified: m.modified().ok(), held: None })
    }

    /// Whether `now` has the same size and time.
    pub(crate) fn like(&self, now: Option<Stamp>) -> bool {
        now.is_some_and(|now| (self.len, self.modified) == (now.len, now.modified))
    }

    /// Whether these bytes are the ones that were read.
    pub(crate) fn held(&self, bytes: &[u8]) -> bool {
        self.held == Some(crate::undo::Sum::of_bytes(bytes))
    }
}

/// Whether `path`, taken as it is, is in a `private` folder and not under a `readable` path of it.
pub(crate) fn barred(private: &[PathBuf], readable: &[PathBuf], path: &Path) -> bool {
    let up = path.components().any(|c| c == std::path::Component::ParentDir);
    let clean = crate::path_policy::strip_verbatim(path.to_path_buf());
    let in_private = private.iter().any(|p| {
        let cp = crate::path_policy::strip_verbatim(p.clone());
        crate::path_policy::path_contains(&cp, &clean)
    });
    if !in_private {
        return false;
    }
    if up {
        return true;
    }
    !readable.iter().any(|r| {
        let cr = crate::path_policy::strip_verbatim(r.clone());
        crate::path_policy::path_contains(&cr, &clean)
    })
}

/// Authorized Bash execution grant kept through slot acquisition and preparation so effective
/// permissions can be re-checked right at launch commitment time (B6).
#[derive(Debug)]
pub(crate) struct BashExecutionGrant {
    pub(crate) cwd: PathBuf,
    pub(crate) sandbox: Option<crate::sandbox::Sandbox>,
    scope: Option<(crate::bash_approval::Scope, bool)>,
    /// The user saw an incomplete-scan warning on this call's card.
    accepted_incomplete: bool,
}

impl Context {
    fn planning(&self) -> bool {
        self.bash_rules.as_ref().is_some_and(|rules| rules.read().unwrap().plan)
    }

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
            can_wait: Default::default(),
            bash_approvals: None,
            bash_rules: None,
            folder_calls: Arc::default(),
            approved_reads: Arc::default(),
            asked_targets: Mutex::default(),
            private: Vec::new(),
            capture_space: capture_space::CaptureSpace::new(&[uuid::Uuid::new_v4()]),
            command_output: Default::default(),
            read_files: None,
            readable: Vec::new(),
            places: Vec::new(),
            wake: false,
            unattended: false,
            read_images: Arc::default(),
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

    pub fn with_unattended(mut self, unattended: bool) -> Context {
        self.unattended = unattended;
        self
    }

    /// Records a sandbox refusal for `(cwd, command)` in the current turn; returns `true` if
    /// an equivalent refusal was already recorded.
    pub(crate) fn record_sandbox_refusal(&self, cwd: &Path, command: &str) -> bool {
        self.bash_approvals.as_ref().is_some_and(|a| a.held().record_refusal(cwd, command))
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

    /// Whether this is a subagent that can wait with `BashOutput`.
    pub(crate) fn can_wait(&self) -> bool {
        self.can_wait.load(std::sync::atomic::Ordering::Acquire)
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

    pub(crate) fn with_read_images(mut self, supported: Arc<std::sync::atomic::AtomicBool>) -> Context {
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

    /// Whether `path` is in Switch's configured settings/private folders (`self.private`),
    /// respecting `self.readable` (`own/AGENTS.md` and `own/skills`).
    pub fn is_settings_private(&self, path: &Path) -> bool {
        let real = crate::path_policy::resolve_path(&self.cwd, path);
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        [real.as_path(), canon.as_path(), path].iter().any(|p| barred(&self.private, &self.readable, p))
    }

    /// Why a file tool may not touch Switch's settings folder, which holds its keys, whatever the
    /// mode or the user's answer; `None` for every other call.
    pub(crate) fn refuses_own_folder(&self, name: &str, input: Option<&JsonObject>) -> Option<String> {
        let raw = match name {
            "Read" | "Write" | "Edit" => string(input?, "file_path")?,
            "Grep" | "Glob" => input.and_then(|i| string(i, "path")).unwrap_or("."),
            _ => return None,
        };
        let path = self.resolve(raw);
        self.is_settings_private(&path).then(|| {
            format!("{} is in Claude Switch's settings folder, which holds its keys; no tool touches it.", shown(&path))
        })
    }

    /// Returns the short label when `path` (or a `~`-expanded form) falls in a default private
    /// location (`~/.ssh`, `~/.aws`, `~/.gnupg`, browser profiles), excluding `self.readable`.
    pub fn private_location_label(&self, path: &Path) -> Option<&'static str> {
        let env = crate::path_policy::EnvView::process();
        if let Some(label) = crate::path_policy::match_private(&self.cwd, path, &[], &self.readable, &env) {
            return Some(label);
        }
        path.to_str().and_then(|raw| crate::path_policy::match_private_str(&self.cwd, raw, &[], &self.readable, &env))
    }

    /// Whether `path` is in Switch's settings folder or another private location (`~/.ssh`,
    /// `~/.aws`, `~/.gnupg`, browser profiles), links resolved where it exists.
    pub fn is_private(&self, path: &Path) -> bool {
        self.is_settings_private(path) || self.private_location_label(path).is_some()
    }

    #[cfg(test)]
    pub(crate) fn require_bash_approval(self) -> Self {
        self.with_session_approvals(Arc::default())
    }

    /// Commands need an approval, and `session` holds the ones for the whole session.
    pub(crate) fn with_session_approvals(mut self, session: crate::bash_approval::SessionApprovals) -> Self {
        let approvals = crate::bash_approval::Approvals { session, ..Default::default() };
        self.bash_approvals = Some(Arc::new(std::sync::Mutex::new(approvals)));
        self
    }

    pub(crate) fn bash_execution(
        &self,
        request_id: &str,
        input: &JsonObject,
    ) -> std::result::Result<BashExecutionGrant, String> {
        if self.planning() {
            return Err(crate::rules::PLAN_ONLY.into());
        }
        let Some(approvals) = &self.bash_approvals else {
            return Ok(BashExecutionGrant {
                cwd: self.cwd.clone(),
                sandbox: None,
                scope: None,
                accepted_incomplete: false,
            });
        };
        // B7: clone snapshot and drop shared rules lock before running execution_checked.
        let rules_snapshot = self.bash_rules.as_ref().map(|rules| (rules.read().unwrap().clone(), rules.revision()));
        let ready = approvals.held().ready.remove(request_id).ok_or("This command needs a fresh approval.")?;
        let (scope, by_rule) = match ready {
            crate::bash_approval::Ready::ByAnswer(scope) => (scope, false),
            crate::bash_approval::Ready::ByRule(scope) => (scope, true),
        };
        let current = rules_snapshot.as_ref().map(|(r, rev)| (r, *rev));
        let (cwd, sandbox) =
            scope.clone().execution_checked(&self.cwd, &Value::Object(input.clone()), current, by_rule)?;
        let seen = approvals.held().git.remove(request_id).unwrap_or_default();
        // Approval inspected the repositories already. Carry the warning through preparation
        // and scan again only at LaunchGate::check_before_run, immediately before execution.
        Ok(BashExecutionGrant {
            cwd,
            sandbox,
            scope: Some((scope, by_rule)),
            accepted_incomplete: !by_rule && seen.not_whole.is_some(),
        })
    }

    /// A command in the sandbox can create a repository both while a card waits and while
    /// the approved command is being prepared. Run off the runtime with no shared lock held.
    fn recheck_git(&self, grant: &BashExecutionGrant, input: &JsonObject) -> std::result::Result<(), String> {
        if grant.scope.is_some()
            && grant.sandbox.is_none()
            && let Some(rules) = &self.bash_rules
        {
            let rules = rules.read().unwrap().clone();
            if let Some(git) = crate::approval::look_before_git(&grant.cwd, &rules, &Value::Object(input.clone()))
                && (!git.repositories.is_empty() || (git.not_whole.is_some() && !grant.accepted_incomplete))
            {
                return Err(format!("{} Ask again to run the command outside the sandbox.", git.reason(&grant.cwd)));
            }
        }
        Ok(())
    }

    /// Revalidates an already-authorized [`BashExecutionGrant`] at launch commitment time
    /// (after waiting for a sandbox budget slot and after off-runtime preparation; B6).
    pub(crate) fn recheck_bash_execution(
        &self,
        grant: &BashExecutionGrant,
        input: &JsonObject,
    ) -> std::result::Result<(), String> {
        if self.planning() {
            return Err(crate::rules::PLAN_ONLY.into());
        }
        let Some((scope, by_rule)) = &grant.scope else {
            return Ok(());
        };
        let rules_snapshot = self.bash_rules.as_ref().map(|rules| (rules.read().unwrap().clone(), rules.revision()));
        let current = rules_snapshot.as_ref().map(|(r, rev)| (r, *rev));
        let (cwd, sandbox) =
            scope.clone().execution_checked(&self.cwd, &Value::Object(input.clone()), current, *by_rule)?;
        if cwd != grant.cwd || sandbox != grant.sandbox {
            return Err("Settings changed before this command started and its effective permissions now differ; \
                 request approval again."
                .into());
        }
        Ok(())
    }

    pub(crate) fn folder_calls(&self) -> Arc<Mutex<std::collections::HashSet<String>>> {
        self.folder_calls.clone()
    }

    pub(crate) fn approved_reads(&self) -> Arc<Mutex<HashMap<String, PathBuf>>> {
        self.approved_reads.clone()
    }

    pub(crate) fn take_approved_read(&self, request_id: &str) -> Option<PathBuf> {
        self.approved_reads.lock().unwrap().remove(request_id)
    }

    /// Why a Write or Edit through a link is refused whatever the answer to its question would be.
    pub(crate) fn refuses_link(&self, input: &Value) -> Option<String> {
        write::real_file(&self.resolve(input["file_path"].as_str()?)).err()
    }

    /// The file a Write or Edit call that asks is for, to save with the question.
    pub(crate) fn asked_target(&self, request_id: &str) -> Option<PathBuf> {
        self.asked_targets.lock().unwrap().get(request_id).cloned()
    }

    /// For a question that comes back with its conversation: what its answer holds for. One saved by a
    /// version that kept no target holds for the file its card shows now.
    pub(crate) fn restore_asked_target(&self, ask: &crate::approval::Pending) {
        use crate::approval::AskedTarget;
        if !matches!(ask.name.as_str(), "Write" | "Edit") {
            return;
        }
        match &ask.target {
            AskedTarget::File(target) => {
                self.asked_targets.lock().unwrap().insert(ask.id.clone(), target.clone());
            }
            AskedTarget::NotSaved => self.note_asked_target(&ask.id, &ask.input),
            // No answer to it writes.
            AskedTarget::Unknown => drop(self.asked_targets.lock().unwrap().remove(&ask.id)),
        }
    }

    fn write_target(&self, input: &JsonObject) -> Option<PathBuf> {
        Some(crate::path_policy::resolve_path(&self.cwd, &self.resolve(string(input, "file_path")?)))
    }

    /// Before a Write or Edit call is asked about: the file it is for, links followed.
    pub(crate) fn note_asked_target(&self, request_id: &str, input: &Value) {
        if let Some(target) = input.as_object().and_then(|input| self.write_target(input)) {
            self.asked_targets.lock().unwrap().insert(request_id.to_owned(), target);
        }
    }

    /// Removes and returns whether `request_id` was authorized by a rule (rather than explicit user approval).
    pub(crate) fn take_rule_call(&self, request_id: &str) -> bool {
        self.folder_calls.lock().unwrap().remove(request_id)
    }

    /// The checks of a call just before it is made. They look at the disk. `servers` is what
    /// [`Tools::servers_for`] says of it.
    fn recheck(
        &self,
        name: &str,
        input: Option<&JsonObject>,
        by_rule: bool,
        servers: &[(String, String)],
    ) -> std::result::Result<(), String> {
        // Also a call approved on a card, as one from an older Switch.
        if !self.unattended
            && let Some(why) = self.refuses_own_folder(name, input)
        {
            return Err(why);
        }
        if !by_rule {
            return Ok(());
        }
        if matches!(name, "Write" | "Edit") {
            let raw = input.and_then(|input| string(input, "file_path")).unwrap_or_default();
            // Where the path leads first: its message says more than a changed setting's.
            self.check_write_boundary(true, raw, &self.resolve(raw))?;
        }
        self.recheck_rule_call(name, input, servers)
    }

    /// Whether the rules, as they are now, still let a call run that they allowed before: the tab
    /// may have left Open mode, or a rule may be gone, while the call waited for its turn.
    fn recheck_rule_call(
        &self,
        name: &str,
        input: Option<&JsonObject>,
        servers: &[(String, String)],
    ) -> std::result::Result<(), String> {
        let Some(rules) = self.bash_rules.as_ref().map(|rules| rules.read().unwrap().clone()) else { return Ok(()) };
        let input = Value::Object(input.cloned().unwrap_or_default());
        let servers = servers.iter().map(|(s, fp)| (s.as_str(), fp.as_str()));
        if rules.allows_call(&self.cwd, name, &input, servers) {
            return Ok(());
        }
        Err("Settings changed before this call started and it now needs the user's approval; make the call again to \
             ask for it."
            .into())
    }

    /// Revalidates a rule-authorized Write or Edit target right at the actual filesystem boundary,
    /// combining private-location, allowed-folder/temp, protected-file, git-pointer, and symlink checks.
    pub(crate) fn check_write_boundary(&self, rule_authorized: bool, raw_path: &str, resolved_path: &Path) -> Output {
        if self.planning() {
            return Err(crate::rules::PLAN_ONLY.into());
        }
        if !rule_authorized {
            return Ok(String::new());
        }
        let rules = self.bash_rules.as_ref().map(|r| r.read().unwrap().clone()).unwrap_or_default();
        let env = crate::path_policy::EnvView::process();
        if rules.open {
            let input = serde_json::json!({"file_path": raw_path});
            return match rules.ask_reason_with_env(
                &self.cwd,
                crate::command_safety::Shell::here(),
                "Write",
                &input,
                &env,
            ) {
                Some(why) => Err(format!("{raw_path} was not written without the user's approval: {why}")),
                None => Ok(String::new()),
            };
        }
        let (allowed_folders, allow_temp) = (rules.allowed_folders, rules.all_tools || rules.auto);
        let expanded = crate::path_policy::resolve_tool_path(&self.cwd, raw_path, &env);
        let expanded_str = expanded.to_string_lossy();
        if crate::path_policy::match_private_str(&self.cwd, &expanded_str, &self.private, &[], &env).is_some() {
            return Err(format!(
                "{raw_path} now leads to a private location (a link changed after it was allowed), so it was not written."
            ));
        }
        let temps = if allow_temp { crate::path_policy::temp_roots(&env) } else { Vec::new() };
        let valid_allowed = crate::path_policy::filter_valid_allowed_folders(&allowed_folders, &self.private, &env);
        let Some((root, rel)) =
            crate::path_policy::inside_allowed_with_temps(&self.cwd, &valid_allowed, &temps, &expanded_str)
        else {
            return Err(format!(
                "{raw_path} now leads outside the working folder (a link changed after it was allowed), so it was \
                 not written. Ask again with a path inside the folder."
            ));
        };
        if crate::path_policy::match_protected_relative(&rel).is_some()
            || crate::path_policy::match_protected_spelling(&[&self.cwd, &root], resolved_path).is_some()
            || crate::path_policy::matches_git_pointer_target(&root, &crate::path_policy::resolve_path(&root, &rel))
        {
            return Err(format!(
                "{raw_path} is or now leads to a protected file (a link changed after it was allowed), so it was not \
                 written."
            ));
        }
        if crate::path_policy::is_dotenv_in_approved(&self.cwd, &valid_allowed, &root, &expanded) {
            return Err(format!("{raw_path} is a .env file and cannot be written without the user's approval."));
        }
        Ok(String::new())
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

    /// After Write or Edit wrote `written` to `path`.
    pub fn after_change(&self, path: &Path, written: &[u8]) {
        let anchor = self.anchor.lock().unwrap().clone();
        if let (Some(undo), Some(anchor)) = (&self.undo, anchor) {
            undo.after_change(&anchor, path, written);
        }
    }

    /// An absolute path, `~`-prefixed home path, or one taken from the tab's folder.
    pub fn resolve(&self, path: &str) -> PathBuf {
        crate::path_policy::resolve_tool_path(&self.cwd, path, &crate::path_policy::EnvView::process())
    }

    pub fn note_read(&self, path: &Path) {
        let stamp = Stamp::of(path);
        if let Ok(bytes) = std::fs::read(path) {
            self.note_stamp(path, stamp, crate::undo::Sum::of_bytes(&bytes));
        }
    }

    /// `stamp` was taken before `held` was read from the file.
    pub(crate) fn note_stamp(&self, path: &Path, stamp: Option<Stamp>, held: crate::undo::Sum) {
        if let Some(stamp) = stamp.map(|stamp| Stamp { held: Some(held), ..stamp }) {
            // Under its real place, so that a link and what it leads to are one file.
            let file = crate::path_policy::resolve_path(&self.cwd, path);
            self.read.lock().unwrap().insert(file, stamp);
        }
    }

    /// After a tool wrote `written`: the agent knows the file when it still holds that. A save of the
    /// user's since then must be read first.
    pub fn note_written(&self, path: &Path, written: &[u8]) {
        // The stamp first: a save after it changes the stamp, one before it the bytes.
        let stamp = Stamp::of(path);
        if std::fs::read(path).is_ok_and(|now| now == written) {
            self.note_stamp(path, stamp, crate::undo::Sum::of_bytes(written));
        }
    }

    /// The stamp recorded when the file was last read, if it was.
    pub fn read_stamp(&self, path: &Path) -> Option<Stamp> {
        self.read.lock().unwrap().get(&crate::path_policy::resolve_path(&self.cwd, path)).copied()
    }
}

/// How long Grep and Glob search before they give what they have.
pub(crate) const SEARCH_LIMIT: Duration = Duration::from_secs(120);

/// When a search ends although it is not through: its time is over, or the turn was stopped.
pub(crate) struct Until {
    at: Instant,
    limit: Duration,
    cancel: tokio_util::sync::CancellationToken,
}

impl Until {
    pub(crate) fn stopped_by(cancel: tokio_util::sync::CancellationToken) -> Until {
        Until { cancel, ..Until::within(SEARCH_LIMIT) }
    }

    pub(crate) fn within(limit: Duration) -> Until {
        Until { at: Instant::now() + limit, limit, cancel: Default::default() }
    }

    pub(crate) fn over(&self) -> bool {
        self.cancel.is_cancelled() || Instant::now() >= self.at
    }

    /// `text`, the result so far, with a note that it is not all.
    pub(crate) fn incomplete(&self, text: String) -> String {
        let why = if self.cancel.is_cancelled() {
            "it was stopped".to_owned()
        } else {
            format!("its {} seconds were over", self.limit.as_secs())
        };
        format!(
            "{text}\n\n[The search is incomplete: {why} before every file was looked at. Narrow the path or the \
             pattern to search the rest.]"
        )
    }
}

/// One tool: its definition and what a call does. Calls that block run on the blocking pool.
pub trait Handler: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    /// The JSON schema of the input. The same text on every request.
    fn schema(&self) -> Value;
    fn call(&self, cx: &Context, input: &JsonObject) -> Output;

    fn call_cancellable(
        &self,
        cx: &Context,
        input: &JsonObject,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Output {
        self.call(cx, input)
    }

    fn content(&self, cx: &Context, input: &JsonObject) -> std::result::Result<Vec<ContentBlock>, String> {
        self.call(cx, input).map(|text| vec![ContentBlock::text(text)])
    }

    fn content_approved(
        &self,
        cx: &Context,
        input: &JsonObject,
        _approved_target: Option<&Path>,
    ) -> std::result::Result<Vec<ContentBlock>, String> {
        self.content(cx, input)
    }
}

type SearchHandler = (Arc<dyn Handler>, std::sync::Weak<()>);

struct ActiveSearch {
    provider: SearchProvider,
    more: Vec<SearchProvider>,
    generation: Arc<()>,
    handlers: Vec<Arc<dyn Handler>>,
}

impl ActiveSearch {
    fn generation(&self) -> std::sync::Weak<()> {
        Arc::downgrade(&self.generation)
    }
}

/// Versioned snapshot of the live-reconfigurable tools (MCP servers and WebSearch) offered to the
/// model for a single inference request.
#[derive(Clone, Default)]
struct OfferedSnapshot {
    version: u64,
    mcp: Vec<crate::mcp::OfferedServer>,
    search: std::sync::Weak<()>,
}

/// Identity of the specific MCP server and tool offered to the model for one tool call.
/// Used to bind initial approval, rule reconsideration, Always/AlwaysWide grants, and execution
/// to that exact server definition and generation (B2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpOffer {
    pub server: String,
    pub tool: String,
    pub fingerprint: String,
    pub generation: u64,
}

#[derive(Clone)]
enum BoundCall {
    Mcp(Option<(Box<crate::mcp::OfferedServer>, String)>),
    Search(String, std::sync::Weak<()>),
    UnkeyedSearch(Arc<dyn Handler>),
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
    /// A parent has a stable pair of plan tools. Only Plan mode permits using them.
    plan: Option<Arc<crate::plan::Document>>,
    /// The session's workflows; none: no Workflow tool.
    workflows: Option<Arc<crate::workflows::Workflows>>,
    /// Every key the session used, shared with it: what SessionHistory returns hides them.
    history_redactor: Arc<std::sync::Mutex<crate::redact::Redactor>>,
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
pub const ASKING: [&str; 7] = ["Write", "Edit", bash::NAME, question::NAME, fetch::NAME, search::NAME, research::NAME];

impl Tools {
    pub fn new(cx: Arc<Context>, handlers: Vec<Arc<dyn Handler>>, shell: Option<Vec<String>>) -> Tools {
        let mut definitions: Vec<Tool> = handlers
            .iter()
            .map(|h| {
                let Value::Object(schema) = h.schema() else { panic!("{} schema is an object", h.name()) };
                if cx.child && h.name() == shells::OUTPUT {
                    return shells::BashOutput::for_child();
                }
                Tool::new(h.name(), h.description(), Arc::new(schema))
            })
            .collect();
        if shell.is_some() {
            let Value::Object(schema) = bash::schema(cx.wake) else { unreachable!() };
            definitions.insert(
                3.min(definitions.len()),
                Tool::new(bash::NAME, bash::description(cx.wake, !cx.unattended), Arc::new(schema)),
            );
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
            workflows: None,
            plan: None,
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

    pub(crate) fn with_plan(mut self, document: Arc<crate::plan::Document>) -> Self {
        self.plan = Some(document);
        self
    }

    fn plan_document(&self, name: &str) -> Option<&crate::plan::Document> {
        if self.cx.child
            || self.without.iter().any(|n| n == name)
            || self.only.as_ref().is_some_and(|names| !names.iter().any(|n| n == name))
        {
            return None;
        }
        self.plan.as_deref()
    }

    pub(crate) fn plan_revision(&self) -> Option<u64> {
        self.plan.as_ref().filter(|_| self.cx.planning() && !self.cx.child).map(|plan| plan.snapshot().revision)
    }

    /// Mode and revision belong in the note after the prompt, outside the cached tool definitions.
    fn append_plan_tools(&self, tools: &mut Vec<Tool>) {
        if self.plan_document("PlanRead").is_some() {
            let Value::Object(schema) = serde_json::json!({
                "type":"object", "properties":{}, "additionalProperties":false
            }) else {
                unreachable!()
            };
            tools.push(Tool::new("PlanRead", "Only in Plan mode. Read the shared plan and its revision before editing. Read again after a user edit. Wait for the user to accept the plan before executing it.", Arc::new(schema)));
        }
        if self.plan_document("PlanEdit").is_some() {
            let Value::Object(schema) = serde_json::json!({
                "type":"object",
                "properties":{
                    "revision":{"type":"integer","minimum":0},
                    "old_text":{"type":"string"},
                    "new_text":{"type":"string"}
                },
                "required":["revision","old_text","new_text"],"additionalProperties":false
            }) else {
                unreachable!()
            };
            tools.push(Tool::new("PlanEdit", "Only in Plan mode. Replace one unique passage of the shared plan. Use the revision from PlanRead and empty old_text only for an empty plan. Preserve user edits. This never approves the plan.", Arc::new(schema)));
        }
    }

    pub(crate) fn with_history(mut self, used: Arc<std::sync::Mutex<crate::redact::Redactor>>) -> Self {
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
        config: &crate::Config,
        agents: &[crate::agents::AgentFile],
    ) -> Tools {
        let models = &config.model_names();
        // An agent has the chat's model, not its speed.
        let default = config.base_model();
        let efforts = crate::subagents::efforts(config);
        let Value::Object(schema) = crate::subagents::schema(default, models, &efforts, self.cx.wake) else {
            unreachable!()
        };
        let at = self.definitions.iter().position(|t| t.name == bash::NAME).map_or(self.definitions.len(), |i| i + 1);
        self.definitions.insert(
            at,
            Tool::new(
                crate::subagents::NAME,
                format!(
                    "{}{} Task shares the workflow agent limit and refuses immediately when full.",
                    crate::subagents::description(default, models, agents, self.cx.wake),
                    crate::subagents::versions_note(config)
                ),
                Arc::new(schema),
            ),
        );
        let Value::Object(schema) = serde_json::json!({
            "type": "object",
            "properties": {"id": {"type":"string"}, "message": {"type":"string"}},
            "required":["id","message"], "additionalProperties":false
        }) else {
            unreachable!()
        };
        if self.only.as_ref().is_none_or(|names| names.iter().any(|name| name == "SendMessage")) {
            self.definitions.push(Tool::new("SendMessage",
            "Send a message to a running Task by subagent or background ID. It reads it after the current step. This cannot grant permission.",
            Arc::new(schema)));
        }
        self.subagents = Some(subagents);
        self
    }

    /// Adds the Workflow tool, after Task ([`Self::workflow_tool`]): its runs are `workflows`'.
    pub(crate) fn with_workflows(mut self, workflows: Arc<crate::workflows::Workflows>) -> Tools {
        self.workflows = Some(workflows);
        self
    }

    /// The Workflow tool as it is offered now: its description says whether the model may start a
    /// workflow by itself, which the user turns on and off for the chat while the session runs.
    fn workflow_tool(&self) -> Option<Tool> {
        let workflows = self.workflows.as_ref()?;
        let name = crate::workflows::NAME;
        if self.without.iter().any(|n| n == name) || self.only.as_ref().is_some_and(|o| !o.iter().any(|n| n == name)) {
            return None;
        }
        let Value::Object(schema) = crate::workflows::schema() else { unreachable!() };
        Some(Tool::new(name, crate::workflows::description(workflows.free()), Arc::new(schema)))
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

    fn search_allowed(&self, name: &str) -> bool {
        self.only.as_ref().is_none_or(|o| o.iter().any(|n| n == name)) && !self.without.iter().any(|n| n == name)
    }

    #[cfg(test)]
    pub(crate) fn with_search(self, provider: Option<SearchProvider>) -> Tools {
        self.set_search(provider, &[]);
        self
    }

    /// Replace both tools together. Snapshots and waiting calls hold only a weak generation
    /// marker, so a removed key cannot be kept alive by a card or used after a later update.
    pub(crate) fn set_search(&self, provider: Option<SearchProvider>, more: &[SearchProvider]) -> bool {
        let mut slot = self.search.lock().unwrap();
        let Some(provider) = provider else { return slot.take().is_some() };
        if slot.as_ref().is_some_and(|s| s.provider == provider && s.more == more) {
            return false;
        }
        let plan = search::plan(&provider, more);
        let generation = Arc::new(());
        let mut handlers: Vec<Arc<dyn Handler>> = Vec::new();
        if self.search_allowed(search::NAME) {
            let mut web = WebSearch::new(provider.clone()).with_fallback(plan.web_fallback);
            if provider.kind != SearchKind::SearXng || provider.key.is_some() || web.fallback.is_some() {
                web.generation = Some(Arc::downgrade(&generation));
            }
            handlers.push(Arc::new(web));
        }
        if let Some((brave, fallback)) = plan.research.filter(|_| self.search_allowed(research::NAME)) {
            let mut research = WebResearch::new(brave).with_fallback(fallback);
            research.generation = Some(Arc::downgrade(&generation));
            handlers.push(Arc::new(research));
        }
        if handlers.is_empty() {
            return slot.take().is_some();
        }
        *slot = Some(ActiveSearch { provider, more: more.to_vec(), generation, handlers });
        true
    }

    fn base_definitions_with(&self, search: Option<&ActiveSearch>) -> Vec<Tool> {
        let mut all = self.definitions.clone();
        if let Some(active) = search {
            let at = all.iter().position(|t| t.name == fetch::NAME).map_or(all.len(), |i| i + 1);
            let tools = active.handlers.iter().filter(|h| self.search_allowed(h.name())).map(|h| {
                let Value::Object(schema) = h.schema() else { unreachable!("search schema is an object") };
                Tool::new(h.name(), h.description(), Arc::new(schema))
            });
            all.splice(at..at, tools);
        }
        if let Some(tool) = self.workflow_tool() {
            let at = all.iter().position(|t| t.name == crate::subagents::NAME).map_or(all.len(), |i| i + 1);
            all.insert(at, tool);
        }
        self.append_plan_tools(&mut all);
        all
    }

    pub(crate) fn base_definitions(&self) -> Vec<Tool> {
        self.base_definitions_with(self.search.lock().unwrap().as_ref())
    }

    fn search_generation(&self, snap: &OfferedSnapshot) -> std::sync::Weak<()> {
        if snap.version > 0 {
            snap.search.clone()
        } else {
            self.search.lock().unwrap().as_ref().map(ActiveSearch::generation).unwrap_or_default()
        }
    }

    fn search_handler(&self, id: &str, name: &str) -> Option<SearchHandler> {
        let bound = self.bound_calls.lock().unwrap().remove(id);
        let generation = match bound {
            Some(BoundCall::UnkeyedSearch(handler)) if name == search::NAME && self.search_allowed(name) => {
                let slot = self.search.lock().unwrap();
                return Some((handler, slot.as_ref()?.generation()));
            }
            Some(BoundCall::Search(tool, generation)) if tool == name => generation,
            Some(_) => return None,
            None => {
                let snap = self.offered.lock().unwrap().clone();
                self.search_generation(&snap)
            }
        };
        let slot = self.search.lock().unwrap();
        let active = slot.as_ref()?;
        if !self.search_allowed(name) || !generation.ptr_eq(&active.generation()) {
            return None;
        }
        let handler = active.handlers.iter().find(|h| h.name() == name)?;
        Some((handler.clone(), generation))
    }

    /// Binds `call_id` to the exact MCP server or WebSearch provider that was offered to the model
    /// in the inference that produced it, and returns `true` only when the call is an MCP quiet
    /// tool, with arguments that only read, whose server spec has NOT changed since it was offered.
    pub(crate) fn bind_and_check_quiet(&self, call_id: &str, call_name: &str, input: Option<&JsonObject>) -> bool {
        let snap = self.offered.lock().unwrap().clone();
        if matches!(call_name, search::NAME | research::NAME) {
            let generation = self.search_generation(&snap);
            // A pending call stays on the server it named when neither it nor its fallback
            // has a key. Never keep a handler that could retain a removed credential.
            let unkeyed = {
                let slot = self.search.lock().unwrap();
                slot.as_ref()
                    .filter(|active| {
                        call_name == search::NAME
                            && active.provider.kind == SearchKind::SearXng
                            && active.provider.key.is_none()
                            && generation.ptr_eq(&active.generation())
                            && search::plan(&active.provider, &active.more).web_fallback.is_none()
                    })
                    .and_then(|active| active.handlers.iter().find(|h| h.name() == call_name))
                    .cloned()
            };
            let bound = match unkeyed {
                Some(handler) => BoundCall::UnkeyedSearch(handler),
                None => BoundCall::Search(call_name.to_owned(), generation),
            };
            self.bound_calls.lock().unwrap().insert(call_id.to_owned(), bound);
            return false;
        }
        if call_name.starts_with(crate::mcp::PREFIX) {
            let Some(mcp) = &self.mcp else {
                return false;
            };
            let candidates = if snap.version > 0 { snap.mcp } else { mcp.snapshot() };
            let mut matched = candidates.into_iter().filter_map(|s| s.tool_name(call_name).map(|t| (t.to_owned(), s)));
            // Require a unique server+tool match: ambiguous wire names (e.g. `team` + `team__db`
            // both exposing `mcp__team__db__read`) fail closed instead of guessing.
            let offered = match (matched.next(), matched.next()) {
                (Some((tool, server)), None) => Some((server, tool)),
                _ => None,
            };
            let nothing = JsonObject::new();
            let quiet = offered.as_ref().is_some_and(|(s, _)| {
                s.is_quiet(call_name, input.unwrap_or(&nothing)) && mcp.is_current(s.generation, &s.spec)
            });
            self.bound_calls
                .lock()
                .unwrap()
                .insert(call_id.to_owned(), BoundCall::Mcp(offered.map(|(server, tool)| (Box::new(server), tool))));
            return quiet;
        }
        false
    }

    /// Binds a restored pending MCP permission question strictly to the exact `(server,
    /// fingerprint)` persisted with the question at ask time. If the record is missing (old
    /// session) or no configured server matches that exact name and fingerprint, stores
    /// `BoundCall::Mcp(None)` so approval fails closed and the model asks again.
    pub(crate) fn bind_restored_mcp(
        &self,
        call_id: &str,
        recorded: Option<&crate::approval::RecordedMcp>,
    ) -> Option<McpOffer> {
        let mut map = self.bound_calls.lock().unwrap();
        let offered = recorded.and_then(|rec| {
            let mcp = self.mcp.as_ref()?;
            let server = mcp.match_exact(&rec.server, &rec.fingerprint)?;
            Some((server, rec.tool.clone()))
        });
        let identity = offered.as_ref().map(|(s, tool)| McpOffer {
            server: s.spec.name.clone(),
            tool: tool.clone(),
            fingerprint: s.spec.fingerprint(),
            generation: s.generation,
        });
        map.insert(call_id.to_owned(), BoundCall::Mcp(offered.map(|(server, tool)| (Box::new(server), tool))));
        identity
    }

    /// Returns the offered MCP server and tool identity bound to `call_id`, if any.
    pub(crate) fn bound_mcp_offer(&self, call_id: &str) -> Option<McpOffer> {
        let map = self.bound_calls.lock().unwrap();
        match map.get(call_id) {
            Some(BoundCall::Mcp(Some((s, tool)))) => Some(McpOffer {
                server: s.spec.name.clone(),
                tool: tool.clone(),
                fingerprint: s.spec.fingerprint(),
                generation: s.generation,
            }),
            _ => None,
        }
    }

    /// Returns the persistable `{server, tool, fingerprint}` record for a bound MCP call so it
    /// can be saved alongside its `ToolConfirmation` message in the history file.
    pub(crate) fn bound_mcp_recorded(&self, call_id: &str) -> Option<crate::approval::RecordedMcp> {
        self.bound_mcp_offer(call_id).map(|o| crate::approval::RecordedMcp {
            server: o.server,
            tool: o.tool,
            fingerprint: o.fingerprint,
        })
    }

    /// Returns whether the MCP server bound to `call_id` is still the active live server
    /// (same generation and spec). Returns `None` if `call_id` is not bound to an MCP server.
    pub(crate) fn bound_mcp_is_current(&self, call_id: &str) -> Option<bool> {
        let map = self.bound_calls.lock().unwrap();
        match map.get(call_id) {
            Some(BoundCall::Mcp(Some((s, _)))) => {
                Some(self.mcp.as_ref().is_some_and(|m| m.is_current(s.generation, &s.spec)))
            }
            Some(BoundCall::Mcp(None)) => Some(false),
            _ => None,
        }
    }

    /// For an MCP call bound to `call_id`, returns:
    /// - `Some(Some((name, fingerprint)))` if its offered server is still current,
    /// - `Some(None)` if its offered server has changed, been removed, or was unconfirmed,
    /// - `None` if `call_id` has no MCP binding yet.
    pub(crate) fn bound_mcp_current_fingerprint(&self, call_id: &str) -> Option<Option<(String, String)>> {
        let map = self.bound_calls.lock().unwrap();
        match map.get(call_id) {
            Some(BoundCall::Mcp(Some((s, _)))) => Some(
                self.mcp
                    .as_ref()
                    .is_some_and(|m| m.is_current(s.generation, &s.spec))
                    .then(|| (s.spec.name.clone(), s.spec.fingerprint())),
            ),
            Some(BoundCall::Mcp(None)) => Some(None),
            _ => None,
        }
    }

    /// Drops any retained MCP connection or search-provider reference, and the target of a Write or Edit,
    /// for `call_id` when a call
    /// is rejected, denied unattended, or invalidated.
    pub(crate) fn release_bound_call(&self, call_id: &str) {
        self.bound_calls.lock().unwrap().remove(call_id);
        self.cx.asked_targets.lock().unwrap().remove(call_id);
    }

    /// Drops all retained per-call MCP connection and search-provider references when a turn
    /// stops, finishes, or closes.
    pub(crate) fn clear_bound_calls(&self) {
        self.bound_calls.lock().unwrap().clear();
        self.cx.asked_targets.lock().unwrap().clear();
    }

    #[cfg(test)]
    pub(crate) fn bound_call_count(&self) -> usize {
        self.bound_calls.lock().unwrap().len()
    }

    /// The MCP servers a rule may be matched against for the call `call_id`, as `(name,
    /// fingerprint)`: only the one it is bound to, and none when that one changed. A call without
    /// a binding has those offered now. The one place that says so, for the approval step, a card
    /// that a rule releases and the check just before the call: servers come and go in an open tab.
    pub(crate) fn servers_for(&self, call_id: &str) -> Vec<(String, String)> {
        if let Some(bound) = self.bound_mcp_current_fingerprint(call_id) {
            return bound.into_iter().collect();
        }
        let Some(mcp) = &self.mcp else { return Vec::new() };
        let snap = self.offered.lock().unwrap().clone();
        let list = if snap.version > 0 { snap.mcp } else { mcp.snapshot() };
        list.into_iter()
            .filter(|s| mcp.is_current(s.generation, &s.spec))
            .map(|s| (s.spec.name.clone(), s.spec.fingerprint()))
            .collect()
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
        if !self.search_allowed(search::NAME) && !self.search_allowed(research::NAME) {
            *self.search.lock().unwrap() = None;
        }
        self
    }

    /// Called when no tool is added or taken away any more: a subagent is told to wait with
    /// `BashOutput` only if it has it.
    pub(crate) fn settled(mut self) -> Tools {
        if self.cx.child && self.definitions.iter().any(|t| t.name == shells::OUTPUT) {
            self.cx.can_wait.store(true, std::sync::atomic::Ordering::Release);
            if let Some(bash) = self.definitions.iter_mut().find(|t| t.name == bash::NAME) {
                let told = bash.description.take().unwrap_or_default().into_owned() + shells::CHILD_NOTE;
                bash.description = Some(told.into());
            }
        }
        self
    }

    /// Why this Bash call is not run and what to do instead, if it only waits in the foreground
    /// where there is another way to wait.
    pub(crate) fn sleep_refusal(&self, input: &JsonObject) -> Option<String> {
        let child = self.cx.can_wait();
        if self.shell.is_none() || !(self.cx.wake || child) || flag(input, "run_in_background") == Some(true) {
            return None;
        }
        let command = string(input, "command")?;
        sleeping::refusal(crate::command_safety::Shell::here(), command, number(input, "timeout"), child)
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
            // Discover tools on servers already authorized for this folder, even when
            // opening in Plan. Approval and dispatch still block every MCP call in Plan.
            mcp.start().await;
        }
        let (search, mut all) = {
            let slot = self.search.lock().unwrap();
            let generation = slot.as_ref().map(ActiveSearch::generation).unwrap_or_default();
            (generation, self.base_definitions_with(slot.as_ref()))
        };
        let mcp_snap = self.mcp.as_ref().map(|m| m.snapshot()).unwrap_or_default();
        let version = self.snapshot_version.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        *self.offered.lock().unwrap() = OfferedSnapshot { version, mcp: mcp_snap.clone(), search };
        if self.mcp.is_some() {
            let offered = |name: &str| {
                self.only.as_ref().is_none_or(|o| o.iter().any(|n| n == name))
                    && !self.without.iter().any(|n| n == name)
            };
            all.extend(crate::mcp::Mcp::offered_tools(&mcp_snap, offered));
        }
        Ok(all)
    }

    /// The call's result, an error one when the tool panics: the turn goes on with it.
    async fn call(
        &self,
        session: &Loaded,
        request_id: &str,
        call: CallToolRequestParams,
        emit: &Emitter,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        crate::panics::caught(self.run_call(session, request_id, call, emit)).await.unwrap_or_else(|fault| {
            Ok(CallToolResult::error(vec![ContentBlock::text(fault.told(crate::panics::CALL))]))
        })
    }
}

impl Tools {
    async fn run_call(
        &self,
        session: &Loaded,
        request_id: &str,
        call: CallToolRequestParams,
        emit: &Emitter,
    ) -> std::result::Result<CallToolResult, ErrorData> {
        crate::panics::point(self.cx.session_id(), "tool");
        // Recheck the live mode even for a previously approved or restored call.
        let planning = self.cx.planning();
        if planning && !crate::rules::Rules::permits_in_plan(&call.name) {
            self.release_bound_call(request_id);
            return Ok(CallToolResult::error(vec![ContentBlock::text(crate::rules::PLAN_ONLY)]));
        }
        if matches!(call.name.as_ref(), "PlanRead" | "PlanEdit") {
            if !planning {
                return Ok(CallToolResult::error(vec![ContentBlock::text(crate::rules::PLAN_OFF)]));
            }
            let Some(document) = self.plan_document(&call.name).filter(|_| !emit.cancel_token().is_cancelled()) else {
                return Ok(CallToolResult::error(vec![ContentBlock::text("No plan is open for this call.")]));
            };
            let mut input = Value::Object(call.arguments.unwrap_or_default());
            self.history_redactor.held().json(&mut input);
            let Value::Object(input) = input else { unreachable!() };
            let result = document.call(&call.name, &input);
            let keys = self.history_redactor.held();
            return Ok(match result {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(keys.text(&text).into_owned())]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(keys.text(&text).into_owned())]),
            });
        }
        let by_rule = call.name != bash::NAME && self.cx.take_rule_call(request_id);
        let writes = matches!(call.name.as_ref(), "Write" | "Edit");
        let rule_write = by_rule && writes;
        if by_rule || matches!(call.name.as_ref(), "Read" | "Grep" | "Glob" | "Write" | "Edit") {
            let (cx, name, input) = (self.cx.clone(), call.name.to_string(), call.arguments.clone());
            let servers = self.servers_for(request_id);
            // Models may use an id again: the target is a write's only.
            let asked = writes.then(|| cx.asked_targets.lock().unwrap().remove(request_id)).flatten();
            let checked = crate::runtime::on_disk(move || {
                cx.recheck(&name, input.as_ref(), by_rule, &servers)?;
                let now = input.as_ref().filter(|_| writes).and_then(|input| cx.write_target(input));
                match (asked, now) {
                    (None, Some(now)) => Err(format!(
                        "It is not known which file this call was decided on, so {} was not changed. Make the call \
                         again.",
                        shown(&now)
                    )),
                    (Some(asked), Some(now)) if !crate::path_policy::paths_equal(&asked, &now) => Err(format!(
                        "A link changed since this call was decided on: it leads to {} now, not to {}. Nothing was \
                         written; make the call again.",
                        shown(&now),
                        shown(&asked)
                    )),
                    _ => Ok(()),
                }
            })
            .await;
            if let Err(why) = checked.and_then(|checked| checked) {
                return Ok(CallToolResult::error(vec![ContentBlock::text(why)]));
            }
        }
        if call.name == recall::NAME && self.definitions.iter().any(|t| t.name == recall::NAME) {
            use oi_kit_agent::machine::MachineSession as _;
            let input = call.arguments.unwrap_or_default();
            let child = input.get("task").and_then(Value::as_str).and_then(|id| self.subagents.as_ref()?.history(id));
            let source = if input.contains_key("task") { child.as_ref() } else { session.conversation() };
            return Ok(
                match source
                    .ok_or_else(|| "No such Task in this session.".to_owned())
                    .and_then(|c| recall::read(c, &input, &self.history_redactor.held()))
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
            // Whether the folder answers at all, asked where Stop is heard.
            let cwd = self.cx.cwd.clone();
            if let Err(why) = crate::runtime::on_disk(move || drop(cwd.canonicalize())).await {
                return Ok(CallToolResult::error(vec![ContentBlock::text(why)]));
            }
            let mut exit_code = None;
            let mut result = match bash::run_in_step(
                &self.cx,
                request_id,
                &input,
                env_remove,
                Some(session),
                Some(emit.cancel_token()),
                &mut exit_code,
            )
            .await
            {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
            };
            // Native history preserves result metadata. Providers still receive the original
            // error flag and text, including any text the command printed itself.
            if let Some(code) = exit_code {
                result.meta.get_or_insert_default().0.insert(crate::shown::EXIT_CODE.into(), code.into());
            }
            return Ok(result);
        }
        if call.name.starts_with(crate::mcp::PREFIX)
            && let Some(mcp) = &self.mcp
        {
            let shells = self.cx.wake.then_some(&self.cx.shells);
            let bound = self.bound_calls.lock().unwrap().remove(request_id);
            return Ok(match bound {
                Some(BoundCall::Mcp(Some((server, tool)))) => {
                    mcp.call_bound(&server, &tool, call.arguments, request_id, shells, session).await
                }
                Some(BoundCall::Mcp(None)) => CallToolResult::error(vec![ContentBlock::text(
                    "The MCP server for this tool changed or could not be confirmed. Ask again to use the current server.",
                )]),
                _ => {
                    let snap = self.offered.lock().unwrap().clone();
                    if snap.version > 0 {
                        let mut matched =
                            snap.mcp.into_iter().filter_map(|s| s.tool_name(&call.name).map(|t| (t.to_owned(), s)));
                        match (matched.next(), matched.next()) {
                            (Some((tool, server)), None) => {
                                mcp.call_bound(&server, &tool, call.arguments, request_id, shells, session).await
                            }
                            _ => CallToolResult::error(vec![ContentBlock::text(format!(
                                "No unique MCP tool named {}.",
                                call.name
                            ))]),
                        }
                    } else {
                        CallToolResult::error(vec![ContentBlock::text(
                            "The MCP server for this tool changed or could not be confirmed. Ask again to use the current server.",
                        )])
                    }
                }
            });
        }
        if call.name == crate::skills::NAME && !self.skills.is_empty() {
            let input = call.arguments.unwrap_or_default();
            return Ok(match shells::off_runtime(|| crate::skills::run(&self.cx, &self.skills, &input)) {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
            });
        }
        if call.name == "SendMessage"
            && let Some(children) = &self.subagents
            && self.definitions.iter().any(|t| t.name == "SendMessage")
        {
            let input = call.arguments.unwrap_or_default();
            return Ok(
                if !emit.cancel_token().is_cancelled()
                    && let (Some(id), Some(text)) = (string(&input, "id"), string(&input, "message"))
                    && children.message(id, text, false)
                {
                    CallToolResult::success(vec![ContentBlock::text("Message queued for the subagent's next step.")])
                } else {
                    CallToolResult::error(vec![ContentBlock::text(
                        "Message not sent. Check the message and whether the subagent is still running.",
                    )])
                },
            );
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
        if call.name == crate::workflows::NAME
            && let Some(workflows) = self.workflows.as_ref().filter(|_| self.workflow_tool().is_some())
        {
            use oi_kit_agent::machine::MachineSession as _;
            let conversation = session.conversation();
            let input = call.arguments.unwrap_or_default();
            let anchor = last_prompt(conversation);
            return Ok(match workflows.call(conversation, request_id, &input, anchor, emit.cancel_token()).await {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
            });
        }
        if writes {
            // The prompt whose turn this is: undo files the change under it.
            use oi_kit_agent::machine::MachineSession as _;
            self.cx.set_anchor(last_prompt(session.conversation()));
        }
        let mut generation = None;
        let handler = if matches!(call.name.as_ref(), search::NAME | research::NAME) {
            let Some((handler, current)) = self.search_handler(request_id, &call.name) else {
                return Ok(CallToolResult::error(vec![ContentBlock::text(
                    "Search settings changed or this tool is unavailable. Ask again with the current tools.",
                )]));
            };
            generation = Some(current);
            Some(handler)
        } else {
            self.handlers.iter().find(|h| h.name() == call.name).cloned()
        };
        let Some(handler) = handler else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!("No tool named {}.", call.name))]));
        };
        let cx = self.cx.clone();
        let input = call.arguments.unwrap_or_default();
        if call.name == shells::OUTPUT {
            if !shells::BashOutput::wait(&cx, &input, emit.cancel_token()).await {
                return Ok(CallToolResult::error(vec![ContentBlock::text("The wait was stopped.")]));
            }
            // It may wait for a busy capture or the output cache.
            let result =
                shells::off_runtime(|| shells::BashOutput::read(&cx, &input, request_id, &mut session.reads()));
            return Ok(match result {
                Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
                Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
            });
        }
        let killed = if call.name == "KillShell" { string(&input, "shell_id").map(str::to_owned) } else { None };
        if let Some(id) = &killed
            && let Some(children) = &self.subagents
            && !emit.cancel_token().is_cancelled()
            && children.stop_one(id)
        {
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                "Stop requested. The Task will report its result.",
            )]));
        }
        let tool_name = call.name.to_string();
        let search = matches!(tool_name.as_str(), "Grep" | "Glob");
        let approved_target = if matches!(tool_name.as_str(), "Read" | "Grep" | "Glob") {
            cx.take_approved_read(request_id)
        } else {
            None
        };
        let cancel = emit.cancel_token().clone();
        let patch = std::sync::Arc::new(std::sync::OnceLock::new());
        let applied = patch.clone();
        let keys = self.history_redactor.clone();
        let work = move || {
            let _edit = if writes { cx.undo.as_ref().map(|undo| undo.edits.lock().unwrap()) } else { None };
            crate::panics::point(cx.session_id(), "file tool");
            if cancel.is_cancelled() {
                return Err("The tool was stopped before it ran.".into());
            }
            if generation.is_some_and(|g| g.upgrade().is_none()) {
                return Err("Search settings changed before the tool ran. Ask again.".into());
            }
            match tool_name.as_str() {
                "Write" => {
                    write::Write::call_checked(&cx, &input, rule_write).map(|text| vec![ContentBlock::text(text)])
                }
                "Edit" => edit::Edit::recorded(&cx, &input, rule_write, |before, after, old, new| {
                    let keys = keys.held().clone();
                    let _ = applied.set(edit::applied(before, after, old, new, &keys));
                })
                .map(|text| vec![ContentBlock::text(text)]),
                "Grep" => grep::Grep
                    .search(&cx, &input, approved_target.as_deref(), &Until::stopped_by(cancel))
                    .map(|text| vec![ContentBlock::text(text)]),
                "Glob" => glob::Glob
                    .find(&cx, &input, approved_target.as_deref(), &Until::stopped_by(cancel))
                    .map(|text| vec![ContentBlock::text(text)]),
                search::NAME | research::NAME => {
                    handler.call_cancellable(&cx, &input, cancel).map(|text| vec![ContentBlock::text(text)])
                }
                _ => handler.content_approved(&cx, &input, approved_target.as_deref()),
            }
        };
        let work = tokio::task::spawn_blocking(move || {
            crate::panics::caught_now(work).unwrap_or_else(|fault| Err(fault.told(crate::panics::CALL)))
        });
        let output = if search {
            // Its own limit gives what it found; this one is for a folder that does not answer it.
            match tokio::time::timeout(SEARCH_LIMIT + Duration::from_secs(15), work).await {
                Ok(output) => output,
                Err(_) => Ok(Err("The search stopped: a disk or network folder in it does not answer. Search a \
                                  narrower path."
                    .into())),
            }
        } else {
            work.await
        };
        let output = output.unwrap_or_else(|_| Err(crate::panics::CALL.into()));
        if let Some(id) = killed
            && output.is_ok()
        {
            let mut reads = session.reads();
            let to = reads.offset(&id);
            reads.read(request_id, &id, to, true);
        }
        Ok(match output {
            Ok(content) => {
                let mut result = CallToolResult::success(content);
                if let Some(value) = patch.get() {
                    result.meta.get_or_insert_default().0.insert("switch/structuredPatch".into(), value.clone());
                }
                result
            }
            Err(text) => CallToolResult::error(vec![ContentBlock::text(text)]),
        })
    }
}

/// Read, Grep or Glob for a workflow's step ([`crate::workflows`]), which no model asked for: with
/// the checks a model's own call meets before it runs. A call that would ask the user is not made;
/// its reason comes back instead, as nobody is asked on behalf of a plan.
pub(crate) fn plain(cx: &Context, name: &str, input: &JsonObject, until: &Until) -> Output {
    if cx.bash_rules.as_ref().is_some_and(|rules| rules.read().unwrap().plan_denies(name)) {
        return Err(crate::rules::PLAN_ONLY.into());
    }
    if !cx.unattended
        && let Some(why) = cx.refuses_own_folder(name, Some(input))
    {
        return Err(why);
    }
    if let Some(rules) = cx.bash_rules.as_ref().map(|rules| rules.read().unwrap().clone())
        && let Some(why) =
            rules.ask_reason(&cx.cwd, crate::command_safety::Shell::here(), name, &Value::Object(input.clone()))
    {
        return Err(format!(
            "{why} A workflow step does not ask the user: make the call in the chat first, or give an agent the tool."
        ));
    }
    match name {
        "Read" => {
            // The step read it, not the model: its own Edit still has to read the file first.
            let file =
                string(input, "file_path").map(|raw| crate::path_policy::resolve_path(&cx.cwd, &cx.resolve(raw)));
            let before = file.as_ref().and_then(|file| cx.read.lock().unwrap().get(file).copied());
            let out = read::Read.call(cx, input);
            if let Some(file) = file {
                let mut read = cx.read.lock().unwrap();
                match before {
                    Some(stamp) => drop(read.insert(file, stamp)),
                    None => drop(read.remove(&file)),
                }
            }
            out
        }
        "Grep" => grep::Grep.search(cx, input, None, until),
        "Glob" => glob::Glob.find(cx, input, None, until),
        _ => Err(format!("No step runs {name}.")),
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
        let _sb = crate::sandbox::testing::SandboxOverride::unavailable("Windows sandbox unavailable in test");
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

#[cfg(test)]
mod description_tests {
    /// Said conditionally, for the text is the same in every permission mode; and not at all where
    /// nobody can approve anything.
    #[test]
    fn plain_commands_are_asked_for_only_where_somebody_can_approve_them() {
        for wake in [false, true] {
            let attended = super::bash::description(wake, true);
            assert!(attended.contains("Where commands need approval, plain commands joined by ;"), "{attended}");
            assert!(!super::bash::description(wake, false).contains("approv"));
        }
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    fn providers() -> (SearchProvider, SearchProvider) {
        let primary = SearchProvider {
            name: "local".into(),
            kind: SearchKind::SearXng,
            base_url: "http://127.0.0.1:9".into(),
            key: None,
        };
        let brave = SearchProvider {
            name: "fallback".into(),
            kind: SearchKind::Brave,
            base_url: String::new(),
            key: Some(crate::Secret::new("test")),
        };
        (primary, brave)
    }

    #[test]
    fn removing_the_key_during_a_request_prevents_either_fallback() {
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::net::TcpListener;
        for tool in [search::NAME, research::NAME] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (mut primary, mut brave) = providers();
            primary.base_url = url.clone();
            brave.base_url = url;
            let tools = Tools::reading(Arc::new(Context::new(std::env::temp_dir())));
            tools.set_search(Some(primary.clone()), &[brave]);
            let (handler, _) = tools.search_handler("pending", tool).unwrap();
            let cx = tools.cx.clone();
            let task = std::thread::spawn(move || {
                let input = serde_json::json!({"query":"rust"});
                handler.call(&cx, input.as_object().unwrap())
            });
            let until = Instant::now() + Duration::from_secs(10);
            let mut requests = 0;
            while !task.is_finished() {
                assert!(Instant::now() < until, "{tool} timed out");
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                for line in BufReader::new(&stream).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                requests += 1;
                tools.set_search(Some(primary.clone()), &[]);
                stream
                    .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
            }
            let result = task.join().unwrap();
            assert_eq!(requests, 1, "{tool}: {result:?}");
            assert!(result.unwrap_err().contains("settings changed"));
        }
    }

    #[test]
    fn an_unkeyed_search_waiting_for_approval_stays_with_the_offered_server() {
        let (primary, _) = providers();
        let tools = Tools::reading(Arc::new(Context::new(std::env::temp_dir()))).with_search(Some(primary.clone()));
        let (original, _) = tools.search_handler("before", search::NAME).unwrap();
        tools.bind_and_check_quiet("waiting", search::NAME, None);
        let next = SearchProvider { base_url: "http://127.0.0.1:10".into(), ..primary };
        assert!(tools.set_search(Some(next), &[]));
        let (bound, _) = tools.search_handler("waiting", search::NAME).unwrap();
        let (current, _) = tools.search_handler("later", search::NAME).unwrap();
        assert!(Arc::ptr_eq(&original, &bound));
        assert!(!Arc::ptr_eq(&original, &current));
    }

    #[test]
    fn removing_a_fallback_revokes_both_waiting_and_stale_search_calls() {
        let tools = Tools::reading(Arc::new(Context::new(std::env::temp_dir())));
        let (primary, brave) = providers();
        let more = std::slice::from_ref(&brave);
        assert!(tools.set_search(Some(primary.clone()), more));
        assert!(!tools.set_search(Some(primary.clone()), more));
        let generation = tools.search_generation(&OfferedSnapshot::default());
        *tools.offered.lock().unwrap() =
            OfferedSnapshot { version: 1, search: generation.clone(), ..Default::default() };
        tools.bind_and_check_quiet("waiting", research::NAME, None);
        let (_, queued) = tools.search_handler("queued", search::NAME).unwrap();
        assert!(tools.set_search(Some(primary.clone()), &[]));
        assert!(generation.upgrade().is_none() && queued.upgrade().is_none());
        assert!(!tools.base_definitions().iter().any(|tool| tool.name == research::NAME));
        assert!(tools.set_search(Some(primary), more));
        tools.bind_and_check_quiet("stale", search::NAME, None);
        assert!(tools.search_handler("waiting", research::NAME).is_none());
        assert!(tools.search_handler("stale", search::NAME).is_none());
    }

    #[test]
    fn research_and_search_have_independent_agent_tool_filters() {
        for (allowed, denied) in [(research::NAME, search::NAME), (search::NAME, research::NAME)] {
            let (primary, brave) = providers();
            let tools = Tools::reading(Arc::new(Context::new(std::env::temp_dir()))).only(&[allowed.into()]);
            assert!(tools.set_search(Some(primary.clone()), std::slice::from_ref(&brave)));
            assert_eq!(tools.base_definitions().len(), 1);
            assert_eq!(tools.base_definitions()[0].name, allowed);
            assert!(tools.search_handler("allowed", allowed).is_some());
            assert!(tools.search_handler("denied", denied).is_none());
            let tools = tools.without(&[allowed.into()]);
            tools.set_search(Some(primary), &[brave]);
            assert!(tools.base_definitions().is_empty());
            assert!(tools.search_handler("removed", allowed).is_none());
        }
    }

    /// A search that ran out of time or was stopped gives what it has and says that it is not all.
    #[test]
    fn a_search_that_ends_early_says_that_it_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..50 {
            std::fs::write(dir.path().join(format!("{i}.txt")), "needle\n").unwrap();
        }
        let cx = Context::new(dir.path().to_path_buf());
        let grep = |until: &Until| {
            grep::Grep.search(&cx, serde_json::json!({"pattern": "needle"}).as_object().unwrap(), None, until)
        };
        let glob = |until: &Until| {
            glob::Glob.find(&cx, serde_json::json!({"pattern": "*.txt"}).as_object().unwrap(), None, until)
        };
        for search in [&grep as &dyn Fn(&Until) -> Output, &glob] {
            let whole = search(&Until::within(SEARCH_LIMIT)).unwrap();
            assert_eq!(whole.lines().count(), 50);
            assert!(!whole.contains("incomplete"));
            let late = search(&Until::within(Duration::ZERO)).unwrap();
            assert!(late.contains("The search is incomplete: its 0 seconds were over"), "{late}");
            let stopped = Until::within(SEARCH_LIMIT);
            stopped.cancel.cancel();
            assert!(search(&stopped).unwrap().contains("incomplete: it was stopped"));
        }
    }
}

#[cfg(test)]
mod git_launch_tests {
    use super::*;

    fn approved(cwd: &Path, incomplete: bool) -> (Context, BashExecutionGrant, JsonObject) {
        let mut rules = crate::rules::Rules::default();
        rules.auto = true;
        rules.sandbox_mode = true;
        let mut cx = Context::new(cwd.to_owned()).require_bash_approval();
        let input = serde_json::json!({"command":"git --version", "outside_sandbox":true});
        let scope = crate::bash_approval::Scope::new(cwd, &rules, &input).unwrap();
        cx.bash_rules = Some(rules.shared());
        {
            let mut approvals = cx.bash_approvals.as_ref().unwrap().held();
            approvals.ready.insert("call".into(), crate::bash_approval::Ready::ByAnswer(scope));
            if incomplete {
                approvals.git.entry("call".into()).or_default().not_whole = Some("scan incomplete".into());
            }
        }
        let input = input.as_object().unwrap().clone();
        let grant = cx.bash_execution("call", &input).unwrap();
        (cx, grant, input)
    }

    #[test]
    fn preparing_the_grant_does_not_repeat_the_repository_scan() {
        let dir = tempfile::tempdir().unwrap();
        // Approval already inspected the project. Only the final launch gate needs a new scan.
        let (cx, grant, input) = crate::sandbox::scan::without_looks(|| approved(dir.path(), false));
        assert!(cx.recheck_git(&grant, &input).is_ok());
    }

    #[test]
    fn a_repository_planted_during_preparation_stops_git_at_launch() {
        let dir = tempfile::tempdir().unwrap();
        let (cx, grant, input) = approved(dir.path(), false);
        let gate = shells::LaunchGate::new(&cx, cx.shells.stop_epoch(), None, Some((&grant, &input)), None);
        gate.check().unwrap();
        std::fs::create_dir_all(dir.path().join("new/.git")).unwrap();
        let mut cmd = std::process::Command::new("git");
        cmd.arg("--version").current_dir(dir.path());
        let outcome = shells::spawn(&cx, "call", "git --version", None, cmd, None, &gate);
        let reason = outcome.err().expect("Git ran with a new repository");
        assert!(reason.contains("new") && reason.contains("Ask again"), "{reason}");
    }

    #[test]
    fn only_the_call_that_showed_an_incomplete_scan_warning_can_continue_after_one() {
        let dir = tempfile::tempdir().unwrap();
        for incomplete in [true, false] {
            let (cx, grant, input) = approved(dir.path(), incomplete);
            let result = crate::sandbox::scan::without_looks(|| cx.recheck_git(&grant, &input));
            assert_eq!(result.is_ok(), incomplete, "{result:?}");
        }
    }
}
