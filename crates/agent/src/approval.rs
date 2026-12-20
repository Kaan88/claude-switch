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

pub(crate) type SessionCommands = std::sync::Arc<std::sync::Mutex<HashSet<(String, bool)>>>;

pub(crate) fn session_command(input: &serde_json::Value) -> Option<(String, bool)> {
    Some((input["command"].as_str()?.to_owned(), bash::outside(input)))
}

pub struct Policy {
    pub rules: crate::rules::SharedRules,
    pub cwd: std::path::PathBuf,
    /// MCP tools that only read and run without asking, by session name.
    pub quiet: Vec<String>,
    /// Where a Bash call allowed only by auto mode is noted, so it runs sandboxed or not at all.
    pub sandboxed_calls: std::sync::Arc<std::sync::Mutex<HashSet<String>>>,
    /// Where a Write or Edit a rule allowed is noted, so its path is checked again before it writes.
    pub folder_calls: std::sync::Arc<std::sync::Mutex<HashSet<String>>>,
    pub(crate) session_commands: SessionCommands,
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
}

#[async_trait]
impl ToolApproval<Loaded> for Policy {
    async fn check(
        &self,
        _session: &Loaded,
        _conversation: &Conversation,
        requests: &[&ToolRequest],
    ) -> Result<Vec<ApprovalDecision>> {
        Ok(requests
            .iter()
            .map(|r| match &r.tool_call {
                Ok(call) if self.quiet.iter().any(|q| *q == call.name) => ApprovalDecision::Allow,
                Ok(call) if ASKING.contains(&call.name.as_ref()) || call.name.starts_with(crate::mcp::PREFIX) => {
                    let input = serde_json::Value::Object(call.arguments.clone().unwrap_or_default());
                    let shell = crate::command_safety::Shell::here();
                    let rules = self.rules.read().unwrap();
                    if rules.auto
                        && self.unattended.is_none()
                        && call.name == bash::NAME
                        && let Some(key) = session_command(&input)
                        && (key.1 || crate::sandbox::available().is_ok())
                        && self.session_commands.lock().unwrap().contains(&key)
                    {
                        if !key.1 {
                            self.sandboxed_calls.lock().unwrap().insert(r.id.clone());
                        }
                        return ApprovalDecision::Allow;
                    }
                    if rules.allows(&self.cwd, shell, &call.name, &input) {
                        if rules.allows_only_sandboxed(&self.cwd, shell, &call.name, &input) {
                            self.sandboxed_calls.lock().unwrap().insert(r.id.clone());
                        }
                        if call.name == "Write" || call.name == "Edit" {
                            self.folder_calls.lock().unwrap().insert(r.id.clone());
                        }
                        ApprovalDecision::Allow
                    } else {
                        drop(rules);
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
    for m in messages {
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
