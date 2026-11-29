//! Detect work the main session still expects to hear from. Starts can predate the chat tail,
//! so stream the main transcript without retaining conversation rows or opening output files.
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read as _};
use std::path::Path;

use serde_json::Value;

use super::{Background, ResultDetails, mcp_start, start, status, valid_id};
use crate::transcript::{
    ItemId, LineKind, MAX_LINE, blocks, chat, flag, incoming, message_line_with_meta, tail, tool_use,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundWork {
    Agent,
    Shell,
    Mcp,
}

#[derive(Clone, Copy)]
enum Call {
    Agent { background: bool },
    Shell,
    Mcp,
    Observe,
}

#[derive(Default)]
struct Work {
    calls: HashMap<String, Call>,
    agents: HashMap<String, Option<String>>,
    shells: HashMap<String, ItemId>,
    mcp: HashMap<String, ItemId>,
    // Reuse TaskOutput/TaskStop result parsing for shells and MCP tasks.
    lifecycle: Background,
}

pub fn open_background_work(path: &Path, cancelled: impl Fn() -> bool) -> io::Result<Option<BackgroundWork>> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if size > 2 * 1024 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript exceeds the 2 GiB handover limit"));
    }
    let mut reader = BufReader::new(file.take(size));
    let mut work = Work::default();
    let mut bytes = Vec::new();
    let mut offset = 0;
    loop {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Background work check stopped"));
        }
        let mut oversized = false;
        let (count, complete) = tail::bounded_line(&mut reader, &mut bytes, &mut oversized, MAX_LINE)?;
        if oversized {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript record exceeds 48 MiB"));
        }
        if !complete {
            if count != 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript has a partial record"));
            }
            return Ok(work.open());
        }
        if let Some((kind, record)) = message_line_with_meta(&bytes)
            && !["isSidechain", "isCompactSummary", "isApiErrorMessage"].iter().any(|key| flag(&record, key))
            && record["parent_tool_use_id"].is_null()
            && record["parentToolUseId"].is_null()
        {
            work.record(offset, kind, &record);
        }
        offset += count;
        bytes.clear();
    }
}

impl Work {
    fn record(&mut self, offset: u64, kind: LineKind, record: &Value) {
        if let Some(payload) = incoming::task_payload(kind, record) {
            let field = |name| incoming::field(payload, name);
            if field("status").and_then(|s| status(s, None)).is_some() {
                self.ended(field("task-id"), field("tool-use-id"));
            }
            return;
        }
        if kind == LineKind::System && record["subtype"] == "task_notification" {
            if record["status"].as_str().and_then(|s| status(s, None)).is_some() {
                self.ended(record["task_id"].as_str().or(record["taskId"].as_str()), None);
            }
            return;
        }
        if flag(record, "isMeta") {
            return;
        }
        let content = &record["message"]["content"];
        if kind == LineKind::Assistant {
            for (block, (tool, name, input)) in blocks(content).filter_map(tool_use).enumerate() {
                let at = ItemId { offset, block };
                let call = match name {
                    "Agent" | "Task" => Call::Agent { background: input["run_in_background"] == true },
                    "Bash" | "PowerShell" => Call::Shell,
                    "TaskOutput" | "TaskStop" | "KillShell" | "BashOutput" => {
                        self.lifecycle.tool(tool, at, name, input, None);
                        Call::Observe
                    }
                    _ if name.starts_with("mcp__") => Call::Mcp,
                    _ => continue,
                };
                self.calls.insert(tool.into(), call);
            }
        } else if kind == LineKind::User {
            let mut results =
                blocks(content).enumerate().filter(|(_, block)| block["type"] == "tool_result").peekable();
            let first = results.next();
            let structured = if results.peek().is_none() { &record["toolUseResult"] } else { &Value::Null };
            for (block, result) in first.into_iter().chain(results) {
                let Some(tool) = result["tool_use_id"].as_str() else { continue };
                let Some(call) = self.calls.remove(tool) else { continue };
                if result["is_error"] != true {
                    self.result(ItemId { offset, block }, tool, call, &result["content"], structured);
                }
            }
        }
    }

