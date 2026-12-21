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
    /// MCP tools that only read and run without asking, by session name.
    pub quiet: Vec<String>,
    /// `(server_name, server_fingerprint)` pairs of MCP servers configured for this session (B20).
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
        Ok(requests
            .iter()
            .map(|r| match &r.tool_call {
                Ok(call) if self.quiet.iter().any(|q| *q == call.name) => ApprovalDecision::Allow,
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
                    let rules = self.rules.read().unwrap();
                    let (allowed, reason) = rules.decide_call(
                        &self.cwd,
                        Shell::here(),
                        &call.name,
                        &input,
                        self.servers.iter().map(|(s, fp)| (s.as_str(), fp.as_str())),
                    );
                    if call.name == bash::NAME {
                        let scope = match crate::bash_approval::Scope::new(&self.cwd, &rules, &input) {
                            Ok(scope) => scope,
                            Err(reason) => return ApprovalDecision::Deny { reason },
                        };
                        let mut approvals = self.bash.lock().unwrap();
                        approvals.ready.remove(&r.id);
                        approvals.waiting.remove(&r.id);
                        if allowed || (rules.auto && self.unattended.is_none() && approvals.remembered.contains(&scope))
                        {
                            approvals.ready.insert(r.id.clone(), crate::bash_approval::Ready::ByRule(scope));
                            self.set_reason(&r.id, None);
                            return ApprovalDecision::Allow;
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
                        drop(rules);
                        self.set_reason(&r.id, reason);
                        self.ask(&r.id, &call.name, input)
                    }
                }
                _ => ApprovalDecision::Allow,
            })
            .collect())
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
