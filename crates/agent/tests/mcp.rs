//! M4 A3: MCP servers. A stdio server's tools join the session's as `mcp__<server>__<tool>`, a
//! call asks first and goes to the server once allowed, and a server that cannot start is left
//! out with its reason.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::mcp::{ServerSpec, ServerState};
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn open(model: &FakeModel, servers: Vec<ServerSpec>) -> (Session, mpsc::Receiver<()>) {
    open_in(model, servers, std::env::temp_dir())
}

fn open_in(model: &FakeModel, servers: Vec<ServerSpec>, cwd: std::path::PathBuf) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = cwd;
    config.claude_home = None;
    config.mcp_servers = servers;
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

fn fake_server(name: &str) -> ServerSpec {
    ServerSpec { name: name.into(), command: env!("CARGO_BIN_EXE_fake-mcp").into(), ..ServerSpec::default() }
}

fn settle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) || (s.is_asking() && !s.is_running()) {
            all.extend(s.drain());
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

#[test]
fn ordinary_dispatch_masks_mcp_tool_descriptions() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["Done."], &[], Tokens::default())]);
    let (s, wake) = open(&model, vec![fake_server("fake")]);
    s.protect_key(&claude_switch_agent::Secret::new("Says the text back"));
    s.send("hello");
    settle(&s, &wake);
    let request = model.model_requests()[0].json();
    let tools = request["tools"].to_string();
    assert!(tools.contains("mcp__fake__echo") && tools.contains("[key removed]"));
    assert!(!tools.contains("Says the text back"));
}

#[test]
fn an_mcp_tool_is_listed_asks_and_answers() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("m1", "mcp__fake__echo", json!({"text": "hello"}))], Tokens::default()),
        fake::anthropic_turn(&["It echoed."], &[], Tokens::default()),
    ]);
    let missing =
        ServerSpec { name: "gone".into(), command: "no-such-mcp-server-here".into(), ..ServerSpec::default() };
    let (s, wake) = open(&model, vec![fake_server("fake"), missing]);
    assert!(s.mcp().iter().all(|m| m.state == ServerState::Pending), "started with the first call");
    s.send("echo something");
    let events = settle(&s, &wake);
    let ask = events.iter().find_map(|e| match e {
        Event::Ask { id, name, .. } => Some((id.clone(), name.clone())),
        _ => None,
    });
    assert_eq!(ask, Some(("m1".to_owned(), "mcp__fake__echo".to_owned())), "{events:?}");
    let states = s.mcp();
    assert_eq!(states[0].state, ServerState::Ready { tools: 2 });
    assert!(matches!(&states[1].state, ServerState::Failed(_)), "{states:?}");
    let first = model.model_requests()[0].json();
    let names: Vec<String> =
        first["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
    assert!(
        names.contains(&"mcp__fake__echo".to_owned()) && names.contains(&"mcp__fake__fail".to_owned()),
        "{names:?}"
    );
    s.answer("m1", Answer::Once);
    settle(&s, &wake);
    let second = model.model_requests()[1].json();
    assert!(second["messages"].to_string().contains("echo: hello"), "{second}");
    assert_eq!(second["tools"].to_string(), first["tools"].to_string(), "the same tool list on every request");
    let described = first["tools"].as_array().unwrap().iter().find(|t| t["name"] == "mcp__fake__echo").unwrap();
    assert!(described["description"].as_str().unwrap().ends_with("Echo repeats its text."), "{described}");
}

#[test]
fn live_mcp_rules_cover_the_next_call_but_not_another_server() {
    let call = |id, name| fake::anthropic_turn(&[], &[Call(id, name, json!({"text":"hi"}))], Tokens::default());
    let model = FakeModel::start(vec![
        call("one", "mcp__fake__echo"),
        call("two", "mcp__fake__echo"),
        call("three", "mcp__fake__fail"),
        call("four", "mcp__fake__fail"),
        call("five", "mcp__other__echo"),
    ]);
    let fake_spec = fake_server("fake");
    let fake_fp = fake_spec.fingerprint();
    let (s, wake) = open(&model, vec![fake_spec, fake_server("other")]);
    s.send("Try each tool");
    let asked = |id: &str| settle(&s, &wake).iter().any(|e| matches!(e,Event::Ask{id:call,..} if call==id));
    assert!(asked("one"));
    // A rule bound to a different server fingerprint (replaced server) must NOT unlock `one` (B20).
    s.rules().write().unwrap().mcp_tools.push(("fake/echo".into(), "stale-fingerprint".into()));
    assert!(!s.allow_pending_by_rule("one"));
    s.rules().write().unwrap().mcp_tools.push(("fake/echo".into(), fake_fp.clone()));
    assert!(s.allow_pending_by_rule("one"));
    assert!(asked("three"));
    s.rules().write().unwrap().mcp_servers.push(("fake".into(), fake_fp));
    assert!(s.allow_pending_by_rule("three"));
    assert!(asked("five"));
    assert!(!s.allow_pending_by_rule("five"));
    s.stop();
}

#[test]
fn a_reading_tool_of_a_server_runs_without_asking() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("m1", "mcp__fake__echo", json!({"text": "hi"}))], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let quiet = ServerSpec { quiet: vec!["echo".into()], ..fake_server("fake") };
    let (s, wake) = open(&model, vec![quiet]);
    s.send("echo");
    let events = settle(&s, &wake);
    assert!(!events.iter().any(|e| matches!(e, Event::Ask { .. })), "{events:?}");
    assert!(model.model_requests()[1].json()["messages"].to_string().contains("echo: hi"));
}