    fn result(&mut self, at: ItemId, tool: &str, call: Call, content: &Value, structured: &Value) {
        match call {
            Call::Agent { background }
                if structured["status"] == "async_launched"
                    || structured["isAsync"] == true
                    || background && structured.is_null() =>
            {
                let id = structured["agentId"].as_str().filter(|id| valid_id(id));
                self.agents.insert(tool.into(), id.map(str::to_owned));
            }
            Call::Shell => {
                if let Some(shell) =
                    start("", structured).or_else(|| chat::result_text(content).find_map(|s| start(s, structured)))
                {
                    self.shells.insert(shell.id, at);
                }
            }
            Call::Mcp => {
                if let Some((_, _, id)) = chat::result_text(content).find_map(mcp_start) {
                    self.mcp.insert(id.into(), at);
                }
            }
            Call::Observe => {
                let details = ResultDetails { text: super::bounded_text(content), timestamp: None };
                self.lifecycle.result(tool, at, &details, structured, true);
                if let Some((id, true)) = self.lifecycle.observers.get(tool)
                    && self.lifecycle.status.get(id).is_some_and(|(ended, _, _)| *ended == at)
                {
                    self.agents.retain(|_, task| task.as_deref() != Some(id));
                    self.mcp.remove(id);
                }
            }
            _ => {}
        }
    }

    fn ended(&mut self, task: Option<&str>, tool: Option<&str>) {
        if let Some(id) = task {
            self.shells.remove(id);
            self.mcp.remove(id);
            self.agents.retain(|_, task| task.as_deref() != Some(id));
        }
        if let Some(tool) = tool {
            self.agents.remove(tool);
        }
    }

    fn open(&self) -> Option<BackgroundWork> {
        if self.mcp.iter().any(|(id, at)| self.lifecycle.mcp_ends.get(id).is_none_or(|end| end.at <= *at)) {
            Some(BackgroundWork::Mcp)
        } else if !self.agents.is_empty() {
            Some(BackgroundWork::Agent)
        } else if self
            .shells
            .iter()
            .any(|(id, start)| self.lifecycle.status.get(id).is_none_or(|(end, _, _)| end <= start))
        {
            Some(BackgroundWork::Shell)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::TempDir;
    use serde_json::json;
    use std::io::Write;

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}})
    }

    fn result(id: &str, content: Value, data: Value) -> Value {
        json!({"type":"user","toolUseResult":data,"message":{"content":[
            {"type":"tool_result","tool_use_id":id,"content":content}]}})
    }

    fn notify(id: &str, status: &str) -> Value {
        json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":
            format!("<task-notification>\n<task-id>{id}</task-id>\n<status>{status}</status>\n</task-notification>")}})
    }

    #[test]
    fn old_launches_stay_open_until_their_own_terminal_notification() {
        let dir = TempDir::new("background-watch");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |value: Value| writeln!(file, "{value}").unwrap();
        append(notify("mcp-id", "completed")); // Before the launch doesn't close it.
        append(call("mcp", "mcp__opencode__opencode_run", json!({})));
        append(result(
            "mcp",
            json!([{"type":"text","text":
                "MCP tool \"opencode/opencode_run\" started server-side task job_fixture. It was moved to the background as task mcp-id and keeps running on the server."
            }]),
            Value::Null,
        ));
        append(call("agent", "Agent", json!({"run_in_background": false})));
        append(result("agent", json!("Async agent launched"), json!({"status":"async_launched","agentId":"agent-id"})));
        append(call("shell", "PowerShell", json!({"run_in_background":true})));
        append(result(
            "shell",
            json!("Command running in background with ID: shell-id. Output is being written to: C:\\fixture\\out"),
            Value::Null,
        ));
        append(json!({"type":"assistant","message":{"content":"x".repeat(530 * 1024),"stop_reason":"end_turn"}}));
        let open = || open_background_work(&path, || false).unwrap();
        assert_eq!(open(), Some(BackgroundWork::Mcp));
        append(notify("some-other-id", "completed"));
        append(notify("mcp-id", "running"));
        assert_eq!(open(), Some(BackgroundWork::Mcp));
        append(notify("mcp-id", "failed"));
        assert_eq!(open(), Some(BackgroundWork::Agent));
        append(notify("agent-id", "killed"));
        assert_eq!(open(), Some(BackgroundWork::Shell));
        append(notify("shell-id", "completed"));
        assert_eq!(open(), None);
        assert!(open_background_work(&path, || true).is_err(), "an interrupted check never reports all clear");
    }

    #[test]
    fn tool_results_without_the_matching_launch_do_not_count_as_background_work() {
        let dir = TempDir::new("not-background-watch");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let fake =
            "MCP tool \"fixture/job\" started server-side task job. It was moved to the background as task other.";
        for record in [
            call("read", "Read", json!({})),
            result("read", json!(fake), Value::Null),
            call("agent", "Agent", json!({"run_in_background":true})),
            result("agent", json!("finished"), json!({"status":"completed","agentId":"agent"})),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":fake}]}}),
        ] {
            writeln!(file, "{record}").unwrap();
        }
        assert_eq!(open_background_work(&path, || false).unwrap(), None);
        write!(file, "{{").unwrap();
        assert!(open_background_work(&path, || false).is_err());
    }
}
