//! The events as claude-workers' bridge reads them. What it depends on was read from
//! `bridge/src/runner/claude.rs` of claude-workers at commit
//! 06baf099ab399e1a63c995c3f25e04d10e1d62d2 (`absorb_claude`, `background_update`, `claim_resume`,
//! the stdin loop of `run_claude`); `Reader` below follows it field by field. When the bridge reads
//! another field, add it here with the commit it was read from.

mod common;

use std::collections::HashMap;

use claude_switch_agent::fake::{Call, FakeModel, Reply};
use common::*;
use serde_json::{Value, json};

/// The bridge's state of one job.
#[derive(Default)]
struct Reader {
    session: String,
    texts: Vec<String>,
    turn_texts: Vec<String>,
    answers: Vec<String>,
    files: Vec<String>,
    last_tool: String,
    tools: usize,
    /// Tool calls without a result yet: id to the label's hint.
    flights: HashMap<String, Option<String>>,
    /// The running background command as the bridge names it.
    background: Option<String>,
    backgrounds: Vec<String>,
    retries: Vec<String>,
    error: String,
    cost: f64,
    /// `user_message_uuids` of the results: which messages were delivered.
    delivered: Vec<String>,
    results: usize,
    /// When the bridge would have closed stdin (its `should_check_settle`), by event.
    closes_stdin_at: Option<usize>,
}

impl Reader {
    fn read(raw: &str) -> Reader {
        let mut r = Reader::default();
        for (at, line) in raw.lines().enumerate() {
            // A line that does not start with `{` is dropped; one that does and is not JSON fails the job.
            assert!(line.starts_with('{'), "{line}");
            let event: Value = serde_json::from_str(line).unwrap();
            assert_ne!(event["type"], "rate_limit_event", "read as Claude's own quota windows");
            r.absorb(&event, at);
        }
        r
    }