#[test]
fn a_disconnected_server_restarts_on_the_next_call_without_replaying_or_rediscovering() {
    let record = std::env::temp_dir().join(format!("cs-mcp-calls-{}", uuid::Uuid::new_v4()));
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("lose", "mcp__fake__echo", json!({"text": "drop"}))], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("next", "mcp__fake__echo", json!({"text": "hello"}))], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let fake = ServerSpec {
        env: vec![("FAKE_RECONNECT".into(), record.to_string_lossy().into_owned())],
        quiet: vec!["echo".into()],
        ..fake_server("fake")
    };
    let (s, wake) = open(&model, vec![fake]);
    s.send("Run both calls");
    let events = settle(&s, &wake);
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true, .. }
        if id == "lose" && output.contains("disconnected during the call"))));
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
        if id == "next" && output.contains("echo: hello"))));
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "called\n");
    std::fs::remove_file(record).unwrap();
    let requests = model.model_requests();
    assert_eq!(requests.len(), 3);
    let first = requests[0].json();
    for request in &requests[1..] {
        assert_eq!(request.json()["tools"].to_string(), first["tools"].to_string());
        assert_eq!(request.json()["system"].to_string(), first["system"].to_string());
    }
}

#[test]
fn a_disconnected_server_does_not_restart_after_its_working_folder_is_removed() {
    let dir = std::env::temp_dir().join(format!("cs-mcp-missing-cwd-{}", uuid::Uuid::new_v4()));
    let cwd = dir.join("project");
    let record = dir.join("calls");
    std::fs::create_dir_all(&cwd).unwrap();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("drop", "mcp__fake__echo", json!({"text": "drop"}))], Tokens::default()),
        fake::anthropic_turn(&["Lost the server."], &[], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("again", "mcp__fake__echo", json!({"text": "hello"}))], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("back", "mcp__fake__echo", json!({"text": "back"}))], Tokens::default()),
        fake::anthropic_turn(&["Done again."], &[], Tokens::default()),
    ]);
    let server = ServerSpec {
        env: vec![("FAKE_RECONNECT".into(), record.to_string_lossy().into_owned())],
        quiet: vec!["echo".into()],
        ..fake_server("fake")
    };
    let (s, wake) = open_in(&model, vec![server], cwd.clone());
    s.send("Drop the server");
    let events = settle(&s, &wake);
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true, .. }
        if id == "drop" && output.contains("disconnected during the call"))));

    std::fs::remove_dir(&cwd).unwrap();
    s.send("Try again");
    let events = settle(&s, &wake);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true, .. }
        if id == "again" && output.contains("working folder is unavailable"))),
        "{events:?}"
    );
    assert!(matches!(&s.mcp()[0].state, ServerState::Failed(why) if why.contains("working folder is unavailable")));
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "called\n");

    // The connection that ended must not stand in the way of the one Retry makes.
    std::fs::create_dir(&cwd).unwrap();
    assert!(s.retry_mcp("fake", Some(s.mcp()[0].generation)));
    until_ready(&s, &wake);
    s.send("Once more");
    let events = settle(&s, &wake);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
        if id == "back" && output.contains("echo: back"))),
        "{events:?}"
    );
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

fn until_ready(s: &Session, wake: &mpsc::Receiver<()>) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(s.mcp()[0].state, ServerState::Ready { .. }) {
        assert!(Instant::now() < deadline, "{:?}", s.mcp());
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

/// Retry starts the same approved server again: a card that already asks for it stays valid.
#[test]
fn a_card_open_while_its_server_is_retried_can_still_be_allowed() {
    let dir = std::env::temp_dir().join(format!("cs-mcp-retry-card-{}", uuid::Uuid::new_v4()));
    let cwd = dir.join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let echo =
        |id, text| fake::anthropic_turn(&[], &[Call(id, "mcp__fake__echo", json!({"text": text}))], Tokens::default());
    let done = || fake::anthropic_turn(&["Done."], &[], Tokens::default());
    let model =
        FakeModel::start(vec![echo("drop", "drop"), done(), echo("again", "hi"), done(), echo("card", "kept"), done()]);
    let server = ServerSpec {
        env: vec![("FAKE_RECONNECT".into(), dir.join("calls").to_string_lossy().into_owned())],
        ..fake_server("fake")
    };
    let (s, wake) = open_in(&model, vec![server], cwd.clone());
    let ask = |id: &str| {
        s.send("Echo it");
        let events = settle(&s, &wake);
        assert!(events.iter().any(|e| matches!(e, Event::Ask { id: call, .. } if call == id)), "{events:?}");
    };
    ask("drop");
    s.answer("drop", Answer::Once);
    settle(&s, &wake);
    ask("again");
    std::fs::remove_dir(&cwd).unwrap();
    s.answer("again", Answer::Once);
    settle(&s, &wake);
    assert!(matches!(s.mcp()[0].state, ServerState::Failed(_)), "{:?}", s.mcp());
    std::fs::create_dir(&cwd).unwrap();
    ask("card");
    assert!(s.retry_mcp("fake", Some(s.mcp()[0].generation)));
    assert_eq!(s.pending_mcp_is_current("card"), Some(true), "the same server, started again");
    until_ready(&s, &wake);
    s.answer("card", Answer::Once);
    let events = settle(&s, &wake);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
        if id == "card" && output.contains("echo: kept"))),
        "{events:?}"
    );
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

