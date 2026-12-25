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

// Compare the bytes on the wire, including object key order. Re-serializing JSON could hide changes.
fn tool_bytes(request: &fake::Recorded) -> &str {
    let (_, tail) = std::str::from_utf8(&request.body).unwrap().split_once(r#""tools":"#).unwrap();
    let mut stream = serde_json::Deserializer::from_str(tail).into_iter::<serde_json::Value>();
    assert_eq!(stream.next().unwrap().unwrap(), request.json()["tools"]);
    &tail[..stream.byte_offset()]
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
fn plan_blocks_offered_and_unknown_calls_including_a_quiet_mcp_tool() {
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
    assert!(matches!(session.mcp()[0].state, ServerState::Ready { .. }));
    assert!(!session.is_asking());
    assert!(session.children().is_empty() && session.workflows().is_empty() && session.shells().is_empty());
    assert!(!dir.path().join("proof").exists() && !dir.path().join("ran").exists());
    assert_eq!(std::fs::read_to_string(dir.path().join("notes")).unwrap(), "one");
    assert_eq!(model.model_requests().len(), 2);
    let request = model.model_requests()[0].json();
    let names: Vec<_> = request["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for call in &calls {
        let reason = match call.0 {
            "search" | "future" => "not available in this request",
            _ => {
                assert!(names.contains(&call.1), "not offered: {}", call.1);
                "Plan mode"
            }
        };
        assert!(
            events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true }
            if id == call.0 && output.contains(reason))),
            "missing refusal for {} in {events:?}",
            call.1
        );
    }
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
    assert!(model.model_requests()[0].json()["tools"].to_string().contains("PlanEdit"));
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
    let tools = tool_bytes(&requests[0]);
    assert!(requests.iter().all(|r| tool_bytes(r) == tools));
    assert!(requests[0].json()["messages"].to_string().contains("Plan mode is on. Shared plan revision 1"));
}

#[test]
fn tool_bytes_survive_mode_changes_and_user_edits_and_plan_tools_refuse_outside_plan() {
    let dir = tempfile::tempdir().unwrap();
    let say = || fake::anthropic_turn(&["ok"], &[], Tokens::default());
    let model = FakeModel::start(vec![
        say(),
        say(),
        say(),
        fake::anthropic_turn(
            &[],
            &[
                Call("read", "PlanRead", json!({})),
                Call("edit", "PlanEdit", json!({"revision":1, "old_text":"user", "new_text":"model"})),
            ],
            Tokens::default(),
        ),
        say(),
    ]);
    let session = open(dir.path(), &model, false);
    session.send("hello");
    settle(&session);
    session.rules().write().unwrap().plan = true;
    session.send("plan");
    settle(&session);
    session.edit_plan(0, "user".into()).unwrap();
    session.send("review");
    settle(&session);
    session.rules().write().unwrap().plan = false;
    session.send("leave");
    let events = settle(&session);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 5);
    let tools = tool_bytes(&requests[0]);
    assert!(requests.iter().all(|r| tool_bytes(r) == tools));
    assert!(requests[1].json()["messages"].to_string().contains("Plan mode is on. Shared plan revision 0"));
    assert!(requests[2].json()["messages"].to_string().contains("Plan mode is on. Shared plan revision 1"));
    assert!(requests[3].json()["messages"].to_string().contains("Plan mode is off"));
    for call in ["read", "edit"] {
        assert!(
            events.iter().any(|e| matches!(e, Event::ToolResult {id, output, is_error:true}
        if id == call && output.contains("Plan mode is off"))),
            "{events:?}"
        );
    }
    session.rules().write().unwrap().plan = true;
    assert_eq!(session.current_plan().unwrap().text, "user");
}

#[test]
fn a_live_quiet_server_stays_in_the_cache_but_its_calls_are_denied() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["ready"], &[], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("echo", "mcp__fake__echo", json!({"text":"never run"}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let session = open(dir.path(), &model, false);
    session.update_mcp(vec![ServerSpec {
        name: "fake".into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        quiet: vec!["echo".into()],
        ..ServerSpec::default()
    }]);
    session.send("go");
    settle(&session);
    session.rules().write().unwrap().plan = true;
    session.send("plan");
    let events = settle(&session);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 3);
    let tools = tool_bytes(&requests[0]);
    assert!(tools.contains("mcp__fake__echo"));
    assert!(requests.iter().all(|r| tool_bytes(r) == tools));
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult {id, output, is_error:true}
        if id == "echo" && output.contains("Plan mode"))),
        "{events:?}"
    );
}

#[test]
fn plan_blocks_valid_workflow_start_and_both_resume_paths_before_approval() {
    for free in [false, true] {
        check_workflow_denial(free);
    }
}

