//! Detect work the main session still expects to hear from. Starts can predate the chat tail,
//! so stream the main transcript without retaining conversation rows or opening output files.
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{agent_waiting, mcp_start, start, status, status_xml, stopped_id, valid_id};
use crate::transcript::{LineKind, blocks, chat, flag, incoming, message_line_with_meta, tail, tool_use};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundWork {
    Agent,
    Shell,
    Mcp,
}

enum Call {
    Agent { background: bool },
    Shell,
    Mcp,
    Send(String),
    Observe { task: String, stop: bool },
}

#[derive(Default)]
struct Work {
    calls: HashMap<String, Call>,
    /// Agent id (if known) by the call that began its current run. A resume gets its own call id.
    agents: HashMap<String, String>,
    known_agents: std::collections::HashSet<String>,
    shells: std::collections::HashSet<String>,
    mcp: std::collections::HashSet<String>,
}

pub struct BackgroundWatch {
    path: PathBuf,
    floor: u64,
    tail: tail::Tail,
    work: Work,
    unreadable: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BackgroundProgress {
    Scanning,
    Ready(Option<BackgroundWork>),
}

impl BackgroundWatch {
    pub fn new(path: &Path, floor: u64) -> io::Result<Self> {
        Ok(Self {
            path: path.into(),
            floor,
            tail: tail::Tail::from_offset(path, floor)?,
            work: Work::default(),
            unreadable: false,
        })
    }

    pub fn matches(&self, path: &Path, floor: u64) -> bool {
        self.path == path && self.floor == floor
    }

    /// Poll only appended bytes. If the budget expires, the next call resumes this scan.
    pub fn poll(&mut self, yield_now: impl Fn() -> bool) -> io::Result<BackgroundProgress> {
        if std::fs::metadata(&self.path)?.len() > 2 * 1024 * 1024 * 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript exceeds the 2 GiB handover limit"));
        }
        if self.tail.replaced()? {
            // The old offsets no longer identify the same records. Rebuild conservatively.
            self.tail = tail::Tail::from_offset(&self.path, 0)?;
            self.work = Work::default();
            self.unreadable = false;
        }
        let complete = self.tail.append_until(&yield_now, |_, line| {
            let Some(line) = line else {
                self.unreadable = true;
                return;
            };
            if let Some((kind, record)) = message_line_with_meta(line)
                && !["isSidechain", "isCompactSummary", "isApiErrorMessage"].iter().any(|key| flag(&record, key))
                && record["parent_tool_use_id"].is_null()
                && record["parentToolUseId"].is_null()
            {
                self.work.record(kind, &record);
            }
        })?;
        if self.unreadable {
            Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript record exceeds 48 MiB"))
        } else if complete {
            Ok(BackgroundProgress::Ready(self.work.open()))
        } else if yield_now() {
            Ok(BackgroundProgress::Scanning)
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript has a partial record"))
        }
    }
}