/// A server that worked, ended and could not reconnect; it could start again now, `slow`ly. The
/// next turn makes `calls`; without any, the test says what the model answers.
fn a_failed_server(slow: Duration, calls: &[Call]) -> (std::path::PathBuf, FakeModel, Session, mpsc::Receiver<()>) {
    let dir = std::env::temp_dir().join(format!("cs-mcp-retry-turn-{}", uuid::Uuid::new_v4()));
    let jobs = dir.join("jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let echo = |id, text| Call(id, "mcp__fake__echo", json!({"text": text}));
    let turn = |calls: &[Call]| fake::anthropic_turn(&[], calls, Tokens::default());
    let done = || fake::anthropic_turn(&["Done."], &[], Tokens::default());
    let mut script = vec![turn(&[echo("drop", "drop")]), done(), turn(&[echo("again", "hi")]), done()];
    if !calls.is_empty() {
        script.extend([turn(calls), done()]);
    }
    let model = FakeModel::start(script);
    let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let env = [
        ("FAKE_RECONNECT", at("calls")),
        ("FAKE_MCP_BROKEN", at("broken")),
        ("FAKE_MCP_STARTS", at("starts")),
        ("FAKE_MCP_DELAY_MS", slow.as_millis().to_string()),
    ];
    let server = ServerSpec { env: env.map(|(k, v)| (k.to_owned(), v)).into(), ..fake_server("fake") };
    let other = ServerSpec { env: vec![("FAKE_JOBS".into(), at("jobs"))], ..fake_server("jobs") };
    let (s, wake) = open_in(&model, vec![server, other], dir.clone());
    for id in ["drop", "again"] {
        s.send("Echo it");
        settle(&s, &wake);
        if id == "again" {
            std::fs::write(dir.join("broken"), "").unwrap();
        }
        s.answer(id, Answer::Once);
        settle(&s, &wake);
    }
    assert!(matches!(s.mcp()[0].state, ServerState::Failed(_)), "{:?}", s.mcp());
    std::fs::remove_file(dir.join("broken")).unwrap();
    (dir, model, s, wake)
}

/// The calls of a turn run one after another, with the tool list of its start. Here Retry is
/// clicked while the first runs, so the server of the second is still starting when that comes.
fn retry_while_an_earlier_call_runs(slow: Duration) -> (std::path::PathBuf, FakeModel, Session, mpsc::Receiver<()>) {
    let first = Call("first", "mcp__jobs__slow", json!({"file": "watch-cancel"}));
    let second = Call("second", "mcp__fake__echo", json!({"text": "kept"}));
    let (dir, model, s, wake) = a_failed_server(slow, &[first, second]);
    let jobs = dir.join("jobs");
    s.send("Do both");
    settle(&s, &wake);
    s.answer("first", Answer::Once);
    s.answer("second", Answer::Once);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !jobs.join("waiting").exists() {
        assert!(Instant::now() < deadline, "the first call did not run");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(s.retry_mcp("fake", Some(s.mcp()[0].generation)));
    std::fs::write(jobs.join("watch-cancel"), "").unwrap();
    (dir, model, s, wake)
}

#[test]
fn a_call_to_a_server_that_starts_again_waits_for_that_start() {
    let (dir, _model, s, wake) = retry_while_an_earlier_call_runs(Duration::from_millis(1500));
    let events = settle(&s, &wake);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
        if id == "second" && output.contains("echo: kept"))),
        "{events:?}"
    );
    let starts = std::fs::read_to_string(dir.join("starts")).unwrap();
    assert_eq!(starts.lines().count(), 2, "at first, and once by Retry");
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

/// The other order: the call already starts the server when Retry is clicked.
#[test]
fn retry_waits_for_a_call_that_already_starts_the_server() {
    let call = Call("late", "mcp__fake__echo", json!({"text": "kept"}));
    let (dir, _model, s, wake) = a_failed_server(Duration::from_millis(1500), &[call]);
    let starts = || std::fs::read_to_string(dir.join("starts")).unwrap().lines().count();
    assert_eq!(starts(), 1);
    s.send("Echo it");
    settle(&s, &wake);
    s.answer("late", Answer::Once);
    let deadline = Instant::now() + Duration::from_secs(20);
    while starts() < 2 {
        assert!(Instant::now() < deadline, "the call did not start the server");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(s.retry_mcp("fake", Some(s.mcp()[0].generation)));
    let events = settle(&s, &wake);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
        if id == "late" && output.contains("echo: kept"))),
        "{events:?}"
    );
    until_ready(&s, &wake);
    assert_eq!(starts(), 2, "at first, and once by the call");
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