    fn absorb(&mut self, ev: &Value, at: usize) {
        if let Some(id) = ev["session_id"].as_str().filter(|s| !s.is_empty() && self.session.is_empty()) {
            self.session = id.to_owned();
        }
        let kind = ev["type"].as_str().unwrap();
        let subtype = ev["subtype"].as_str().unwrap_or("");
        let content = ev["message"]["content"].as_array().cloned().unwrap_or_default();
        match kind {
            "assistant" => {
                for c in &content {
                    match c["type"].as_str().unwrap() {
                        "text" => {
                            let text = c["text"].as_str().unwrap();
                            self.texts.push(text.to_owned());
                            self.turn_texts.push(text.to_owned());
                        }
                        "tool_use" => {
                            let name = c["name"].as_str().unwrap();
                            self.last_tool = name.to_owned();
                            self.tools += 1;
                            let input = c["input"].as_object().expect("input is an object");
                            let hint = ["command", "cmd", "description", "filePath", "file_path", "path", "pattern"]
                                .iter()
                                .find_map(|k| input.get(*k)?.as_str().filter(|s| !s.trim().is_empty()));
                            let id = c["id"].as_str().filter(|s| !s.is_empty()).expect("an id");
                            self.flights.insert(id.to_owned(), hint.map(str::to_owned));
                            if matches!(name, "Edit" | "Write")
                                && let Some(f) = input["file_path"].as_str()
                                && !self.files.iter().any(|x| x == f)
                            {
                                self.files.push(f.to_owned());
                            }
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                for c in content.iter().filter(|c| c["type"] == "tool_result") {
                    let id = c["tool_use_id"].as_str().expect("the call's id");
                    assert!(self.flights.remove(id).is_some(), "a result for a call that was not made: {id}");
                }
            }
            "result" => {
                // The bridge forgets them here; a job that ended its turn itself must leave none.
                assert!(self.flights.is_empty(), "calls without a result: {:?}", self.flights);
                self.results += 1;
                let text = ev["result"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                let answer = text.clone().unwrap_or_else(|| self.turn_texts.join("\n\n"));
                if !answer.is_empty() {
                    self.answers.push(answer);
                }
                self.turn_texts.clear();
                self.cost = ev["total_cost_usd"].as_f64().unwrap_or(0.0);
                self.error = if ev["is_error"].as_bool().expect("is_error is a bool") {
                    text.or_else(|| ev["subtype"].as_str().map(str::to_owned)).unwrap()
                } else {
                    String::new()
                };
                for id in ev["user_message_uuids"].as_array().into_iter().flatten() {
                    self.delivered.push(id.as_str().unwrap().to_owned());
                }
            }
            "system" if subtype == "background_tasks_changed" => {
                let tasks = ev["tasks"].as_array().expect("tasks is a list");
                self.background = tasks.first().map(|t| {
                    assert_eq!(t["task_type"], "local_bash", "named a shell");
                    t["description"].as_str().unwrap().to_owned()
                });
                self.backgrounds.extend(self.background.clone());
            }
            "system" if subtype == "api_retry" => {
                let attempt = ev["attempt"].as_u64().expect("attempt is a number");
                self.retries.push(format!("attempt {attempt}: {}", ev["error"].as_str().unwrap()));
            }
            _ => {}
        }
        let settles = matches!(kind, "result" | "assistant" | "user")
            || (kind == "system" && matches!(subtype, "background_tasks_changed" | "api_retry"));
        if settles && self.results > 0 && self.background.is_none() && self.flights.is_empty() {
            self.closes_stdin_at.get_or_insert(at);
        }
    }
}

#[test]
fn the_bridge_finds_every_field_it_reads() {
    let place = Place::new("bridge");
    let wait = if cfg!(windows) { "Start-Sleep -Seconds 2" } else { "sleep 2" };
    let model = FakeModel::start(vec![
        Reply::status(500, json!({"type": "error", "error": {"type": "api_error", "message": "busy"}})),
        calls(&[
            Call("t1", "Write", json!({"file_path": "a.txt", "content": "x"})),
            Call("t2", "Bash", json!({"command": wait, "run_in_background": true, "description": "cargo test"})),
            Call("t3", "Grep", json!({"pattern": "x"})),
        ]),
        says("Waiting for the tests."),
        says("The tests passed."),
    ]);
    let rule = format!("Bash({}:*)", wait.split(' ').next().unwrap());
    let mut job = place.start(&model, &["--permission-mode", "acceptEdits", "--allowedTools", &rule]);
    let first = "1b0e4e91-ed84-4738-831a-1bf51b7f3917";
    job.prompt(first, "go");
    // As the bridge does: stdin stays open until a result has come and nothing runs.
    job.result();
    job.until("no background command", |e| e["subtype"] == "background_tasks_changed" && e["tasks"] == json!([]));
    job.close();
    let end = job.end();

    let r = Reader::read(&end.raw);
    assert_eq!(end.code, Some(0), "{}", end.stderr);
    // `claim_resume` and `--resume` take a UUID.
    uuid::Uuid::try_parse(&r.session).unwrap();
    assert_eq!(r.answers, ["Waiting for the tests.", "The tests passed."]);
    assert_eq!(r.texts, r.answers);
    assert_eq!((r.files, r.tools, r.last_tool.as_str()), (vec!["a.txt".to_owned()], 3, "Grep"));
    assert!(r.flights.is_empty() && r.background.is_none());
    assert_eq!(r.backgrounds, ["cargo test"]);
    assert!(r.retries[0].starts_with("attempt 1: ") && r.retries[0].contains("busy"), "{:?}", r.retries);
    assert_eq!((r.error.as_str(), r.results), ("", 2));
    assert_eq!(r.delivered, [first]);
    assert!(r.cost >= 0.0);
    // Stdin closes only once the command has ended, so the job is there to tell the model.
    let ended = end.events.iter().position(|e| e["tasks"] == json!([])).unwrap();
    assert_eq!(r.closes_stdin_at, Some(ended));
}

#[test]
fn the_bridge_reads_a_failure_from_the_result_and_the_exit_code() {
    let place = Place::new("bridge-error");
    let model = FakeModel::start(vec![Reply::status(
        401,
        json!({"type": "error", "error": {"type": "authentication_error", "message": "bad key"}}),
    )]);
    let end = run(&place, &model, &[], "go");
    let r = Reader::read(&end.raw);
    assert!(r.error.contains("bad key"), "{}", r.error);
    assert_ne!(end.code, Some(0));
    uuid::Uuid::try_parse(&r.session).unwrap();
}
