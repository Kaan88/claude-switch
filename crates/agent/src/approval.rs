//! Asking first: Write, Edit and Bash wait for the user's answer unless a saved rule covers the
//! call (`crate::rules`); reads run unasked (docs/NATIVE-AGENT-PLAN.md, section 5).

use std::collections::HashSet;

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::tool_approval::{ApprovalDecision, ToolApproval};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{ActionRequiredData, MessageContent, ToolRequest};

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
    pub(crate) bash: std::sync::Arc<std::sync::Mutex<crate::bash_approval::Approvals>>,
    /// Where a Write or Edit a rule allowed is noted, so its path is checked again before it writes.
    pub folder_calls: std::sync::Arc<std::sync::Mutex<HashSet<String>>>,
    /// Nobody is there to ask: what would ask is declined here, in the same step, with this reason,
    /// and `declined` is told. The turn never pauses.
    pub unattended: Option<crate::config::Unattended>,
    pub declined: Box<dyn Fn(Pending) + Send + Sync>,
}

impl Policy {
    fn ask(&self, id: &str, name: &str, input: serde_json::Value, prompt: Option<String>) -> ApprovalDecision {
        let Some(unattended) = &self.unattended else { return ApprovalDecision::Ask { prompt } };
        let reason = match prompt {
            Some(why) => why,
            None => (unattended.0)(name, &input),
        };
        (self.declined)(Pending { id: id.to_owned(), name: name.to_owned(), input });
        ApprovalDecision::Deny { reason }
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
                Ok(call) if self.quiet.iter().any(|q| *q == call.name) => ApprovalDecision::Allow,
                Ok(call) if ASKING.contains(&call.name.as_ref()) || call.name.starts_with(crate::mcp::PREFIX) => {
                    let input = serde_json::Value::Object(call.arguments.clone().unwrap_or_default());
                    let shell = crate::command_safety::Shell::here();
                    // B7: snapshot rules briefly and drop the shared lock BEFORE any filesystem walk.
                    let (rules, rev) = {
                        let guard = self.rules.read().unwrap();
                        (guard.clone(), self.rules.revision())
                    };
                    let project_check = if rules.auto && call.name == bash::NAME && !bash::outside(&input) {
                        let cwd = self.cwd.clone();
                        let extra = rules.auto_writable.clone();
                        tokio::task::spawn_blocking(move || crate::rules::project_ready_for_auto(&cwd, &extra))
                            .await
                            .unwrap_or_else(|_| Err("Auto mode project check did not finish.".into()))
                    } else {
                        Ok(())
                    };
                    let project_ready = project_check.is_ok();
                    let project_reason = project_check.err();
                    let allowed = rules.allows_with_project_ready(&self.cwd, shell, &call.name, &input, project_ready);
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
                        if allowed || (rules.auto && self.unattended.is_none() && approvals.is_remembered(&scope)) {
                            approvals.ready.insert(r.id.clone(), crate::bash_approval::Ready::ByRule(scope));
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
                        ApprovalDecision::Allow
                    } else {
                        self.ask(&r.id, &call.name, input, project_reason)
                    }
                }
                _ => ApprovalDecision::Allow,
            };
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
    for m in messages.iter().filter(|m| !crate::history::inherited(m)) {
        for c in &m.content {
            if let MessageContent::ActionRequired(a) = c
                && let ActionRequiredData::ToolConfirmation { id, tool_name, arguments, .. } = &a.data
                && !answered.contains(id)
                && !responded.contains(id)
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
                quiet: Vec::new(),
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

    /// B8: a file in the project or an extra writable folder that has a hard link outside all
    /// writable roots makes auto mode ask with the example file and reason; internal hard links
    /// (such as Cargo `target` artifacts) remain allowed.
    #[cfg(windows)]
    #[test]
    fn external_hardlink_causes_auto_mode_to_ask_with_example_file_while_internal_allows() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_time().build().unwrap();
        rt.block_on(async {
            let root = tempfile::tempdir().unwrap();
            let proj = root.path().join("proj");
            let extra = root.path().join("extra");
            let outside = root.path().join("outside");
            std::fs::create_dir_all(proj.join("target")).unwrap();
            std::fs::create_dir_all(&extra).unwrap();
            std::fs::create_dir_all(&outside).unwrap();

            // Internal hard link inside project + extra writable: MUST allow automatically.
            let target_a = proj.join("target").join("dep.rmeta");
            let target_b = proj.join("target").join("dep_copy.rmeta");
            let extra_c = extra.join("dep_extra.rmeta");
            std::fs::write(&target_a, b"ok").unwrap();
            std::fs::hard_link(&target_a, &target_b).unwrap();
            std::fs::hard_link(&target_a, &extra_c).unwrap();

            let _sb = crate::sandbox::testing::SandboxOverride::availability(crate::sandbox::Availability::Ready);
            let rules = crate::rules::SharedRules::default();
            {
                let mut g = rules.write().unwrap();
                g.auto = true;
                g.auto_writable = vec![extra.clone()];
            }
            let policy = Policy {
                cwd: proj.clone(),
                rules: rules.clone(),
                bash: Arc::default(),
                folder_calls: Arc::default(),
                quiet: Vec::new(),
                refuse: false,
                unattended: None,
                declined: Box::new(|_| {}),
            };
            let make_req = |id: &str| {
                let msg = oi_kit_provider_types::conversation::message::Message::assistant().with_tool_request(
                    id,
                    Ok(rmcp::model::CallToolRequestParams::new(bash::NAME.to_owned())
                        .with_arguments(serde_json::json!({"command": "echo ok"}).as_object().unwrap().clone())),
                );
                match msg.content.into_iter().next().unwrap() {
                    MessageContent::ToolRequest(r) => r,
                    _ => unreachable!(),
                }
            };

            let loaded = Loaded::for_test();
            let conv = Conversation::empty();
            let req1 = make_req("call-b8-internal");
            let d1 = policy.check(&loaded, &conv, &[&req1]).await.unwrap();
            assert!(matches!(d1.as_slice(), [ApprovalDecision::Allow]), "internal hard links must allow: {d1:?}");

            // Add an external hard link in the project: MUST ask and name the file + reason.
            let outside_file = outside.join("victim.txt");
            std::fs::write(&outside_file, b"secret").unwrap();
            std::fs::hard_link(&outside_file, proj.join("escape_link.txt")).unwrap();

            let req2 = make_req("call-b8-external");
            let d2 = policy.check(&loaded, &conv, &[&req2]).await.unwrap();
            match d2.as_slice() {
                [ApprovalDecision::Ask { prompt: Some(reason) }] => {
                    assert!(reason.contains("escape_link.txt"), "must name example file: {reason}");
                    assert!(reason.contains("hard link outside"), "must explain reason: {reason}");
                }
                other => panic!("expected Ask with example file and reason, got: {other:?}"),
            }
        });
    }
}