/// Finding: a call was starting a failed server again and Retry waited for it, which left the server
/// pending. A request of the tab's subagent then started it a second time.
#[test]
fn a_subagents_request_waits_for_a_call_that_already_starts_the_server() {
    let (dir, model, s, wake) = a_failed_server(Duration::from_secs(4), &[]);
    let from_child = |body: &serde_json::Value| body["system"].to_string().contains("You are a subagent");
    let last = |body: &serde_json::Value| body["messages"].as_array().unwrap().last().unwrap().to_string();
    model.set_handler(move |request| {
        let (body, turn) = (request.json(), |call| fake::anthropic_turn(&[], &[call], Tokens::default()));
        let last = last(&body);
        match () {
            () if from_child(&body) && !last.contains("tool_result") => {
                turn(Call("hold", "mcp__jobs__slow", json!({"file": "watch-cancel"})))
            }
            () if last.contains("Do both") => {
                turn(Call("task", "Task", json!({"description": "t", "prompt": "work", "run_in_background": true})))
            }
            () if last.contains(r#""tool_use_id":"task""#) => {
                turn(Call("late", "mcp__fake__echo", json!({"text": "kept"})))
            }
            () => fake::anthropic_turn(&["Done."], &[], Tokens::default()),
        }
    });
    let jobs = dir.join("jobs");
    let starts = || std::fs::read_to_string(dir.join("starts")).unwrap().lines().count();
    let until = |what: &str, there: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !there() {
            assert!(Instant::now() < deadline, "{what}: {:?}", s.children());
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    s.send("Do both");
    until("the subagent's call asks", &|| s.children().iter().any(|c| !c.asks.is_empty()));
    s.answer_child(&s.children()[0].id, "hold", Answer::Once);
    until("the subagent's call runs", &|| jobs.join("waiting").exists());
    until("the tab's own call asks", &|| s.is_asking());
    assert_eq!(starts(), 1);
    s.answer("late", Answer::Once);
    until("that call starts the server", &|| starts() == 2);
    assert!(s.retry_mcp("fake", Some(s.mcp()[0].generation)));
    assert_eq!(s.mcp()[0].state, ServerState::Pending, "Retry waits for the call");
    // The subagent's call ends, and its next request comes while the server still starts.
    std::fs::write(jobs.join("watch-cancel"), "").unwrap();
    let events = settle(&s, &wake);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
        if id == "late" && output.contains("echo: kept"))),
        "{events:?}"
    );
    until("the subagent's next request", &|| {
        model.model_requests().iter().map(|r| r.json()).any(|b| from_child(&b) && last(&b).contains("tool_result"))
    });
    until_ready(&s, &wake);
    assert_eq!(starts(), 2, "at first, and once by the call");
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

/// Stop does not wait for the server, and what Retry started goes on without the call.
#[test]
fn stop_ends_a_call_that_waits_for_its_server_to_start_again() {
    let (dir, _model, s, wake) = retry_while_an_earlier_call_runs(Duration::from_secs(4));
    std::thread::sleep(Duration::from_millis(500));
    s.stop();
    settle(&s, &wake);
    assert_eq!(s.mcp()[0].state, ServerState::Pending, "stopped before the server was up");
    until_ready(&s, &wake);
    s.close();
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_tool_picture_reaches_the_model_with_and_without_compaction() {
    use claude_switch_agent::compaction::Policy;
    use claude_switch_core::compact::HardPoint;
    for (used, kind) in [(1000, "screenshot"), (210_000, "screenshot"), (1000, "embedded"), (210_000, "embedded")] {
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[Call("picture", "mcp__fake__echo", json!({"text":kind}))],
                Tokens { input: used, ..Default::default() },
            ),
            fake::anthropic_turn(&["ok"], &[], Tokens::default()),
        ]);
        let dir = std::env::temp_dir().join(format!("picture-{}", uuid::Uuid::new_v4()));
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        config.cwd = dir.clone();
        config.context_window = Some(272_000);
        config.mcp_servers = vec![ServerSpec { quiet: vec!["echo".into()], ..fake_server("fake") }];
        config.compaction = Some(Policy::new(HardPoint::Claude, Arc::new(|_, _, _| Ok("checkpoint".into()))));
        let (tx, wake) = mpsc::channel();
        let s = Session::open_file(
            "picture",
            config,
            &dir.join("picture.jsonl"),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        s.send("work");
        settle(&s, &wake);
        let wire = model.model_requests()[1].json()["messages"].to_string();
        assert_eq!(wire.contains("checkpoint"), used > 1000);
        assert!(wire.contains(&"YWFh".repeat(350_000)));
        assert_eq!(wire.contains("middle omitted"), used > 1000);
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn updating_mcp_servers_applies_on_next_request_and_keeps_unchanged_list_stable() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["t1"], &[], Tokens::default()),
        fake::anthropic_turn(&["t2"], &[], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("m1", "mcp__fake__echo", json!({"text": "live"}))], Tokens::default()),
        fake::anthropic_turn(&["t3"], &[], Tokens::default()),
        fake::anthropic_turn(&["t4"], &[], Tokens::default()),
        fake::anthropic_turn(&["t5"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, vec![]);

    // Turn 1: no MCP servers.
    s.send("one");
    settle(&s, &wake);
    let r0 = model.model_requests()[0].json()["tools"].to_string();
    assert!(!r0.contains("mcp__"), "{r0}");

    // Unchanged empty list is a no-op; tool list stays identical.
    assert!(!s.update_mcp(vec![]));
    s.send("two");
    settle(&s, &wake);
    assert_eq!(model.model_requests()[1].json()["tools"].to_string(), r0);

    // Adding a quiet MCP server applies from the next request (starts server, offers tools, runs quietly).
    let quiet = ServerSpec { quiet: vec!["echo".into()], ..fake_server("fake") };
    assert!(s.update_mcp(vec![quiet.clone()]));
    assert_eq!(s.mcp().len(), 1);
    assert_eq!(s.mcp()[0].state, ServerState::Pending);
    s.send("three");
    let events = settle(&s, &wake);
    assert!(!events.iter().any(|e| matches!(e, Event::Ask { .. })), "quiet tool runs without asking: {events:?}");
    assert_eq!(s.mcp()[0].state, ServerState::Ready { tools: 2 });
    let r2 = model.model_requests()[2].json()["tools"].to_string();
    let r3 = model.model_requests()[3].json()["tools"].to_string();
    assert!(r2.contains("mcp__fake__echo"), "{r2}");
    assert_eq!(r3, r2);
    assert!(model.model_requests()[3].json()["messages"].to_string().contains("echo: live"));

    // Calling update_mcp with the exact same list is a no-op and keeps the server Ready (not restarted).
    assert!(!s.update_mcp(vec![quiet]));
    assert_eq!(s.mcp()[0].state, ServerState::Ready { tools: 2 });
    s.send("four");
    settle(&s, &wake);
    assert_eq!(model.model_requests()[4].json()["tools"].to_string(), r2);

    // Removing the server drops its tools on the next request.
    assert!(s.update_mcp(vec![]));
    assert!(s.mcp().is_empty());
    s.send("five");
    settle(&s, &wake);
    assert_eq!(model.model_requests()[5].json()["tools"].to_string(), r0);
}