impl Work {
    fn record(&mut self, kind: LineKind, record: &Value) {
        if let Some(payload) = incoming::task_payload(kind, record) {
            let field = |name| incoming::field(payload, name);
            if !agent_waiting(field("summary")) && field("status").and_then(|s| status(s, None)).is_some() {
                self.ended(field("task-id"), field("tool-use-id"));
            }
            return;
        }
        if kind == LineKind::System && record["subtype"] == "task_notification" {
            if !agent_waiting(record["summary"].as_str())
                && record["status"].as_str().and_then(|s| status(s, None)).is_some()
            {
                self.ended(record["task_id"].as_str().or(record["taskId"].as_str()), None);
            }
            return;
        }
        if flag(record, "isMeta") {
            return;
        }
        let content = &record["message"]["content"];
        if kind == LineKind::Assistant {
            for (tool, name, input) in blocks(content).filter_map(tool_use) {
                let call = match name {
                    "Agent" | "Task" => Call::Agent { background: input["run_in_background"] == true },
                    "Bash" | "PowerShell" => Call::Shell,
                    "SendMessage" => {
                        let Some(target) = input["to"].as_str().or(input["recipient"].as_str()).filter(|s| valid_id(s))
                        else {
                            continue;
                        };
                        Call::Send(target.into())
                    }
                    "TaskOutput" | "TaskStop" | "KillShell" | "BashOutput" => {
                        let Some(task) =
                            input["task_id"].as_str().or(input["shell_id"].as_str()).filter(|s| valid_id(s))
                        else {
                            continue;
                        };
                        Call::Observe { task: task.into(), stop: matches!(name, "TaskStop" | "KillShell") }
                    }
                    _ if name.starts_with("mcp__") => Call::Mcp,
                    _ => continue,
                };
                self.calls.insert(tool.into(), call);
            }
        } else if kind == LineKind::User {
            let mut results = blocks(content).filter(|block| block["type"] == "tool_result").peekable();
            let first = results.next();
            let structured = if results.peek().is_none() { &record["toolUseResult"] } else { &Value::Null };
            for result in first.into_iter().chain(results) {
                let Some(tool) = result["tool_use_id"].as_str() else { continue };
                let Some(call) = self.calls.remove(tool) else { continue };
                if result["is_error"] != true {
                    self.result(tool, call, &result["content"], structured);
                }
            }
        }
    }

    fn result(&mut self, tool: &str, call: Call, content: &Value, structured: &Value) {
        match call {
            Call::Agent { background }
                if structured["status"] == "async_launched"
                    || structured["isAsync"] == true
                    || background && structured.is_null() =>
            {
                let id = structured["agentId"].as_str().filter(|id| valid_id(id));
                self.start_agent(tool, id.unwrap_or_default());
            }
            Call::Send(target) => {
                let parsed;
                let data = if structured["success"].is_boolean() {
                    structured
                } else {
                    parsed = chat::result_text(content).find_map(|s| serde_json::from_str::<Value>(s).ok());
                    let Some(data) = &parsed else { return };
                    data
                };
                if data["success"] == true {
                    if let Some(id) =
                        data["resumedAgentId"].as_str().or(data["revivedAgentId"].as_str()).filter(|id| valid_id(id))
                    {
                        self.start_agent(tool, id);
                    } else if self.known_agents.contains(&target) && !self.agents.values().any(|id| id == &target) {
                        self.start_agent(tool, &target);
                    }
                }
            }
            Call::Shell => {
                if let Some(shell) =
                    chat::result_text(content).find_map(|s| start(s, structured)).or_else(|| start("", structured))
                {
                    self.shells.insert(shell.id);
                }
            }
            Call::Mcp => {
                if let Some((_, _, id)) = chat::result_text(content).find_map(mcp_start) {
                    self.mcp.insert(id.into());
                }
            }
            Call::Observe { task, stop }
                if stop && stopped_id("", structured, &task)
                    || chat::result_text(content).any(|text| {
                        stop && stopped_id(text, structured, &task)
                            || status_xml(text)
                                .is_some_and(|(id, _)| id == task && !agent_waiting(incoming::field(text, "summary")))
                    }) =>
            {
                self.ended(Some(&task), None);
            }
            _ => {}
        }
    }

    fn start_agent(&mut self, tool: &str, id: &str) {
        if !id.is_empty() {
            self.known_agents.insert(id.into());
            self.agents.retain(|_, old| old != id);
        }
        self.agents.insert(tool.into(), id.into());
    }

    fn ended(&mut self, task: Option<&str>, tool: Option<&str>) {
        if let Some(id) = task {
            self.shells.remove(id);
            self.mcp.remove(id);
            self.agents.retain(|call, task| task != id || tool.is_some_and(|named| call != named));
        }
        if let Some(tool) = tool {
            self.agents.remove(tool);
        }
    }

