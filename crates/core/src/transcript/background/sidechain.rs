//! The background work an agent started in its own transcript (`subagents/agent-<id>.jsonl`), and
//! which of it is still open. An agent that gave its final answer while this is not empty is
//! waiting on its own background work, also when the session's notice saying so was lost (owner,
//! 2026-12-01). The launches are read as the main session's are: a shell's `backgroundTaskId`, a
//! Monitor's "Monitor started (task X, ...)", an agent's or workflow's `async_launched`; a
//! `<task-notification>` or a TaskStop in the same file closes one.
use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

use super::{
    agent_end_status, delivery_header, expired_monitor, monitor_start, start, status, stopped_id, valid_id,
    waiting_notice,
};
use crate::transcript::{AgentEnd, LineKind, blocks, chat, flag, incoming, message_line_with_meta, tool_use};

/// The most calls and launches kept: an agent's own file can be long.
const KEEP: usize = 512;

enum Call {
    /// A call that may start background work; whether it asked to run there.
    Launch {
        asked: bool,
        /// The name an agent was launched with, which a SendMessage may address it by.
        name: Option<String>,
    },
    Monitor,
    Stop(String),
}

#[derive(Default)]
pub(in crate::transcript) struct Sidechain {
    calls: HashMap<String, Call>,
    open: BTreeSet<String>,
    /// What the newest notice in this file says of each task it names: an end, or `None` for
    /// "is waiting on its own background work". An agent that launched another gets that one's
    /// notices here, not in the session (an agent's end can be read nowhere else).
    notes: HashMap<String, Option<AgentEnd>>,
    /// The agents this file launched by name, to their ids.
    names: HashMap<String, String>,
}

impl Sidechain {
    /// Work started in the background that nothing in the file has closed.
    pub(in crate::transcript) fn open(&self) -> bool {
        !self.open.is_empty()
    }

    /// Every task this file's newest notice says ended.
    pub(in crate::transcript) fn agent_ends(&self) -> impl Iterator<Item = (&str, AgentEnd)> {
        self.notes.iter().filter_map(|(id, end)| Some((id.as_str(), (*end)?)))
    }

    fn note(&mut self, id: &str, end: Option<AgentEnd>) {
        if !valid_id(id) {
            return;
        }
        if self.notes.len() >= KEEP && !self.notes.contains_key(id) {
            self.notes.clear();
        }
        self.notes.insert(id.into(), end);
    }

    /// A SendMessage to an agent, by its id or the name this file launched it with: an end the
    /// file noted for it no longer holds, as the session's own notices do not after one (the
    /// message revives it). Its own file says whether it runs or waits until its next notice.
    fn sent(&mut self, to: &str) {
        let id = self.names.get(to).cloned().unwrap_or_else(|| to.to_owned());
        if self.notes.get(&id).is_some_and(Option::is_some) {
            self.notes.remove(&id);
        }
    }

    pub(in crate::transcript) fn line(&mut self, bytes: &[u8]) {
        let Some((kind, value)) = message_line_with_meta(bytes) else { return };
        if self.notifications(kind, &value) {
            return;
        }
        if kind == LineKind::System && value["subtype"] == "task_notification" {
            let task = value["task_id"].as_str().or(value["taskId"].as_str());
            if let Some(id) = task {
                if waiting_notice(value["summary"].as_str(), value["note"].as_str()) {
                    self.note(id, None);
                } else if let Some(end) = value["status"].as_str().and_then(agent_end_status) {
                    self.note(id, Some(end));
                }
            }
            if !waiting_notice(value["summary"].as_str(), value["note"].as_str())
                && value["status"].as_str().and_then(|s| status(s, None)).is_some()
                && let Some(id) = value["task_id"].as_str().or(value["taskId"].as_str())
            {
                self.open.remove(id);
            }
            return;
        }
        if flag(&value, "isMeta") {
            return;
        }
        let content = &value["message"]["content"];
        match kind {
            LineKind::Assistant => {
                for (id, name, input) in blocks(content).filter_map(tool_use) {
                    let call = match name {
                        "Bash" | "PowerShell" | "Agent" | "Task" => Call::Launch {
                            asked: input["run_in_background"] == true,
                            name: input["name"].as_str().filter(|s| !s.is_empty() && s.len() <= 128).map(str::to_owned),
                        },
                        "SendMessage" => {
                            self.sent(input["to"].as_str().or(input["recipient"].as_str()).unwrap_or_default());
                            continue;
                        }
                        "Monitor" => Call::Monitor,
                        "Workflow" => Call::Launch { asked: true, name: None },
                        "TaskStop" | "KillShell" => {
                            match input["task_id"].as_str().or(input["shell_id"].as_str()).filter(|id| valid_id(id)) {
                                Some(task) => Call::Stop(task.into()),
                                None => continue,
                            }
                        }
                        _ => continue,
                    };
                    if self.calls.len() >= KEEP {
                        self.calls.clear();
                    }
                    self.calls.insert(id.into(), call);
                }
            }
            LineKind::User => {
                let structured = if blocks(content).filter(|b| b["type"] == "tool_result").count() == 1 {
                    &value["toolUseResult"]
                } else {
                    &Value::Null
                };
                for block in blocks(content).filter(|b| b["type"] == "tool_result") {
                    let Some(call) = block["tool_use_id"].as_str().and_then(|id| self.calls.remove(id)) else {
                        continue;
                    };
                    if flag(block, "is_error") {
                        continue;
                    }
                    self.result(&call, &block["content"], structured);
                }
            }
            _ => {}
        }
    }