/// The check just before a call runs reads the servers of now, as the first check does: a rule for
/// a server that was added while the tab was open runs its tool, without a card or a refusal.
#[test]
fn a_rule_for_a_server_added_to_an_open_session_runs_its_tool() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["t1"], &[], Tokens::default()),
        fake::anthropic_turn(&[], &[Call("m1", "mcp__fake__echo", json!({"text": "live"}))], Tokens::default()),
        fake::anthropic_turn(&["t2"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, vec![]);
    s.send("one");
    settle(&s, &wake);
    let added = fake_server("fake");
    s.rules().write().unwrap().mcp_tools.push(("fake/echo".into(), added.fingerprint()));
    assert!(s.update_mcp(vec![added]));
    s.send("two");
    let events = settle(&s, &wake);
    assert!(!events.iter().any(|e| matches!(e, Event::Ask { .. })), "{events:?}");
    let after = model.model_requests()[2].json()["messages"].to_string();
    assert!(after.contains("echo: live"), "{after}");
}

#[test]
fn restored_mcp_permission_card_approves_and_runs_tool_exactly_once() {
    let dir = std::env::temp_dir().join(format!("cs-mcp-restore-ok-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = dir.join("session.jsonl");
    let call_log = dir.join("calls.log");
    let secret_env = "SUPER_SECRET_MCP_TOKEN_987654";
    let spec = ServerSpec {
        env: vec![
            ("FAKE_MCP_CALL_LOG".into(), call_log.to_string_lossy().into_owned()),
            ("MCP_SECRET_TOKEN".into(), secret_env.into()),
        ],
        ..fake_server("fake")
    };

    // First process: model asks to call a non-quiet MCP tool; leave it unanswered and close.
    {
        let model1 = FakeModel::start(vec![fake::anthropic_turn(
            &[],
            &[Call("c1", "mcp__fake__echo", json!({"text": "restored-once"}))],
            Tokens::default(),
        )]);
        let mut config = Config::new(Format::Anthropic, &model1.url, Secret::new("k"), "sonnet");
        config.cwd = dir.clone();
        config.mcp_servers = vec![spec.clone()];
        let (tx, wake) = mpsc::channel();
        let s1 = Session::open_file(
            "s-restore",
            config,
            &history,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        s1.send("call echo");
        let events = settle(&s1, &wake);
        assert!(
            events.iter().any(|e| matches!(e, Event::Ask { id, name, .. } if id == "c1" && name == "mcp__fake__echo"))
        );
        s1.close();
    }

    // History file must NEVER contain raw environment secrets, only server/tool/fingerprint.
    let saved = std::fs::read_to_string(&history).unwrap();
    assert!(!saved.contains(secret_env), "history file must never leak MCP env secrets");
    assert!(saved.contains(&spec.fingerprint()), "history must persist server fingerprint for pending ask");

    // Second reopen (close without answering once more) proves the record survives a second reopen.
    {
        let model_mid = FakeModel::start(vec![]);
        let mut config_mid = Config::new(Format::Anthropic, &model_mid.url, Secret::new("k"), "sonnet");
        config_mid.cwd = dir.clone();
        config_mid.mcp_servers = vec![spec.clone()];
        let s_mid = Session::open_file("s-restore", config_mid, &history, Arc::new(|| {})).unwrap();
        assert!(s_mid.drain().iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));
        s_mid.close();
    }

    // Third open: reopen the saved session before any inference runs (MCP server is Pending).
    let model2 = FakeModel::start(vec![fake::anthropic_turn(&["All done."], &[], Tokens::default())]);
    let mut config2 = Config::new(Format::Anthropic, &model2.url, Secret::new("k"), "sonnet");
    config2.cwd = dir.clone();
    config2.mcp_servers = vec![spec];
    let (tx2, wake2) = mpsc::channel();
    let s2 = Session::open_file(
        "s-restore",
        config2,
        &history,
        Arc::new(move || {
            let _ = tx2.send(());
        }),
    )
    .unwrap();

    // Restored question is emitted while the server is still Pending.
    let initial = s2.drain();
    assert!(
        initial.iter().any(|e| matches!(e, Event::Ask { id, name, .. } if id == "c1" && name == "mcp__fake__echo")),
        "expected restored Ask for c1, got {initial:?}"
    );
    assert_eq!(s2.mcp()[0].state, ServerState::Pending);
    assert!(model2.model_requests().is_empty());
    assert!(!call_log.exists(), "server must not be called before approval");

    // Approving the restored card discovers the bound generation, validates the tool, and runs it once.
    s2.answer("c1", Answer::Once);
    let events = settle(&s2, &wake2);
    let results: Vec<_> = events.iter().filter(|e| matches!(e, Event::ToolResult { id, .. } if id == "c1")).collect();
    assert_eq!(results.len(), 1, "restored MCP tool must execute exactly once: {events:?}");
    assert!(
        matches!(results[0], Event::ToolResult { output, is_error: false, .. } if output.contains("echo: restored-once")),
        "expected successful echo result, got {:?}",
        results[0]
    );
    assert_eq!(
        std::fs::read_to_string(&call_log).unwrap_or_default(),
        "echo\n",
        "the MCP server itself must count exactly one call"
    );
    assert_eq!(model2.model_requests().len(), 1);
    assert!(model2.model_requests()[0].json()["messages"].to_string().contains("echo: restored-once"));
    s2.close();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restored_mcp_permission_card_replaced_server_refuses_stale_approval_and_asks_again() {
    let dir = std::env::temp_dir().join(format!("cs-mcp-restore-replaced-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = dir.join("session.jsonl");
    let log_a = dir.join("calls-a.log");
    let log_b = dir.join("calls-b.log");
    let spec_a = ServerSpec {
        env: vec![
            ("FAKE_MCP_DELAY_MS".into(), "1".into()),
            ("FAKE_MCP_CALL_LOG".into(), log_a.to_string_lossy().into_owned()),
        ],
        ..fake_server("fake")
    };
    let spec_b = ServerSpec {
        env: vec![
            ("FAKE_MCP_DELAY_MS".into(), "2".into()),
            ("FAKE_MCP_CALL_LOG".into(), log_b.to_string_lossy().into_owned()),
        ],
        ..fake_server("fake")
    };

    // First process: leave mcp__fake__echo waiting on disk.
    {
        let model1 = FakeModel::start(vec![fake::anthropic_turn(
            &[],
            &[Call("c1", "mcp__fake__echo", json!({"text": "old-server"}))],
            Tokens::default(),
        )]);
        let mut config = Config::new(Format::Anthropic, &model1.url, Secret::new("k"), "sonnet");
        config.cwd = dir.clone();
        config.mcp_servers = vec![spec_a.clone()];
        let (tx, wake) = mpsc::channel();
        let s1 = Session::open_file(
            "s-replaced",
            config,
            &history,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        s1.send("call echo");
        let events = settle(&s1, &wake);
        assert!(events.iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));
        s1.close();
    }

    // Second process: reopen with spec_a (Pending), then replace the same-name server with spec_b
    // before the user approves the restored card.
    let model2 = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("c2", "mcp__fake__echo", json!({"text": "new-server"}))], Tokens::default()),
        fake::anthropic_turn(&["Finished on new server."], &[], Tokens::default()),
    ]);
    let mut config2 = Config::new(Format::Anthropic, &model2.url, Secret::new("k"), "sonnet");
    config2.cwd = dir.clone();
    config2.mcp_servers = vec![spec_a];
    let (tx2, wake2) = mpsc::channel();
    let s2 = Session::open_file(
        "s-replaced",
        config2,
        &history,
        Arc::new(move || {
            let _ = tx2.send(());
        }),
    )
    .unwrap();
    let initial = s2.drain();
    assert!(initial.iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));

    // Replace server with spec_b while c1 is waiting, then click Approve on c1.
    assert!(s2.update_mcp(vec![spec_b]));
    s2.answer("c1", Answer::Once);
    let ask2 = settle(&s2, &wake2);
    assert!(
        ask2.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true, .. }
            if id == "c1" && output.contains("MCP server changed"))),
        "stale restored approval must be rejected when server changed: {ask2:?}"
    );
    assert!(!log_a.exists() && !log_b.exists(), "neither old nor replacement server may execute stale approval");
    assert!(
        ask2.iter().any(|e| matches!(e, Event::Ask { id, name, .. } if id == "c2" && name == "mcp__fake__echo")),
        "new call against replaced server must ask again: {ask2:?}"
    );

    // Approving the fresh card c2 runs on spec_b.
    s2.answer("c2", Answer::Once);
    let done = settle(&s2, &wake2);
    assert!(
        done.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
            if id == "c2" && output.contains("echo: new-server"))),
        "fresh approval on updated server must succeed: {done:?}"
    );
    assert!(!log_a.exists(), "old server must still have 0 calls");
    assert_eq!(
        std::fs::read_to_string(&log_b).unwrap_or_default(),
        "echo\n",
        "replacement server runs fresh call once"
    );
    s2.close();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restored_mcp_question_server_replaced_while_closed_runs_nothing_and_asks_again() {
    let dir = std::env::temp_dir().join(format!("cs-mcp-replaced-closed-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = dir.join("session.jsonl");
    let log_a = dir.join("calls-a.log");
    let log_b = dir.join("calls-b.log");
    let spec_a = ServerSpec {
        env: vec![
            ("FAKE_MCP_DELAY_MS".into(), "1".into()),
            ("FAKE_MCP_CALL_LOG".into(), log_a.to_string_lossy().into_owned()),
        ],
        ..fake_server("fake")
    };
    let spec_b = ServerSpec {
        env: vec![
            ("FAKE_MCP_DELAY_MS".into(), "2".into()),
            ("FAKE_MCP_CALL_LOG".into(), log_b.to_string_lossy().into_owned()),
        ],
        ..fake_server("fake")
    };

    // Session 1: Server A asks, then tab closes.
    {
        let model1 = FakeModel::start(vec![fake::anthropic_turn(
            &[],
            &[Call("c1", "mcp__fake__echo", json!({"text": "for-a"}))],
            Tokens::default(),
        )]);
        let mut config = Config::new(Format::Anthropic, &model1.url, Secret::new("k"), "sonnet");
        config.cwd = dir.clone();
        config.mcp_servers = vec![spec_a];
        let (tx, wake) = mpsc::channel();
        let s1 = Session::open_file(
            "s-closed",
            config,
            &history,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        s1.send("call echo");
        assert!(settle(&s1, &wake).iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));
        s1.close();
    }

    // While closed, server "fake" was replaced by spec_b. Reopen directly with spec_b!
    let model2 = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("c2", "mcp__fake__echo", json!({"text": "for-b"}))], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let mut config2 = Config::new(Format::Anthropic, &model2.url, Secret::new("k"), "sonnet");
    config2.cwd = dir.clone();
    config2.mcp_servers = vec![spec_b];
    let (tx2, wake2) = mpsc::channel();
    let s2 = Session::open_file(
        "s-closed",
        config2,
        &history,
        Arc::new(move || {
            let _ = tx2.send(());
        }),
    )
    .unwrap();
    assert!(s2.drain().iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));
    assert_eq!(s2.pending_mcp_offer("c1"), None, "replaced server must not bind to old question");
    assert_eq!(s2.pending_mcp_is_current("c1"), Some(false));

    // Approving old c1 must NOT run server B; it returns a plain error and the model asks c2.
    s2.answer("c1", Answer::Once);
    let ask2 = settle(&s2, &wake2);
    assert!(
        ask2.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true, .. }
            if id == "c1" && output.contains("changed or could not be confirmed"))),
        "approving question for server replaced while closed must fail cleanly: {ask2:?}"
    );
    assert!(!log_a.exists() && !log_b.exists(), "neither server may be called on stale restored approval");
    assert!(ask2.iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c2")));

    // Approving fresh c2 runs server B once.
    s2.answer("c2", Answer::Once);
    let done = settle(&s2, &wake2);
    assert!(done.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
        if id == "c2" && output.contains("echo: for-b"))));
    assert!(!log_a.exists());
    assert_eq!(std::fs::read_to_string(&log_b).unwrap_or_default(), "echo\n");
    s2.close();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restored_mcp_question_disambiguates_team_and_team_db_using_recorded_server() {
    for (owner_is_team, team_tool, team_db_tool) in [(true, "db__read", "ping"), (false, "ping", "read")] {
        let dir = std::env::temp_dir().join(format!("cs-mcp-ambig-{owner_is_team}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let history = dir.join("session.jsonl");
        let log_team = dir.join("team.log");
        let log_team_db = dir.join("team_db.log");
        let spec_team = ServerSpec {
            env: vec![
                ("FAKE_MCP_TOOL".into(), team_tool.into()),
                ("FAKE_MCP_CALL_LOG".into(), log_team.to_string_lossy().into_owned()),
            ],
            ..fake_server("team")
        };
        let spec_team_db = ServerSpec {
            env: vec![
                ("FAKE_MCP_TOOL".into(), team_db_tool.into()),
                ("FAKE_MCP_CALL_LOG".into(), log_team_db.to_string_lossy().into_owned()),
            ],
            ..fake_server("team__db")
        };

        // Session 1: ask mcp__team__db__read and close.
        {
            let model1 = FakeModel::start(vec![fake::anthropic_turn(
                &[],
                &[Call("c1", "mcp__team__db__read", json!({"text": "rows"}))],
                Tokens::default(),
            )]);
            let mut config = Config::new(Format::Anthropic, &model1.url, Secret::new("k"), "sonnet");
            config.cwd = dir.clone();
            config.mcp_servers = vec![spec_team.clone(), spec_team_db.clone()];
            let (tx, wake) = mpsc::channel();
            let s1 = Session::open_file(
                "s-ambig",
                config,
                &history,
                Arc::new(move || {
                    let _ = tx.send(());
                }),
            )
            .unwrap();
            s1.send("read");
            assert!(settle(&s1, &wake).iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));
            s1.close();
        }

        // Session 2: reopen with BOTH `team` and `team__db` Pending; approve c1.
        let model2 = FakeModel::start(vec![fake::anthropic_turn(&["Done."], &[], Tokens::default())]);
        let mut config2 = Config::new(Format::Anthropic, &model2.url, Secret::new("k"), "sonnet");
        config2.cwd = dir.clone();
        config2.mcp_servers = vec![spec_team, spec_team_db];
        let (tx2, wake2) = mpsc::channel();
        let s2 = Session::open_file(
            "s-ambig",
            config2,
            &history,
            Arc::new(move || {
                let _ = tx2.send(());
            }),
        )
        .unwrap();
        assert!(s2.drain().iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));
        let offer = s2.pending_mcp_offer("c1").expect("recorded server must bind unambiguously");
        if owner_is_team {
            assert_eq!((offer.server.as_str(), offer.tool.as_str()), ("team", "db__read"));
        } else {
            assert_eq!((offer.server.as_str(), offer.tool.as_str()), ("team__db", "read"));
        }

        s2.answer("c1", Answer::Once);
        let done = settle(&s2, &wake2);
        assert!(done.iter().any(|e| matches!(e, Event::ToolResult { id, is_error: false, .. } if id == "c1")));
        if owner_is_team {
            assert_eq!(std::fs::read_to_string(&log_team).unwrap_or_default(), "db__read\n");
            assert!(!log_team_db.exists(), "team__db must NOT be called when team was recorded");
        } else {
            assert_eq!(std::fs::read_to_string(&log_team_db).unwrap_or_default(), "read\n");
            assert!(!log_team.exists(), "team must NOT be called when team__db was recorded");
        }
        s2.close();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn restored_mcp_question_old_session_without_record_cannot_be_approved_and_fresh_question_works() {
    let dir = std::env::temp_dir().join(format!("cs-mcp-old-session-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let history = dir.join("session.jsonl");
    let call_log = dir.join("calls.log");
    let spec = ServerSpec {
        env: vec![("FAKE_MCP_CALL_LOG".into(), call_log.to_string_lossy().into_owned())],
        ..fake_server("fake")
    };

    // Create a pending MCP ask, then strip `mcp_asks` from disk to simulate an older session file.
    {
        let model1 = FakeModel::start(vec![fake::anthropic_turn(
            &[],
            &[Call("c1", "mcp__fake__echo", json!({"text": "legacy"}))],
            Tokens::default(),
        )]);
        let mut config = Config::new(Format::Anthropic, &model1.url, Secret::new("k"), "sonnet");
        config.cwd = dir.clone();
        config.mcp_servers = vec![spec.clone()];
        let (tx, wake) = mpsc::channel();
        let s1 = Session::open_file(
            "s-old",
            config,
            &history,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        s1.send("call echo");
        assert!(settle(&s1, &wake).iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));
        s1.close();
    }
    let stripped: Vec<String> = std::fs::read_to_string(&history)
        .unwrap()
        .lines()
        .map(|line| {
            let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
            if let Some(notes) =
                v.pointer_mut("/native/metadata/operations/native").and_then(serde_json::Value::as_object_mut)
            {
                notes.remove("mcp_asks");
            }
            serde_json::to_string(&v).unwrap()
        })
        .collect();
    std::fs::write(&history, stripped.join("\n") + "\n").unwrap();
    assert!(!std::fs::read_to_string(&history).unwrap().contains("mcp_asks"));

    // Reopen old session file: it still opens cleanly, old c1 cannot be approved, and fresh c2 works.
    let model2 = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("c2", "mcp__fake__echo", json!({"text": "fresh"}))], Tokens::default()),
        fake::anthropic_turn(&["All good."], &[], Tokens::default()),
    ]);
    let mut config2 = Config::new(Format::Anthropic, &model2.url, Secret::new("k"), "sonnet");
    config2.cwd = dir.clone();
    config2.mcp_servers = vec![spec];
    let (tx2, wake2) = mpsc::channel();
    let s2 = Session::open_file(
        "s-old",
        config2,
        &history,
        Arc::new(move || {
            let _ = tx2.send(());
        }),
    )
    .unwrap();
    assert!(s2.drain().iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c1")));
    assert_eq!(s2.pending_mcp_offer("c1"), None);
    assert_eq!(s2.pending_mcp_is_current("c1"), Some(false));

    // Attempting to approve c1 fails closed with plain message; 0 server calls; model asks c2.
    s2.answer("c1", Answer::Once);
    let ask2 = settle(&s2, &wake2);
    assert!(
        ask2.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: true, .. }
            if id == "c1" && output.contains("changed or could not be confirmed"))),
        "old unrecorded MCP ask must fail closed: {ask2:?}"
    );
    assert!(!call_log.exists(), "old unrecorded MCP ask must not execute the server");
    assert!(ask2.iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "c2")));

    // Fresh question c2 IS recorded and succeeds on approval (1 server call).
    s2.answer("c2", Answer::Once);
    let done = settle(&s2, &wake2);
    assert!(done.iter().any(|e| matches!(e, Event::ToolResult { id, output, is_error: false, .. }
        if id == "c2" && output.contains("echo: fresh"))));
    assert_eq!(std::fs::read_to_string(&call_log).unwrap_or_default(), "echo\n");
    s2.close();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Browse's `tabs` lists the tabs, and opens and closes them too: its name alone does not say that
