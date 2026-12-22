//! Asking first: Write, Edit and Bash wait for the user's answer unless a saved rule covers the
//! call (`crate::rules`); reads run unasked (docs/NATIVE-AGENT-PLAN.md, section 5).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::tool_approval::{ApprovalDecision, ToolApproval};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{ActionRequiredData, MessageContent, ToolRequest};

use crate::command_safety::Shell;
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
    /// Live tool provider, consulted per call to bind execution to the offered server/search
    /// snapshot and verify that quiet MCP approval still belongs to the unchanged server.
    pub tools: std::sync::Arc<crate::tools::Tools>,
    /// Fallback `(server_name, server_fingerprint)` pairs when `tools` has no live MCP handle.
    pub servers: Vec<(String, String)>,
    pub(crate) bash: Arc<Mutex<crate::bash_approval::Approvals>>,
    /// Where a Write or Edit a rule allowed is noted, so its path is checked again before it writes.
    pub folder_calls: Arc<Mutex<HashSet<String>>>,
    /// Cached one-line ask reason per waiting call id, reused by the window without re-analyzing.
    pub reasons: Arc<Mutex<HashMap<String, String>>>,
    /// Nobody is there to ask: what would ask is declined here, in the same step, with this reason,
    /// and `declined` is told. The turn never pauses.
    pub unattended: Option<crate::config::Unattended>,
    pub declined: Box<dyn Fn(Pending) + Send + Sync>,
}

