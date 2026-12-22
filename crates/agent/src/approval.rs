//! Asking first: Write, Edit and Bash wait for the user's answer unless a saved rule covers the
//! call (`crate::rules`); reads run unasked (docs/NATIVE-AGENT-PLAN.md, section 5).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::tool_approval::{ApprovalDecision, ToolApproval};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{ActionRequiredData, MessageContent, ToolRequest};

use crate::bash_approval::{Ready, Scope};
use crate::command_safety::Shell;
use crate::panics::{Held as _, Mutex};
use crate::sandbox::trust::Unknown;
use crate::store::Loaded;
use crate::tools::{ASKING, bash};

/// What a call's result says where no tool runs.
pub const REFUSED: &str = "This session does not run tools, so the call was not made.";

pub struct Policy {
    pub rules: crate::rules::SharedRules,
    pub cwd: std::path::PathBuf,
    /// No call runs ([`crate::Config::refuse_tools`]): each is refused here, before the tool step
    /// and without asking, so nothing pauses and nothing is read, written or started.
    pub refuse: bool,
    /// MCP tools that only read and run without asking, by session name.
    pub quiet: Vec<String>,
    /// `(server_name, server_fingerprint)` pairs of MCP servers configured for this session (B20).
    pub servers: Vec<(String, String)>,
    pub(crate) bash: Arc<std::sync::Mutex<crate::bash_approval::Approvals>>,
    /// Where a call a rule allowed is noted (not commands, which have `bash`), so it is checked
    /// again before it runs: the rules may have changed meanwhile, or a path's links.
    pub folder_calls: Arc<Mutex<HashSet<String>>>,
    /// The tools' own context, which knows Switch's settings folder: a file tool on it is refused
    /// here, without a card. Where nobody answers, the call is declined as any other that asks.
    pub(crate) own: Option<Arc<crate::tools::Context>>,
    /// Cached one-line ask reason per waiting call id, reused by the window without re-analyzing.
    pub reasons: Arc<Mutex<HashMap<String, String>>>,
    /// Nobody is there to ask: what would ask is declined here, in the same step, with this reason,
    /// and `declined` is told. The turn never pauses.
    pub unattended: Option<crate::config::Unattended>,
    pub declined: Box<dyn Fn(Pending) + Send + Sync>,
    /// Told that the model's answer is whole: from here on its calls run.
    pub answered: Box<dyn Fn() + Send + Sync>,
}

impl Policy {
    fn ask(&self, id: &str, name: &str, input: serde_json::Value) -> ApprovalDecision {
        let Some(unattended) = &self.unattended else {
            let mut approvals = self.bash.held();
            if approvals.unanswered.contains(&crate::bash_approval::unanswered_key(name, &input)) {
                approvals.waiting.remove(id);
                return ApprovalDecision::Deny { reason: crate::session::UNANSWERED_AGAIN.to_owned() };
            }
            return ApprovalDecision::Ask { prompt: None };
        };
        let reason = (unattended.0)(name, &input);
        (self.declined)(Pending { id: id.to_owned(), name: name.to_owned(), input });
        ApprovalDecision::Deny { reason }
    }

    fn set_reason(&self, id: &str, reason: Option<String>) {
        let mut map = self.reasons.lock().unwrap();
        match reason {
            Some(why) => {
                map.insert(id.to_owned(), why);
            }
            None => {
                map.remove(id);
            }
        }
    }
}