    fn open(&self) -> Option<BackgroundWork> {
        if !self.mcp.is_empty() {
            Some(BackgroundWork::Mcp)
        } else if !self.agents.is_empty() {
            Some(BackgroundWork::Agent)
        } else if !self.shells.is_empty() {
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
    use std::fs::File;
    use std::io::Write;

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}})
    }

    fn result(id: &str, content: Value, data: Value) -> Value {
        json!({"type":"user","toolUseResult":data,"message":{"content":[
            {"type":"tool_result","tool_use_id":id,"content":content}]}})
    }

    fn notify(id: &str, status: &str) -> Value {
        notice(id, None, status, "")
    }

    fn notice(id: &str, tool: Option<&str>, status: &str, summary: &str) -> Value {
        let tool = tool.map_or_else(String::new, |id| format!("<tool-use-id>{id}</tool-use-id>\n"));
        json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":
            format!("<task-notification>\n<task-id>{id}</task-id>\n{tool}<status>{status}</status>\n<summary>{summary}</summary>\n</task-notification>")}})
    }

    fn open(path: &Path) -> io::Result<Option<BackgroundWork>> {
        match BackgroundWatch::new(path, 0)?.poll(|| false)? {
            BackgroundProgress::Ready(open) => Ok(open),
            _ => panic!("an unbudgeted scan must finish"),
        }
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
        let open = || open(&path).unwrap();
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
        assert_eq!(
            BackgroundWatch::new(&path, 0).unwrap().poll(|| true).unwrap(),
            BackgroundProgress::Scanning,
            "an interrupted check never reports all clear"
        );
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
        assert_eq!(open(&path).unwrap(), None);
        write!(file, "{{").unwrap();
        assert!(open(&path).is_err());
    }

    #[test]
    fn agent_waits_then_finishes_and_can_be_revived_with_a_new_call_id() {
        let dir = TempDir::new("agent-wait");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |v: Value| writeln!(file, "{v}").unwrap();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        append(call("agent", "Agent", json!({})));
        append(result("agent", json!("Async agent launched"), json!({"status":"async_launched","agentId":"agent-id"})));
        append(notice(
            "agent-id",
            Some("agent"),
            "completed",
            "Agent \"fixture\" is waiting on its own background work",
        ));
        let running = BackgroundProgress::Ready(Some(BackgroundWork::Agent));
        assert_eq!(watch.poll(|| false).unwrap(), running);
        append(call("output", "TaskOutput", json!({"task_id":"agent-id"})));
        append(result(
            "output",
            json!(
                "<task_id>agent-id</task_id><status>completed</status><summary>Agent \"fixture\" is waiting on its own background work</summary>"
            ),
            Value::Null,
        ));
        assert_eq!(watch.poll(|| false).unwrap(), running);
        append(notice("agent-id", None, "completed", "Agent \"fixture\" finished"));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        append(call("failed-send", "SendMessage", json!({"to":"agent-id"})));
        append(result("failed-send", json!("not sent"), json!({"success":false,"resumedAgentId":"agent-id"})));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        append(call("send", "SendMessage", json!({"to":"agent-id","recipient":"agent-id"})));
        append(result(
            "send",
            json!([{"type":"text","text":"{\"success\":true,\"resumedAgentId\":\"agent-id\"}"}]),
            Value::Null,
        ));
        append(notice("agent-id", Some("agent"), "completed", "Agent \"fixture\" finished"));
        assert_eq!(watch.poll(|| false).unwrap(), running, "an old report must not close the revived run");
        append(notice("agent-id", Some("send"), "completed", "Agent \"fixture\" finished"));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    #[test]
    fn automatic_shell_moves_and_confirmed_task_stops_need_no_output_path_or_notification() {
        let dir = TempDir::new("background-moved");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut append = |v: Value| writeln!(file, "{v}").unwrap();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        for (tool, task, text, data) in [
            (
                "shell-a",
                "shell-id-a",
                "Command was moved to the background (ID: shell-id-a) so that a message can reach you; it was not interrupted. Output is being written to: C:\\fixture\\out",
                Value::Null,
            ),
            ("shell-b", "shell-id-b", "No separate output path", json!({"backgroundTaskId":"shell-id-b"})),
        ] {
            append(call(tool, "Bash", json!({})));
            append(result(tool, json!(text), data));
            assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Shell)));
            append(call("stop", "TaskStop", json!({"task_id":task})));
            append(result("stop", json!("not the task"), json!({"task_id":"another-task","task_type":"local_bash"})));
            assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Shell)));
            append(call("stop", "TaskStop", json!({"task_id":task})));
            let details = json!({"message":format!("Successfully stopped task: {task} (fixture)"),"task_id":task,"task_type":"local_bash"});
            append(if tool == "shell-a" {
                result("stop", json!([{"type":"text","text":details.to_string()}]), Value::Null)
            } else {
                result("stop", json!("stopped"), details)
            });
            assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        }
        append(call("agent", "Agent", json!({})));
        append(result("agent", json!("Async agent launched"), json!({"status":"async_launched","agentId":"agent-id"})));
        append(call("stop-agent", "TaskStop", json!({"task_id":"agent-id"})));
        append(result(
            "stop-agent",
            json!("Successfully stopped task: agent-id (fixture)"),
            json!({"task_id":"agent-id","task_type":"local_agent"}),
        ));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        append(notify("agent-id", "killed"));
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    #[test]
    fn attachment_ignores_previous_process_and_budgeted_polls_resume_from_their_cursor() {
        let dir = TempDir::new("background-cursor");
        let path = dir.0.join("session.jsonl");
        let mut file = File::create(&path).unwrap();
        let shell = |id: &str, task: &str| {
            [call(id, "Bash", json!({})), result(id, json!(""), json!({"backgroundTaskId":task}))]
        };
        for record in shell("old", "old-id") {
            writeln!(file, "{record}").unwrap();
        }
        write!(file, "{{").unwrap(); // A record started before attachment should not be parsed.
        let floor = file.metadata().unwrap().len();
        let mut watch = BackgroundWatch::new(&path, floor).unwrap();
        assert!(watch.poll(|| false).is_err(), "wait for the partial old record's final newline");
        writeln!(file, "}}").unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
        for record in shell("new", "new-id") {
            writeln!(file, "{record}").unwrap();
        }
        let budget = std::cell::Cell::new(0);
        assert_eq!(
            watch
                .poll(|| {
                    let n = budget.get();
                    budget.set(n + 1);
                    n > 0
                })
                .unwrap(),
            BackgroundProgress::Scanning,
        );
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(Some(BackgroundWork::Shell)));
        assert_eq!(
            watch.poll(|| true).unwrap(),
            BackgroundProgress::Ready(Some(BackgroundWork::Shell)),
            "no scan of unchanged data"
        );
        writeln!(file, "{}", notify("new-id", "completed")).unwrap();
        assert_eq!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(None));
    }

    #[test]
    #[ignore = "read-only measurement; set CS_BACKGROUND_TRANSCRIPT to a local main transcript"]
    fn measure_background_watch_on_a_real_transcript() {
        let path = PathBuf::from(std::env::var_os("CS_BACKGROUND_TRANSCRIPT").unwrap());
        let bytes = std::fs::metadata(&path).unwrap().len();
        let mut watch = BackgroundWatch::new(&path, 0).unwrap();
        let start = std::time::Instant::now();
        let mut slices = 0;
        loop {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            slices += 1;
            if matches!(watch.poll(|| std::time::Instant::now() >= until).unwrap(), BackgroundProgress::Ready(_)) {
                break;
            }
        }
        let elapsed = start.elapsed();
        let start = std::time::Instant::now();
        for _ in 0..10 {
            assert!(matches!(watch.poll(|| false).unwrap(), BackgroundProgress::Ready(_)));
        }
        eprintln!(
            "{bytes} bytes: {slices} scan slices, {elapsed:?} total, {:?} per unchanged poll",
            start.elapsed() / 10
        );
    }
}