impl Policy {
    fn ask(&self, id: &str, name: &str, input: serde_json::Value) -> ApprovalDecision {
        let Some(unattended) = &self.unattended else { return ApprovalDecision::Ask { prompt: None } };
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
        if self.refuse {
            return Ok(requests.iter().map(|_| ApprovalDecision::Deny { reason: REFUSED.to_owned() }).collect());
        }
        let mut decisions = Vec::with_capacity(requests.len());
        for r in requests {
            let decision = match &r.tool_call {
                Ok(call) if self.tools.bind_and_check_quiet(&r.id, &call.name) => ApprovalDecision::Allow,
                Ok(call) if matches!(call.name.as_ref(), "Read" | "Grep" | "Glob") => {
                    let input = serde_json::Value::Object(call.arguments.clone().unwrap_or_default());
                    let reason = self.rules.read().unwrap().ask_reason(&self.cwd, Shell::here(), &call.name, &input);
                    if reason.is_some() {
                        self.set_reason(&r.id, reason);
                        self.ask(&r.id, &call.name, input)
                    } else {
                        self.set_reason(&r.id, None);
                        ApprovalDecision::Allow
                    }
                }
                Ok(call) if ASKING.contains(&call.name.as_ref()) || call.name.starts_with(crate::mcp::PREFIX) => {
                    let input = serde_json::Value::Object(call.arguments.clone().unwrap_or_default());
                    // B7: snapshot rules briefly and drop the shared lock BEFORE any filesystem walk.
                    let (rules, rev) = {
                        let guard = self.rules.read().unwrap();
                        (guard.clone(), self.rules.revision())
                    };
                    let project_ready = if rules.auto && call.name == bash::NAME && !bash::outside(&input) {
                        let cwd = self.cwd.clone();
                        tokio::task::spawn_blocking(move || crate::rules::project_ready_for_auto(&cwd))
                            .await
                            .unwrap_or(false)
                    } else {
                        true
                    };
                    let bound_mcp = if call.name.starts_with(crate::mcp::PREFIX) {
                        self.tools.bound_mcp_current_fingerprint(&r.id)
                    } else {
                        None
                    };
                    let live_servers = match bound_mcp {
                        Some(Some(pair)) => Some(vec![pair]),
                        Some(None) => Some(Vec::new()),
                        None => self.tools.active_server_fingerprints(),
                    };
                    let servers = live_servers.as_deref().unwrap_or(&self.servers);
                    let (allowed, reason) = rules.decide_call_with_project_ready(
                        &self.cwd,
                        Shell::here(),
                        &call.name,
                        &input,
                        servers.iter().map(|(s, fp)| (s.as_str(), fp.as_str())),
                        project_ready,
                    );
                    if call.name == bash::NAME {
                        let scope = match crate::bash_approval::Scope::new_at(&self.cwd, &rules, rev, &input) {
                            Ok(scope) => scope,
                            Err(reason) => {
                                decisions.push(ApprovalDecision::Deny { reason });
                                continue;
                            }
                        };
                        let mut approvals = self.bash.lock().unwrap();
                        approvals.ready.remove(&r.id);
                        approvals.waiting.remove(&r.id);
                        if scope.is_outside_in_auto() && approvals.declined_outside.contains(&scope.key()) {
                            decisions.push(ApprovalDecision::Deny {
                                reason: "The user already declined running this command outside the sandbox in this \
                                         turn. Do not ask again; continue without it or explain what could not be \
                                         done."
                                    .to_owned(),
                            });
                            continue;
                        }
                        if allowed {
                            approvals.ready.insert(r.id.clone(), crate::bash_approval::Ready::ByRule(scope));
                            self.set_reason(&r.id, None);
                            decisions.push(ApprovalDecision::Allow);
                            continue;
                        }
                        if rules.auto && self.unattended.is_none() && approvals.is_remembered(&scope) {
                            approvals.ready.insert(r.id.clone(), crate::bash_approval::Ready::ByAnswer(scope));
                            self.set_reason(&r.id, None);
                            decisions.push(ApprovalDecision::Allow);
                            continue;
                        }
                        if self.unattended.is_none() {
                            approvals.waiting.insert(r.id.clone(), scope);
                        }
                    }
                    if allowed {
                        if call.name == "Write" || call.name == "Edit" {
                            self.folder_calls.lock().unwrap().insert(r.id.clone());
                        }
                        self.set_reason(&r.id, None);
                        ApprovalDecision::Allow
                    } else {
                        self.set_reason(&r.id, reason);
                        self.ask(&r.id, &call.name, input)
                    }
                }
                _ => ApprovalDecision::Allow,
            };
            if matches!(decision, ApprovalDecision::Deny { .. }) {
                self.tools.release_bound_call(&r.id);
            }
            decisions.push(decision);
        }
        Ok(decisions)
    }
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
                reasons: Arc::default(),
                servers: Vec::new(),
                tools: Arc::new(crate::tools::Tools::reading(Arc::new(crate::tools::Context::new(
                    dir.path().to_path_buf(),
                )))),
                refuse: false,
                unattended: None,
                declined: Box::new(|_| {}),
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
    fn unattended_denial_releases_bound_call_reference() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let rules = crate::rules::SharedRules::default();
            let search = crate::tools::SearchProvider {
                name: "S".into(),
                kind: crate::tools::SearchKind::SearXng,
                base_url: "http://127.0.0.1:9".into(),
                key: None,
            };
            let tools = Arc::new(
                crate::tools::Tools::reading(Arc::new(crate::tools::Context::new(dir.path().to_path_buf())))
                    .with_search(Some(search)),
            );
            let policy = Policy {
                cwd: dir.path().to_path_buf(),
                rules,
                bash: Arc::default(),
                folder_calls: Arc::default(),
                reasons: Arc::default(),
                servers: Vec::new(),
                tools: tools.clone(),
                refuse: false,
                unattended: Some(crate::config::Unattended(Arc::new(|_, _| "headless".into()))),
                declined: Box::new(|_| {}),
            };
            let msg = oi_kit_provider_types::conversation::message::Message::assistant().with_tool_request(
                "ws-deny",
                Ok(rmcp::model::CallToolRequestParams::new(crate::tools::search::NAME)
                    .with_arguments(serde_json::Map::new())),
            );
            let req = match msg.content.into_iter().next().unwrap() {
                MessageContent::ToolRequest(r) => r,
                _ => unreachable!(),
            };
            let loaded = Loaded::for_test();
            let conv = Conversation::empty();
            let decisions = policy.check(&loaded, &conv, &[&req]).await.unwrap();
            assert!(matches!(decisions.as_slice(), [ApprovalDecision::Deny { .. }]));
            assert_eq!(tools.bound_call_count(), 0, "denied call must not retain bound search/MCP references");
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