#[async_trait]
impl ToolApproval<Loaded> for Policy {
    async fn check(
        &self,
        _session: &Loaded,
        _conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalDecision>> {
        (self.answered)();
        if let Some(cx) = &self.own {
            crate::panics::point(cx.session_id(), "approval");
        }
        if self.refuse {
            return Ok(requests.iter().map(|_| ApprovalDecision::Deny { reason: REFUSED.to_owned() }).collect());
        }
        let mut decisions = Vec::with_capacity(requests.len());
        for r in requests {
            decisions.push(match &r.tool_call {
                Ok(call) => self.decide(&r.id, call).await,
                Err(_) => ApprovalDecision::Allow,
            });
        }
        Ok(decisions)
    }
}

/// What a look at the disk finds out about one call.
struct Found {
    /// It names Switch's own folder: refused whatever the rules say.
    own: Option<String>,
    allowed: bool,
    reason: Option<String>,
    /// For a command: what it would run with.
    scope: Option<Result<Scope, String>>,
    /// Before Git runs outside the sandbox: repositories the user has not approved.
    git: Option<Unknown>,
    /// The user allowed this command for the session.
    remembered: bool,
}

impl Policy {
    async fn decide(&self, id: &str, call: &rmcp::model::CallToolRequestParams) -> ApprovalDecision {
        let name = call.name.to_string();
        let reads = matches!(name.as_str(), "Read" | "Grep" | "Glob");
        let quiet = self.quiet.contains(&name);
        let asks = ASKING.contains(&name.as_str()) || name.starts_with(crate::mcp::PREFIX);
        if !reads && !asks {
            return ApprovalDecision::Allow;
        }
        let input = serde_json::Value::Object(call.arguments.clone().unwrap_or_default());
        let found = {
            // B7: the rules and approvals are copied, so no lock is held while the disk is looked at,
            // and that is done off the workers: the window writes to the rules, and a network folder
            // may not answer.
            let (rules, rev) = {
                let guard = self.rules.read().unwrap();
                (guard.clone(), self.rules.revision())
            };
            let session = self.bash.held().session.held().clone();
            let (cwd, servers, attended) = (self.cwd.clone(), self.servers.clone(), self.unattended.is_none());
            let own = self.own.clone().filter(|_| attended);
            let (name, call, input) = (name.clone(), call.clone(), input.clone());
            crate::runtime::on_disk(move || {
                let mut found =
                    Found { own: None, allowed: true, reason: None, scope: None, git: None, remembered: false };
                found.own = own.and_then(|cx| cx.refuses_own_folder(&name, call.arguments.as_ref()));
                if found.own.is_some() || quiet {
                    return found;
                }
                if reads {
                    found.reason = rules.ask_reason(&cwd, Shell::here(), &name, &input);
                    found.allowed = found.reason.is_none();
                    return found;
                }
                let command = name == bash::NAME;
                let project_ready =
                    !(rules.auto && command && !bash::outside(&input)) || crate::rules::project_ready_for_auto(&cwd);
                (found.allowed, found.reason) = rules.decide_call_with_project_ready(
                    &cwd,
                    Shell::here(),
                    &name,
                    &input,
                    servers.iter().map(|(s, fp)| (s.as_str(), fp.as_str())),
                    project_ready,
                );
                if command {
                    let scope = Scope::new_at(&cwd, &rules, rev, &input);
                    found.git = look_before_git(&cwd, &rules, &input);
                    if let Some(git) = found.git.as_ref().filter(|git| !git.is_empty()) {
                        found.allowed = false;
                        found.reason = Some(git.reason(&cwd));
                        found.scope = Some(scope);
                        return found;
                    }
                    found.remembered = !found.allowed
                        && rules.auto
                        && attended
                        && scope.as_ref().is_ok_and(|scope| session.covers(scope, &rules));
                    found.scope = Some(scope);
                }
                found
            })
            .await
        };
        let found = match found {
            Ok(found) => found,
            Err(reason) => return ApprovalDecision::Deny { reason },
        };
        if let Some(reason) = found.own {
            return ApprovalDecision::Deny { reason };
        }
        if quiet {
            return ApprovalDecision::Allow;
        }
        let Some(scope) = found.scope else {
            self.set_reason(id, found.reason);
            if !found.allowed {
                return self.ask(id, &name, input);
            }
            if !reads {
                self.folder_calls.lock().unwrap().insert(id.to_owned());
            }
            return ApprovalDecision::Allow;
        };
        let scope = match scope {
            Ok(scope) => scope,
            Err(reason) => return ApprovalDecision::Deny { reason },
        };
        {
            let mut approvals = self.bash.held();
            if let Some(cx) = &self.own {
                crate::panics::point(cx.session_id(), "approvals held");
            }
            approvals.ready.remove(id);
            approvals.waiting.remove(id);
            approvals.git.remove(id);
            if let Some(git) = found.git {
                approvals.git.insert(id.to_owned(), git);
            }
            if scope.is_outside_in_auto() && approvals.declined_outside.contains(&scope.key()) {
                return ApprovalDecision::Deny {
                    reason: "The user already declined running this command outside the sandbox in this turn. Do not \
                             ask again; continue without it or explain what could not be done."
                        .to_owned(),
                };
            }
            let ready = match (found.allowed, found.remembered) {
                (true, _) => Some(Ready::ByRule(scope.clone())),
                (_, true) => Some(Ready::ByAnswer(scope.clone())),
                _ => None,
            };
            if let Some(ready) = ready {
                approvals.ready.insert(id.to_owned(), ready);
                self.set_reason(id, None);
                return ApprovalDecision::Allow;
            }
            if self.unattended.is_none() {
                approvals.waiting.insert(id.to_owned(), scope);
            }
        }
        self.set_reason(id, found.reason);
        self.ask(id, &name, input)
    }
}

/// In Sandbox mode, for a Git command that is to run outside: what the user has to know first.
/// Reads all folders that sandboxed commands may write to, but the temporary ones and build caches.
pub(crate) fn look_before_git(
    cwd: &std::path::Path,
    rules: &crate::rules::Rules,
    input: &serde_json::Value,
) -> Option<Unknown> {
    let script = input["command"].as_str()?;
    if !(rules.auto && rules.sandbox_mode && bash::outside(input))
        || !crate::sandbox::trust::runs_git(Shell::here(), script, cwd)
    {
        return None;
    }
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let roots = crate::sandbox::guarded_folders(Some(&cwd), &rules.auto_writable);
    Some(crate::sandbox::trust::unknown(&roots, rules.approved_repositories.as_deref()))
}

/// A question waiting for the user: a call that asked and has no answer yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub id: String,
    pub name: String,
    pub input: serde_json::Value,
}