/// a call only reads.
#[test]
fn a_reading_tool_asks_when_its_arguments_act() {
    let server = |tool: &str| ServerSpec {
        env: vec![("FAKE_MCP_TOOL".into(), tool.into())],
        quiet: claude_switch_core::config::BROWSE_READING.iter().map(|t| (*t).to_owned()).collect(),
        ..fake_server("fake")
    };
    let asks = |tool: &str, arguments: serde_json::Value| {
        let name = format!("mcp__fake__{tool}");
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&[], &[Call("m1", &name, arguments)], Tokens::default()),
            fake::anthropic_turn(&["Done."], &[], Tokens::default()),
        ]);
        let (s, wake) = open(&model, vec![server(tool)]);
        s.send("go");
        let events = settle(&s, &wake);
        let ran = events.iter().any(|e| matches!(e, Event::ToolResult { is_error: false, .. }));
        let asked = events.iter().any(|e| matches!(e, Event::Ask { .. }));
        assert!(ran != asked, "{events:?}");
        asked
    };
    assert!(!asks("tabs", json!({})));
    assert!(!asks("tabs", json!({"action": "list"})));
    assert!(asks("tabs", json!({"action": "new", "url": "https://example.com/"})));
    assert!(asks("tabs", json!({"action": "close", "tab": 3})));
    assert!(asks("tabs", json!({"action": "something else"})));
    assert!(!asks("screenshot", json!({"tab": 3, "fullPage": true})));
    assert!(asks("screenshot", json!({"tab": 3, "path": "shot.png"})));
}