    /// Every `<task-notification>` in a record, whatever banner Claude Code put before it and
    /// however many it joined into one record (the agent's file holds several at once).
    fn notifications(&mut self, kind: LineKind, value: &Value) -> bool {
        let content = &value["message"]["content"];
        let texts: Vec<&str> = match kind {
            LineKind::User => {
                content.as_str().into_iter().chain(blocks(content).filter_map(|b| b["text"].as_str())).collect()
            }
            LineKind::Attachment => value["attachment"]["prompt"].as_str().into_iter().collect(),
            _ => return false,
        };
        let mut found = false;
        for text in texts {
            for part in text.split("<task-notification>").skip(1) {
                found = true;
                self.notified(part.split("</task-notification>").next().unwrap_or(part));
            }
        }
        found
    }

    fn notified(&mut self, payload: &str) {
        let head = delivery_header(payload);
        if waiting_notice(incoming::field(head, "summary"), incoming::field(head, "note")) {
            if let Some(id) = incoming::field(head, "task-id") {
                self.note(id, None);
            }
            return;
        }
        if let Some((id, end)) =
            incoming::field(head, "task-id").zip(incoming::field(head, "status").and_then(agent_end_status))
        {
            self.note(id, Some(end));
        }
        if let Some((id, _)) =
            incoming::field(head, "task-id").zip(incoming::field(head, "status").and_then(|s| status(s, None)))
        {
            self.open.remove(id);
        } else if let Some(id) = expired_monitor(payload) {
            // A monitor that ran out writes no status, only this event (recorded in 2.1.332).
            self.open.remove(id);
        }
    }