/// The calls waiting for an answer, in the order they were made. Only the current turn's, as the
/// approval step reads them: a model may use a call's id again in a later turn.
pub fn pending(conversation: &Conversation) -> Vec<Pending> {
    let Ok(messages) = oi_kit_agent::operation::messages_since_kickoff(conversation) else { return Vec::new() };
    let mut answered = HashSet::new();
    let mut responded = HashSet::new();
    for m in messages {
        for c in &m.content {
            match c {
                MessageContent::ActionRequired(a) => {
                    if let ActionRequiredData::ToolConfirmationResponse { id, .. } = &a.data {
                        answered.insert(id.clone());
                    }
                }
                MessageContent::ToolResponse(r) => {
                    responded.insert(r.id.clone());
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for m in messages.iter().filter(|m| !crate::history::inherited(m)) {
        for c in &m.content {
            if let MessageContent::ActionRequired(a) = c
                && let ActionRequiredData::ToolConfirmation { id, tool_name, arguments, .. } = &a.data
                && !answered.contains(id)
                && !responded.contains(id)
                && seen.insert(id.clone())
            {
                out.push(Pending {
                    id: id.clone(),
                    name: tool_name.clone(),
                    input: serde_json::Value::Object(arguments.clone()),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    /// B7: `Policy::check` drops the `LiveRules` read guard before running `project_ready_for_auto`
    /// on a blocking worker, so settings writes are never blocked behind a filesystem walk.
    #[test]
    fn approval_check_drops_rules_lock_before_project_scan() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_time().build().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let _sb = crate::sandbox::testing::SandboxOverride::availability(crate::sandbox::Availability::Ready);
            let rules = crate::rules::SharedRules::default();
            rules.write().unwrap().auto = true;
            let policy = Arc::new(Policy {
                cwd: dir.path().to_path_buf(),
                rules: rules.clone(),
                bash: Arc::default(),
                folder_calls: Arc::default(),
                own: None,
                reasons: Arc::default(),
                servers: Vec::new(),
                quiet: Vec::new(),
                refuse: false,
                unattended: None,
                declined: Box::new(|_| {}),
                answered: Box::new(|| {}),
            });
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let release_rx = std::sync::Mutex::new(release_rx);
            crate::rules::set_project_ready_hook(Some(Arc::new(move || {
                let _ = entered_tx.send(());
                release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .expect("rules write lock must succeed while project scan runs");
            })));
            struct HookReset;
            impl Drop for HookReset {
                fn drop(&mut self) {
                    crate::rules::set_project_ready_hook(None);
                }
            }
            let _reset = HookReset;

            let msg = oi_kit_provider_types::conversation::message::Message::assistant().with_tool_request(
                "call-b7",
                Ok(rmcp::model::CallToolRequestParams::new(bash::NAME.to_owned())
                    .with_arguments(serde_json::json!({"command": "echo ok"}).as_object().unwrap().clone())),
            );
            let req = match msg.content.into_iter().next().unwrap() {
                MessageContent::ToolRequest(r) => r,
                _ => unreachable!(),
            };

            let policy_task = policy.clone();
            let check_handle = tokio::spawn(async move {
                let loaded = Loaded::for_test();
                let conv = Conversation::empty();
                policy_task.check(&loaded, &conv, &[&req]).await.unwrap()
            });

            entered_rx.recv_timeout(Duration::from_secs(3)).expect("project scan did not start");
            // While `project_ready_for_auto` is paused in flight, writing `LiveRules` MUST NOT block.
            {
                let mut guard = rules.write().unwrap();
                guard.auto_network = true;
            }
            release_tx.send(()).unwrap();

            let decisions = check_handle.await.unwrap();
            assert!(matches!(decisions.as_slice(), [ApprovalDecision::Allow]));
        });
    }

    #[test]
    fn pending_deduplicates_duplicate_tool_confirmations_for_one_call_id() {
        use oi_kit_provider_types::conversation::message::Message;

        let args = serde_json::json!({"command": "echo hi"}).as_object().unwrap().clone();
        let ask1 = Message::assistant().with_content(MessageContent::action_required(
            "call-dup".to_owned(),
            "Bash".to_owned(),
            args.clone(),
            None,
        ));
        let ask2 = Message::assistant().with_content(MessageContent::action_required(
            "call-dup".to_owned(),
            "Bash".to_owned(),
            args.clone(),
            None,
        ));
        let other = Message::assistant().with_content(MessageContent::action_required(
            "call-other".to_owned(),
            "Write".to_owned(),
            serde_json::json!({"file_path": "a.txt", "content": "x"}).as_object().unwrap().clone(),
            None,
        ));
        let conv = Conversation::new_unvalidated([Message::user().with_text("go"), ask1, ask2, other]);
        let found = pending(&conv);
        let ids: Vec<&str> = found.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["call-dup", "call-other"]);
    }
}
