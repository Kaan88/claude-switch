//! Exercise the real approval and dispatch loop, including calls the model was never offered.
use std::sync::Arc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::mcp::{ServerSpec, ServerState};
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session};
use serde_json::json;

fn open(dir: &std::path::Path, model: &FakeModel, plan: bool) -> Session {
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("guard-test-key"), "sonnet");
    config.cwd = dir.to_owned();
    config.claude_home = None;
    config.rules.write().unwrap().plan = plan;
    Session::open_file("guard", config, &dir.join("guard.jsonl"), Arc::new(|| {})).unwrap()
}

fn settle(session: &Session) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut events = Vec::new();
    loop {
        events.extend(session.drain());
        if events.iter().any(|e| matches!(e, Event::Idle(_))) || (!session.is_running() && session.is_asking()) {
            events.extend(session.drain());
            return events;
        }
        assert!(Instant::now() < deadline, "turn stalled: {events:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn plan_blocks_unoffered_calls_and_does_not_start_even_a_quiet_mcp_server() {
    let dir = tempfile::tempdir().unwrap();
    let calls = [
        Call("write", "Write", json!({"file_path":"proof","content":"changed"})),
        Call("edit", "Edit", json!({"file_path":"notes","old_string":"one","new_string":"two"})),
        Call("shell", "Bash", json!({"command":"echo ran > ran"})),
        Call("task", "Task", json!({"description":"Check","prompt":"go"})),
        Call("job", "Workflow", json!({})),
        Call("message", "SendMessage", json!({"id":"unknown","message":"go"})),
        Call("mcp", "mcp__fake__echo", json!({"text":"echo me"})),
        Call("fetch", "WebFetch", json!({})),
        Call("search", "WebSearch", json!({})),
        Call("stop", "KillShell", json!({"shell_id":"unknown"})),
        Call("future", "NewTool", json!({})),
    ];
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &calls, Tokens::default()),
        fake::anthropic_turn(&["Ready."], &[], Tokens::default()),
    ]);
    std::fs::write(dir.path().join("notes"), "one").unwrap();
    let session = open(dir.path(), &model, true);
    {
        let mut rules = session.rules().write().unwrap();
        rules.open = true;
        rules.all_tools = true;
        rules.folder_edits = true;
    }
    session.update_mcp(vec![ServerSpec {
        name: "fake".into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        quiet: vec!["echo".into()],
        ..ServerSpec::default()
    }]);
    session.send("Inspect only");
    let events = settle(&session);
    assert_eq!(session.mcp()[0].state, ServerState::Pending);
    assert!(!session.is_asking());
    assert!(session.children().is_empty() && session.workflows().is_empty() && session.shells().is_empty());
    assert!(!dir.path().join("proof").exists() && !dir.path().join("ran").exists());
    assert_eq!(std::fs::read_to_string(dir.path().join("notes")).unwrap(), "one");
    // The request's tool list rejects these before the approval policy runs.
    for call in &calls {
        let refusal = format!(
            "Tool '{}' was not available in this request. Available tools: [Glob, Grep, PlanEdit, PlanRead, Read, SessionHistory].",
            call.1
        );
        assert!(
            events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true }
            if id == call.0 && output == &refusal)),
            "missing refusal for {} in {events:?}",
            call.1
        );
    }
    assert_eq!(model.model_requests().len(), 2);
    let request = model.model_requests()[0].json();
    let mut names: Vec<_> = request["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Glob", "Grep", "PlanEdit", "PlanRead", "Read", "SessionHistory"]);
}

#[test]
fn plan_blocks_a_write_approved_on_a_previous_card() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("w", "Write", json!({"file_path":"proof","content":"changed"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Ready."], &[], Tokens::default()),
    ]);
    let session = open(dir.path(), &model, false);
    session.send("Update proof");
    assert!(settle(&session).iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "w")));
    assert!(!model.model_requests()[0].json()["tools"].to_string().contains("PlanEdit"));
    session.rules().write().unwrap().plan = true;
    session.answer("w", Answer::Once);
    let events = settle(&session);
    assert!(!dir.path().join("proof").exists());
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult { id, is_error: true, .. } if id == "w")));
}

#[test]
fn plan_reads_local_files_and_still_asks_for_private_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes"), "readable-note").unwrap();
    std::fs::write(dir.path().join(".env"), "private-note").unwrap();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("r", "Read", json!({"file_path":"notes"}))], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("e", "Read", json!({"file_path":".env"}))], Tokens::default()),
    ]);
    let session = open(dir.path(), &model, true);
    session.send("Inspect");
    let events = settle(&session);
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error:false } if id == "r" && output.contains("readable-note"))));
    assert!(events.iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "e")));
    session.stop();
}

#[test]
fn model_reads_the_users_revision_and_must_refresh_before_replacing_a_passage() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("read", "PlanRead", json!({}))], Tokens::default()),
        fake::anthropic_turn(
            &[],
            &[Call(
                "edit",
                "PlanEdit",
                json!({
                    "revision":1, "old_text":"inspect", "new_text":"test"
                }),
            )],
            Tokens::default(),
        ),
        fake::anthropic_turn(
            &[],
            &[Call(
                "stale",
                "PlanEdit",
                json!({
                    "revision":1, "old_text":"test", "new_text":"skip"
                }),
            )],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Ready."], &[], Tokens::default()),
    ]);
    let session = open(dir.path(), &model, true);
    let initial = session.edit_plan(0, "First inspect the parser.".into()).unwrap();
    assert_eq!(initial.revision, 1);
    session.send("Refine one step");
    let events = settle(&session);
    assert!(events.iter().any(|event| matches!(event,
        Event::ToolResult { id, output, is_error: false } if id == "read" && output.contains(&initial.text)
    )));
    assert!(events.iter().any(|event| matches!(event,
        Event::ToolResult { id, is_error: false, .. } if id == "edit"
    )));
    assert!(events.iter().any(|event| matches!(event,
        Event::ToolResult { id, output, is_error: true } if id == "stale" && output.contains("PlanRead")
    )));
    let plan = session.current_plan().unwrap();
    assert_eq!(plan.text, "First test the parser.");
    assert_eq!(plan.revision, 2);
    assert!(session.rules().read().unwrap().plan);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 4);
    for (request, revision) in requests.iter().zip([1, 1, 2, 2]) {
        let json = request.json();
        let read = json["tools"].as_array().unwrap().iter().find(|t| t["name"] == "PlanRead").unwrap();
        assert!(read["description"].as_str().unwrap().contains(&format!("revision {revision}")));
    }
}