    fn result(&mut self, call: &Call, content: &Value, structured: &Value) {
        let launched = match call {
            Call::Monitor => {
                chat::result_text(content).find_map(|text| monitor_start(text, structured)).map(|(id, _)| id.to_owned())
            }
            Call::Launch { asked, .. } => {
                start(content, structured).filter(|start| start.sure || *asked).map(|start| start.id).or_else(|| {
                    if structured["status"] != "async_launched" {
                        return None;
                    }
                    match structured["taskType"].as_str() {
                        Some("local_workflow") => structured["taskId"].as_str(),
                        None => structured["agentId"].as_str(),
                        Some(_) => None,
                    }
                    .map(str::to_owned)
                })
            }
            Call::Stop(task) => {
                if chat::result_text(content).any(|text| stopped_id(text, structured, task)) {
                    self.open.remove(task);
                }
                None
            }
        };
        if let Some(id) = launched.filter(|id| valid_id(id)) {
            if let Call::Launch { name: Some(name), .. } = call {
                if self.names.len() >= KEEP {
                    self.names.clear();
                }
                self.names.insert(name.clone(), id.clone());
            }
            if self.open.len() >= KEEP {
                self.open.clear();
            }
            self.open.insert(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feed(side: &mut Sidechain, value: Value) {
        side.line(value.to_string().as_bytes());
    }

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}})
    }

    fn monitor(side: &mut Sidechain, call_id: &str, task: &str) {
        feed(side, call(call_id, "Monitor", json!({})));
        feed(
            side,
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":call_id,
            "content":format!("Monitor started (task {task}, expires in 10m unless the source ends first)")}]}}),
        );
    }

    #[test]
    fn a_monitor_stays_open_until_its_notification_names_it() {
        let mut side = Sidechain::default();
        monitor(&mut side, "m1", "bl9vuo19t");
        monitor(&mut side, "m2", "b894ymotx");
        assert!(side.open());
        let note = |id: &str, status: &str| {
            json!({"type":"user","message":{"content":format!(
                "[SYSTEM NOTIFICATION - NOT USER INPUT]\n\n<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n<summary>Monitor done</summary>\n</task-notification>")}})
        };
        feed(&mut side, note("bl9vuo19t", "completed"));
        assert!(side.open());
        feed(&mut side, note("b894ymotx", "completed"));
        assert!(!side.open());
    }

    #[test]
    fn a_monitor_that_expired_is_closed_by_its_event_without_a_status() {
        let mut side = Sidechain::default();
        monitor(&mut side, "m1", "beh9o7uu1");
        let event = |text: &str| {
            json!({"type":"user","message":{"content":format!(
                "<task-notification>
<task-id>beh9o7uu1</task-id>
<summary>Monitor event: \"wait for tests\"</summary>
<event>{text}</event>
</task-notification>")}})
        };
        feed(&mut side, event("a line it matched"));
        assert!(side.open(), "an ordinary event leaves the monitor open");
        feed(
            &mut side,
            event("[Monitor expired after 5s with no events delivered. Re-arm it if you still need the watch.]"),
        );
        assert!(!side.open());
    }

    #[test]
    fn shell_agent_and_workflow_launches_and_a_stop_are_read_like_the_sessions() {
        let mut side = Sidechain::default();
        feed(&mut side, call("s", "Bash", json!({"command":"x","run_in_background":true})));
        feed(
            &mut side,
            json!({"type":"user","toolUseResult":{"backgroundTaskId":"sh1"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"s","content":"started"}]}}),
        );
        feed(&mut side, call("a", "Agent", json!({"run_in_background":true})));
        feed(
            &mut side,
            json!({"type":"user","toolUseResult":{"status":"async_launched","agentId":"ag1"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"launched"}]}}),
        );
        feed(&mut side, call("w", "Workflow", json!({})));
        feed(
            &mut side,
            json!({"type":"user","toolUseResult":{"status":"async_launched","taskId":"wf1","taskType":"local_workflow"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"w","content":"launched"}]}}),
        );
        assert_eq!(side.open.iter().map(String::as_str).collect::<Vec<_>>(), ["ag1", "sh1", "wf1"]);
        feed(&mut side, call("k", "TaskStop", json!({"task_id":"sh1"})));
        feed(
            &mut side,
            json!({"type":"user","toolUseResult":{"task_id":"sh1","task_type":"local_bash"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"k","content":"Successfully stopped task: sh1"}]}}),
        );
        assert_eq!(side.open.iter().map(String::as_str).collect::<Vec<_>>(), ["ag1", "wf1"]);
    }

    /// A SendMessage after an agent's end notice revives it: the end no longer holds, by id or by
    /// the name it was launched with, until a newer notice ends it again.
    #[test]
    fn a_send_message_after_an_agents_end_takes_the_end_back() {
        let ended = |id: &str| {
            json!({"type":"user","message":{"content":format!(
                "<task-notification>\n<task-id>{id}</task-id>\n<status>completed</status>\n<summary>done</summary>\n</task-notification>")}})
        };
        let ends = |side: &Sidechain| side.agent_ends().map(|(id, _)| id.to_owned()).collect::<Vec<_>>();
        let mut side = Sidechain::default();
        feed(&mut side, call("a", "Agent", json!({"run_in_background":true,"name":"helper"})));
        feed(
            &mut side,
            json!({"type":"user","toolUseResult":{"status":"async_launched","agentId":"ag1"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"launched"}]}}),
        );
        feed(&mut side, ended("ag1"));
        feed(&mut side, ended("ag2"));
        assert_eq!(ends(&side).len(), 2);
        feed(&mut side, call("s1", "SendMessage", json!({"to":"helper","message":"one more"})));
        feed(&mut side, call("s2", "SendMessage", json!({"to":"ag2","message":"and you"})));
        assert!(ends(&side).is_empty(), "both revived");
        feed(&mut side, ended("ag1"));
        assert_eq!(ends(&side), ["ag1"], "a newer notice ends it again");
    }

    #[test]
    fn a_shell_that_stayed_in_the_foreground_is_not_open_work() {
        let mut side = Sidechain::default();
        feed(&mut side, call("s", "Bash", json!({"command":"ls"})));
        feed(
            &mut side,
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"s",
            "content":"Command running in background with ID: fake. Output is being written to: x"}]}}),
        );
        assert!(!side.open());
    }
}