fn check_workflow_denial(free: bool) {
    use claude_switch_agent::workflows::FlowState;

    // Run this exact workflow outside Plan first. A non-retryable agent error
    // leaves a resumable run, without a user Stop that would itself block resume.
    let dir = tempfile::tempdir().unwrap();
    let input = json!({"plan": {"steps":[{"id":"review","agent":{"prompt":"Review the notes."}}]}});
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("seed", "Workflow", input.clone())], Tokens::default()),
        fake::Reply::status_with(
            429,
            &[("x-should-retry", "false")],
            json!({
                "type":"error","error":{"type":"rate_limit_error","message":"No more runs today"}
            }),
        ),
        fake::anthropic_turn(&["The review failed."], &[], Tokens::default()),
    ]);
    let session = open(dir.path(), &model, false);
    session.set_workflows_free(free);
    assert_eq!(session.workflows_free(), free);
    session.send("Run the review workflow.");
    settle(&session);
    let before = session.workflows();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].state, FlowState::Failed);
    let id = &before[0].id;
    let children = session.children();
    assert_eq!(children.len(), 1);
    assert_eq!(model.model_requests().len(), 3);

    session.rules().write().unwrap().plan = true;
    model.push(fake::anthropic_turn(
        &[],
        &[Call("start", "Workflow", input), Call("resume", "Workflow", json!({"id":id,"action":"resume"}))],
        Tokens::default(),
    ));
    model.push(fake::anthropic_turn(&["No workflow ran."], &[], Tokens::default()));
    session.send("Review the proposed work.");
    let events = settle(&session);
    assert!(!events.iter().any(|e| matches!(e, Event::Ask { .. })), "{events:?}");
    for call in ["start", "resume"] {
        assert!(
            events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true }
            if id == call && output.contains("Plan mode"))),
            "{events:?}"
        );
    }
    assert!(session.resume_workflow(id).unwrap_err().contains("Plan mode"));
    assert!(!session.is_asking() && !session.has_active_children());
    assert_eq!(session.workflows(), before);
    assert_eq!(session.children(), children);
    assert_eq!(model.model_requests().len(), 5);
}

fn logged_server(log: &std::path::Path) -> ServerSpec {
    ServerSpec {
        name: "fake".into(),
        command: env!("CARGO_BIN_EXE_fake-mcp").into(),
        env: vec![("FAKE_MCP_CALL_LOG".into(), log.to_string_lossy().into_owned())],
        quiet: vec!["echo".into()],
        ..ServerSpec::default()
    }
}

#[test]
fn starting_in_plan_keeps_mcp_tool_bytes_on_exit_without_running_the_tool() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let echo =
        |id| fake::anthropic_turn(&[], &[Call(id, "mcp__fake__echo", json!({"text":"hello"}))], Tokens::default());
    let model = FakeModel::start(vec![
        echo("blocked"),
        fake::anthropic_turn(&["ready"], &[], Tokens::default()),
        echo("allowed"),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let session = open(dir.path(), &model, true);
    session.update_mcp(vec![logged_server(&log)]);
    session.send("inspect");
    let events = settle(&session);
    assert!(!log.exists(), "Plan sent tools/call to the server");
    session.rules().write().unwrap().plan = false;
    session.send("continue");
    let after = settle(&session);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 4);
    let tools = tool_bytes(&requests[0]);
    assert!(requests.iter().all(|r| tool_bytes(r) == tools), "leaving Plan changed the tool bytes");
    assert!(tools.contains("mcp__fake__echo"));
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult {id, output, is_error:true}
        if id == "blocked" && output.contains("Plan mode"))),
        "{events:?}"
    );
    assert!(
        after.iter().any(|e| matches!(e, Event::ToolResult {id, is_error:false, ..} if id == "allowed")),
        "{after:?}"
    );
    assert_eq!(std::fs::read_to_string(log).unwrap().trim(), "echo");
}

#[test]
fn plan_rechecks_an_mcp_call_approved_on_a_previous_card() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("card", "mcp__fake__fail", json!({}))], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let session = open(dir.path(), &model, false);
    session.update_mcp(vec![logged_server(&log)]);
    session.send("inspect");
    assert!(settle(&session).iter().any(|e| matches!(e, Event::Ask {id, ..} if id == "card")));
    session.rules().write().unwrap().plan = true;
    session.answer("card", Answer::Once);
    let events = settle(&session);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult {id, output, is_error:true}
        if id == "card" && output.contains("Plan mode"))),
        "{events:?}"
    );
    assert!(!log.exists(), "old approval sent tools/call in Plan mode");
}
