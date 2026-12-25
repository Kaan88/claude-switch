//! M4 A1: subagents. The Task tool runs a child session on the tab's model or the one the call
//! names, without a Task tool of its own; several Task calls of one step run at the same time;
//! a child's asks reach the user through the parent; stopping the parent stops its children.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::subagents::ChildState;
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn open(model: &FakeModel, name: &str) -> (Session, mpsc::Receiver<()>) {
    open_with(model, name, |_| {})
}

fn open_with(model: &FakeModel, name: &str, change: impl FnOnce(&mut Config)) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let dir = std::env::temp_dir().join(format!("cs-agent-sub-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(dir.join(".claude/agents")).unwrap();
    std::fs::write(
        dir.join(".claude/agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews code\ntools: Read, Grep\nmodel: haiku\neffort: low\n---\nYou review code carefully.\n",
    )
    .unwrap();
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir;
    config.system_prompt = "Parent prompt.".into();
    config.context_window = Some(272_000);
    config.subagent_windows.insert("haiku".into(), 48_000);
    config.subagent_models = vec!["haiku".into(), "opus".into()];
    config.claude_home = None;
    change(&mut config);
    (Session::open("parent", config, Conversation::empty(), wake).unwrap(), rx)
}

fn until(s: &Session, wake: &mpsc::Receiver<()>, what: &str, done: impl Fn(&[Event], &Session) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if done(&all, s) {
            return all;
        }
        assert!(Instant::now() < deadline, "{what}: {all:?} {:?}", s.children());
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

fn idle(events: &[Event], s: &Session) -> bool {
    events.iter().any(|e| matches!(e, Event::Idle(_))) && !s.is_running()
}

fn tool_names(body: &serde_json::Value) -> Vec<String> {
    body["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn task_offers_each_model_once_even_with_a_partial_or_repeated_list() {
    for (name, ids) in [("partial", vec!["haiku"]), ("repeated", vec!["haiku", "sonnet", "haiku", "sonnet"])] {
        let model = FakeModel::start(vec![fake::anthropic_turn(&["Done."], &[], Tokens::default())]);
        let (session, wake) = open_with(&model, name, |config| {
            config.subagent_models = ids.into_iter().map(str::to_owned).collect();
        });
        session.send("Check");
        until(&session, &wake, "idle", idle);
        let request = model.model_requests()[0].json();
        let task = request["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Task").unwrap();
        assert_eq!(task["input_schema"]["properties"]["model"]["enum"], json!(["haiku", "sonnet"]));
    }
}

#[test]
fn a_task_runs_a_child_on_the_model_it_names_and_answers_with_its_last_message() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Find x", "prompt": "Where is x defined?", "model": "haiku"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["x is in lib.rs."], &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "one");
    s.send("look for x");
    until(&s, &wake, "idle", idle);
    let r = model.model_requests();
    assert_eq!(r.len(), 3);
    let (parent, child) = (r[0].json(), r[1].json());
    assert!(tool_names(&parent).contains(&"Task".to_owned()));
    assert!(!tool_names(&child).contains(&"Task".to_owned()), "no Task of its own");
    assert_eq!(child["model"], "haiku");
    assert_eq!(r[0].json()["max_tokens"], 32_000);
    assert_eq!(child["max_tokens"], 16_000);
    let system = child["system"].to_string();
    assert!(system.contains("Parent prompt.") && system.contains("You are a subagent"), "{system}");
    assert!(child["messages"].to_string().contains("Where is x defined?"));
    let result = r[2].json()["messages"].to_string();
    assert!(result.contains("x is in lib.rs."), "{result}");
    let children = s.children();
    assert_eq!(children.len(), 1);
    assert_eq!(
        (children[0].title.as_str(), children[0].model.as_str(), children[0].kind.as_str(), children[0].state),
        ("Find x", "haiku", "general-purpose", ChildState::Done)
    );
    assert!(children[0].ended_ms.is_some());
    assert!(s.child(&children[0].id).is_some_and(|c| !c.shown().is_empty()));
}

#[test]
fn what_a_child_did_and_used_is_known_without_the_keys() {
    const KEY: &str = "fixture-secret-key";
    let tokens = |input, output| Tokens { input, output, ..Default::default() };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Find x", "prompt": "Where is x?"}))],
            tokens(900, 90),
        ),
        fake::anthropic_turn(
            &["I look for it with fixture-secret-key first."],
            &[Call("g", "Grep", json!({"pattern": "needle fixture-secret-key"}))],
            tokens(100, 10),
        ),
        fake::anthropic_turn(&["x is in lib.rs, not in fixture-secret-key."], &[], tokens(200, 20)),
        fake::anthropic_turn(&["Done."], &[], tokens(900, 90)),
    ]);
    let (s, wake) = open_with(&model, "work", |config| {
        let mut changed = Config::new(Format::Anthropic, &model.url, Secret::new(KEY), "sonnet");
        changed.cwd = config.cwd.clone();
        changed.claude_home = None;
        *config = changed;
    });
    s.send("look for x");
    until(&s, &wake, "idle", idle);
    let work = s.children()[0].work.clone();
    assert_eq!(work.last_tool.as_deref(), Some("Grep needle [key removed]"));
    assert_eq!(work.text.as_deref(), Some("x is in lib.rs, not in [key removed]."));
    assert_eq!(work.result.as_deref(), Some("x is in lib.rs, not in [key removed]."));
    let used = work.usage.expect("its own calls are counted");
    assert_eq!((used.input, used.output), (300, 30), "not the parent's");
}

#[test]
fn a_childs_long_text_is_shown_by_its_end_and_says_that_it_is_cut() {
    let words: Vec<String> = (0..600).map(|n| format!("word{n} ")).collect();
    let pieces: Vec<&str> = words.iter().map(String::as_str).collect();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Write", "prompt": "Write"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&pieces, &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "long");
    s.send("write");
    until(&s, &wake, "idle", idle);
    let work = s.children()[0].work.clone();
    let text = work.text.unwrap();
    assert!(text.starts_with('…') && text.trim_end().ends_with("word599"), "{text}");
    assert!(text.chars().count() <= 1201, "{}", text.chars().count());
    let start = work.start.unwrap();
    assert!(start.starts_with("word0 word1 ") && start.ends_with('…') && start.chars().count() == 401, "{start}");
}

#[test]
fn a_childs_last_piece_shows_though_nothing_follows_it() {
    let Reply::Sse(mut stream) = fake::anthropic_turn(&["One ", "two ", "three."], &[], Tokens::default()) else {
        unreachable!()
    };
    // The pieces come one by one, and the end of the answer long after the last.
    for (at, wait) in [(3, 50), (4, 50), (5, 6000)] {
        stream[at].0 = Duration::from_millis(wait);
    }
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Count", "prompt": "Count"}))],
            Tokens::default(),
        ),
        Reply::Sse(stream),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "silence");
    s.send("count");
    until(&s, &wake, "the last piece", |_, s| {
        s.children().first().is_some_and(|c| {
            assert!(c.state != ChildState::Done, "it showed only at the end: {:?}", c.work);
            c.work.text.as_deref() == Some("One two three.")
        })
    });
    until(&s, &wake, "idle", idle);
    assert_eq!(s.children()[0].work.result.as_deref(), Some("One two three."));
}

#[test]
fn a_task_sets_an_effort_its_model_takes() {
    let task = |id, extra: serde_json::Value| {
        let mut input = json!({"description": "Look", "prompt": "Look"});
        input.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        fake::anthropic_turn(&[], &[Call(id, "Task", input)], Tokens::default())
    };
    let answer = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![
        task("t1", json!({"model": "opus", "effort": "max"})),
        answer("hard"),
        // Over the agent file's low.
        task("t2", json!({"subagent_type": "reviewer", "effort": "high"})),
        answer("reviewed"),
        task("t3", json!({"model": "haiku", "effort": "max"})),
        task("t4", json!({"model": "other", "effort": "low"})),
        answer("Done."),
    ]);
    let (s, wake) = open_with(&model, "effort", |config| {
        config.subagent_models.push("other".into());
        let levels = |l: &[&str]| l.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
        config.subagent_efforts.insert("opus".into(), levels(&["high", "max"]));
        config.subagent_efforts.insert("haiku".into(), levels(&["low", "high"]));
    });
    s.send("look");
    let events = until(&s, &wake, "idle", idle);
    let r: Vec<_> = model.model_requests().iter().map(|r| r.json()).collect();
    assert_eq!(r.len(), 7, "the refused ones sent nothing");
    let tool = r[0]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Task").unwrap();
    assert_eq!(tool["input_schema"]["properties"]["effort"]["enum"], json!(["low", "high", "max"]));
    assert_eq!((&r[1]["model"], &r[1]["output_config"]["effort"]), (&json!("opus"), &json!("max")));
    assert_eq!((&r[3]["model"], &r[3]["output_config"]["effort"]), (&json!("haiku"), &json!("high")));
    let result = |call: &str| {
        events.iter().find_map(|e| match e {
            Event::ToolResult { id, output, is_error: true } if id == call => Some(output.clone()),
            _ => None,
        })
    };
    assert_eq!(result("t3").as_deref(), Some("haiku has no effort max. It takes: low, high."));
    assert_eq!(result("t4").as_deref(), Some("other has no effort levels to choose. Leave effort out."));
}

#[test]
fn a_reused_task_call_id_starts_a_new_child() {
    let task = || {
        fake::anthropic_turn(
            &[],
            &[Call("reused-task", "Task", json!({"description": "Look", "prompt": "Find the answer"}))],
            Tokens::default(),
        )
    };
    let model = FakeModel::start(vec![
        task(),
        fake::anthropic_turn(&["First child answer"], &[], Tokens::default()),
        fake::anthropic_turn(&["First turn done"], &[], Tokens::default()),
        task(),
        fake::anthropic_turn(&["Second child answer"], &[], Tokens::default()),
        fake::anthropic_turn(&["Second turn done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "reused-task");
    s.send("first");
    until(&s, &wake, "first idle", idle);
    s.send("second");
    let events = until(&s, &wake, "second idle", idle);
    let children = s.children();
    assert_eq!(children.len(), 2);
    assert_ne!(children[0].id, children[1].id);
    let expected = format!("Subagent ID: {}\n\nSecond child answer", children[1].id);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::ToolResult { id, output, .. } if id == "reused-task" && output == &expected
    )));
    use claude_switch_agent::shown::ShownKind;
    let results: Vec<_> = s
        .shown()
        .into_iter()
        .filter_map(|shown| match shown.kind {
            ShownKind::Tool { id, result: Some((text, false)), .. } if id == "reused-task" => Some(text),
            _ => None,
        })
        .collect();
    assert!(results == [format!("Subagent ID: {}\n\nFirst child answer", children[0].id), expected]);
}

#[test]
fn the_task_calls_of_one_step_run_at_once_up_to_the_limit() {
    let (open_gate, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[
                Call("t1", "Task", json!({"description": "One", "prompt": "first job"})),
                Call("t2", "Task", json!({"description": "Two", "prompt": "second job"})),
            ],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(fake::anthropic_turn(&["answer A"], &[], Tokens::default()))),
        fake::anthropic_turn(&["answer B"], &[], Tokens::default()),
        fake::anthropic_turn(&["Both done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "two");
    assert_eq!(s.subagent_limit(), 4);
    s.send("do both");
    // The second child asks while the first is held: they run at the same time.
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.model_requests().len() < 3 {
        assert!(Instant::now() < deadline, "the second child did not start beside the first");
        std::thread::sleep(Duration::from_millis(20));
    }
    open_gate.send(()).unwrap();
    until(&s, &wake, "idle", idle);
    let last = model.model_requests()[3].json()["messages"].to_string();
    assert!(last.contains("answer A") && last.contains("answer B"), "{last}");
    assert!(s.children().iter().all(|c| c.state == ChildState::Done));
}

#[test]
fn subagent_limit_refuses_the_second_child_and_releases_the_slot_for_retry() {
    let (open_gate, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[
                Call("t1", "Task", json!({"description": "One", "prompt": "first job"})),
                Call("t2", "Task", json!({"description": "Two", "prompt": "second job"})),
            ],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(fake::anthropic_turn(&["answer A"], &[], Tokens::default()))),
        fake::anthropic_turn(
            &[],
            &[Call("retry", "Task", json!({"description": "Two", "prompt": "second job"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["answer B"], &[], Tokens::default()),
        fake::anthropic_turn(&["Both done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "limit");
    assert_eq!(s.set_subagent_limit(1), 1);
    assert_eq!(s.set_subagent_limit(99), 16, "kept within bounds");
    s.set_subagent_limit(1);
    s.send("do both");
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.model_requests().len() < 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let children = s.children();
    assert_eq!(children.len(), 1, "the second call must not enter a queue: {children:?}");
    assert_eq!(children[0].title, "One");
    assert_eq!(children[0].state, ChildState::Running);
    open_gate.send(()).unwrap();
    until(&s, &wake, "idle", idle);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 5);
    let result = requests[2].json()["messages"].to_string();
    assert!(result.contains("answer A"), "{result}");
    let refusal = result.split_once("Not started: 1 of 1").expect("the parent sees a refusal").1;
    assert!(refusal.contains("One"), "{refusal}");
    assert!(requests[4].json()["messages"].to_string().contains("answer B"));
    let children = s.children();
    assert_eq!(children.len(), 2);
    assert_eq!(children[1].call, "retry");
    assert!(children.iter().all(|c| c.state == ChildState::Done));
}

#[test]
fn a_childs_ask_reaches_the_parent_and_its_answer_goes_back() {
    let command = if cfg!(windows) { "Write-Output hi" } else { "echo hi" };
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Run it", "prompt": "run the greeting"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&[], &[Call("b1", "Bash", json!({"command": command}))], Tokens::default()),
        fake::anthropic_turn(&["It said hi."], &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "ask");
    s.send("go");
    until(&s, &wake, "child asks", |_, s| s.children().first().is_some_and(|c| !c.asks.is_empty()));
    let child = s.children()[0].clone();
    assert_eq!(child.state, ChildState::Asking);
    assert_eq!((child.asks[0].id.as_str(), child.asks[0].name.as_str()), ("b1", "Bash"));
    s.answer_child(&child.id, "b1", Answer::Once);
    until(&s, &wake, "idle", idle);
    let result = model.model_requests()[3].json()["messages"].to_string();
    assert!(result.contains("It said hi."), "{result}");
}

#[test]
fn dropping_a_view_does_not_stop_a_running_child() {
    let (release, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("task", "Task", json!({"prompt": "Wait for the fixture"}))],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(fake::anthropic_turn(&["Child finished."], &[], Tokens::default()))),
        fake::anthropic_turn(&["Parent finished."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "running-view");
    s.send("Run a child");
    until(&s, &wake, "running", |_, _| model.model_requests().len() == 2);
    let view = s.child(&s.children()[0].id).unwrap();
    assert!(view.is_running());
    drop(view);
    release.send(()).unwrap();
    until(&s, &wake, "idle", idle);
    assert_eq!(s.children()[0].state, ChildState::Done);
}

#[test]
fn undo_and_redo_include_a_childs_edits_in_the_parent_turn() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("task", "Task", json!({"prompt": "Write an output file"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(
            &[],
            &[Call("write", "Write", json!({"file_path": "child-out.txt", "content": "made"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Child done."], &[], Tokens::default()),
        fake::anthropic_turn(&["Parent done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "undo");
    let file = s.cwd().join("child-out.txt");
    s.send("Run a child");
    until(&s, &wake, "child asks", |_, s| s.children().first().is_some_and(|c| !c.asks.is_empty()));
    s.answer_child(&s.children()[0].id, "write", Answer::Once);
    until(&s, &wake, "idle", idle);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "made");
    let id = s
        .shown()
        .into_iter()
        .find_map(|row| match row.kind {
            claude_switch_agent::shown::ShownKind::Prompt(_) => row.message_id,
            _ => None,
        })
        .unwrap();
    assert_eq!(s.stage_undo(&id, true).unwrap().files.len(), 1);
    assert!(!file.exists());
    s.redo(true).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "made");
}

#[test]
fn undo_keeps_a_file_edited_by_hand_between_two_child_writes() {
    let (allow_second_child, gate) = mpsc::channel();
    let tool = |id, name, input| fake::anthropic_turn(&[], &[Call(id, name, input)], Tokens::default());
    let file_name = "manual-between.txt";
    let model = FakeModel::start(vec![
        tool("first-task", "Task", json!({"prompt": "Create the file"})),
        tool("first-write", "Write", json!({"file_path": file_name, "content": "first"})),
        fake::anthropic_turn(&["First child done."], &[], Tokens::default()),
        Reply::Gate(gate, Box::new(tool("second-task", "Task", json!({"prompt": "Update the file"})))),
        tool("read", "Read", json!({"file_path": file_name})),
        tool("second-write", "Write", json!({"file_path": file_name, "content": "manual with next edit"})),
        fake::anthropic_turn(&["Second child done."], &[], Tokens::default()),
        fake::anthropic_turn(&["Parent done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "undo-intervening");
    let file = s.cwd().join(file_name);
    s.send("Run two children in order");
    until(&s, &wake, "first child asks", |_, s| s.children().first().is_some_and(|c| !c.asks.is_empty()));
    s.answer_child(&s.children()[0].id, "first-write", Answer::Once);
    until(&s, &wake, "first child done", |_, s| s.children()[0].state == ChildState::Done);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "first");
    std::fs::write(&file, "manual").unwrap();
    allow_second_child.send(()).unwrap();
    until(&s, &wake, "second child asks", |_, s| s.children().get(1).is_some_and(|c| !c.asks.is_empty()));
    s.answer_child(&s.children()[1].id, "second-write", Answer::Once);
    until(&s, &wake, "idle", idle);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "manual with next edit");

    let prompt = s
        .shown()
        .into_iter()
        .find_map(|row| match row.kind {
            claude_switch_agent::shown::ShownKind::Prompt(_) => row.message_id,
            _ => None,
        })
        .unwrap();
    let staged = s.stage_undo(&prompt, true).unwrap();
    assert_eq!(staged.files.len(), 1);
    assert_eq!(staged.files[0].change, claude_switch_agent::undo::FileChange::Kept);
    assert!(staged.files[0].intervening_edit);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "manual with next edit");
}

#[test]
fn stopping_the_parent_stops_its_children() {
    let (_hold, gate) = mpsc::channel::<()>();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Slow", "prompt": "take your time"}))],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(fake::anthropic_turn(&["late"], &[], Tokens::default()))),
    ]);
    let (s, wake) = open(&model, "stop");
    s.send("go");
    until(&s, &wake, "child runs", |_, s| s.children().first().is_some_and(|c| c.state == ChildState::Running));
    s.stop();
    until(&s, &wake, "idle", idle);
    until(&s, &wake, "child stopped", |_, s| s.children()[0].state == ChildState::Stopped);
}

#[test]
fn a_subagent_waits_for_a_busy_gateway_and_finishes() {
    claude_switch_agent::retry::first_wait_ms(5);
    let refused = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = refused.clone();
    let model = FakeModel::start_dynamic(move |r| {
        let body = r.json();
        if body["system"].to_string().contains("You are a subagent") {
            if seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 8 {
                return Reply::status_with(
                    429,
                    &[("x-should-retry", "true"), ("retry-after", "0")],
                    json!({"type": "error", "error": {"type": "rate_limit_error",
                        "message": "this key has as many runs as it may have; try again shortly"}}),
                );
            }
            return fake::anthropic_turn(&["child answer"], &[], Tokens::default());
        }
        if body["messages"].to_string().contains("tool_result") {
            return fake::anthropic_turn(&["Done."], &[], Tokens::default());
        }
        let task = Call("t1", "Task", json!({"description": "Look", "prompt": "Find it"}));
        fake::anthropic_turn(&[], &[task], Tokens::default())
    });
    let (s, wake) = open(&model, "busy");
    s.send("go");
    let events = until(&s, &wake, "idle", idle);
    let children = s.children();
    assert_eq!((children.len(), children[0].state, children[0].busy), (1, ChildState::Done, None));
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { output, is_error: false, .. }
            if output.contains("child answer"))),
        "{events:?}"
    );
    assert_eq!(refused.load(std::sync::atomic::Ordering::SeqCst), 9);
}

#[test]
fn an_agent_file_gives_its_instructions_tools_model_and_effort() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[
                Call(
                    "t1",
                    "Task",
                    json!({"description": "Review", "prompt": "review lib.rs", "subagent_type": "reviewer"}),
                ),
                Call("t2", "Task", json!({"description": "Nobody", "prompt": "x", "subagent_type": "ghost"})),
            ],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["Looks fine."], &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "agentfile");
    s.send("review");
    until(&s, &wake, "idle", idle);
    let r = model.model_requests();
    assert_eq!(r.len(), 3, "the unknown agent starts nothing");
    let parent = r[0].json();
    let task = parent["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Task").unwrap().clone();
    assert!(task["description"].as_str().unwrap().contains("- reviewer: Reviews code"));
    let child = r[1].json();
    assert_eq!(child["model"], "haiku");
    assert_eq!(tool_names(&child), ["Read", "Grep"]);
    assert_eq!(child["output_config"]["effort"], "low");
    assert!(child["system"].to_string().contains("You review code carefully."));
    let last = r[2].json()["messages"].to_string();
    assert!(last.contains("Looks fine.") && last.contains("There is no agent named ghost"), "{last}");
    let states: Vec<_> = s.children().iter().map(|c| (c.kind.clone(), c.state)).collect();
    assert_eq!(states, [("reviewer".to_owned(), ChildState::Done), ("ghost".to_owned(), ChildState::Failed)]);
}

#[test]
fn resume_keeps_the_conversation_and_model_only_in_its_own_session() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("one", "Task", json!({"description":"Read","prompt":"first step","model":"haiku"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["first result"], &[], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "resume");
    s.send("start");
    until(&s, &wake, "idle", idle);
    let id = s.children()[0].id.clone();
    assert!(model.model_requests()[2].json()["messages"].to_string().contains(&id));
    let again = || {
        fake::anthropic_turn(
            &[],
            &[Call("two", "Task", json!({"description":"Check","prompt":"second step","resume":id}))],
            Tokens::default(),
        )
    };
    model.push(again());
    model.push(fake::anthropic_turn(&["second result"], &[], Tokens::default()));
    model.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    s.send("continue");
    until(&s, &wake, "idle", idle);
    let r = model.model_requests();
    assert_eq!(s.children().len(), 1);
    assert_eq!(r[4].json()["model"], "haiku");
    let m = r[4].json()["messages"].to_string();
    assert!(m.contains("first step") && m.contains("first result") && m.contains("second step"));
    assert_eq!(r[5].json()["messages"].to_string().matches("first result").count(), 1);
    model.push(again());
    model.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    let (other, wake) = open(&model, "other");
    other.send("continue");
    until(&other, &wake, "idle", idle);
    assert!(other.children().is_empty());
    assert!(model.model_requests()[7].json()["messages"].to_string().contains("Unknown subagent"));
}

#[test]
fn background_permission_waits_after_parent_idle_then_wakes_once_or_stops() {
    for stop in [false, true] {
        // The child and parent may reach the provider in either order.
        let ask = || fake::anthropic_turn(&[], &[Call("b", "Bash", json!({"command":"echo test"}))], Tokens::default());
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[Call("task", "Task", json!({"description":"Check","prompt":"check","run_in_background":true}))],
                Tokens::default(),
            ),
            ask(),
            ask(),
            fake::anthropic_turn(&["waiting"], &[], Tokens::default()),
            fake::anthropic_turn(&["child done"], &[], Tokens::default()),
            fake::anthropic_turn(&["finished"], &[], Tokens::default()),
        ]);
        let (s, wake) = open(&model, "background");
        s.send("start");
        until(&s, &wake, "asks", |_, s| s.is_asking() && s.children()[0].state == ChildState::Asking);
        s.answer("b", Answer::Reject);
        until(&s, &wake, "idle", idle);
        let id = s.children()[0].id.clone();
        drop(s.child(&id));
        assert_eq!(model.model_requests().len(), 4);
        if stop {
            s.stop();
            until(&s, &wake, "stopped", |_, s| s.children()[0].state == ChildState::Stopped);
            assert_eq!(model.model_requests().len(), 4);
        } else {
            s.answer_child(&id, "b", Answer::Reject);
            let events = until(&s, &wake, "woke", idle);
            assert_eq!(events.iter().filter(|e| matches!(e, Event::Woke)).count(), 1);
            let r = model.model_requests();
            assert_eq!(r.len(), 6);
            assert_eq!(r[5].json()["messages"].to_string().matches("child done").count(), 1);
        }
    }
}

#[test]
fn automatic_turns_require_the_only_writer_and_unchanged_history() {
    let model = FakeModel::start(vec![]);
    let config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
    let file = std::env::temp_dir().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let open = || Session::open_file("s", config.clone(), &file, Arc::new(|| {}));
    let s = open().unwrap();
    // A second tab reads the file (one writer a session); it starts no automatic work.
    let reader = open().unwrap();
    assert!(reader.writer_status().is_err());
    assert!(!reader.send_if_idle("goal"));
    drop(reader);
    std::fs::write(&file, b"{}\n").unwrap();
    assert!(!s.send_if_idle("retry"));
    drop(s);
    let s = open().unwrap();
    std::fs::write(&file, b"[]\n").unwrap();
    assert!(!s.send_if_idle("goal"));
    assert!(model.model_requests().is_empty());
}

#[test]
fn background_child_lifetime_follows_undo_stop_and_owner() {
    for action in ["undo", "failed-undo", "stop", "close"] {
        let ask = || fake::anthropic_turn(&[], &[Call("b", "Bash", json!({"command":"echo test"}))], Tokens::default());
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[Call("task", "Task", json!({"description":"check","prompt":"check","run_in_background":true}))],
                Tokens::default(),
            ),
            ask(),
            ask(),
            fake::anthropic_turn(&["done"], &[], Tokens::default()),
        ]);
        let file = std::env::temp_dir().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
        config.cwd = file.parent().unwrap().to_owned();
        config.claude_home = None;
        let (tx, rx) = mpsc::channel();
        let open = || {
            Session::open_file(
                "s",
                config.clone(),
                &file,
                Arc::new({
                    let tx = tx.clone();
                    move || {
                        let _ = tx.send(());
                    }
                }),
            )
            .unwrap()
        };
        let s = open();
        let prompt = s.send("start");
        until(&s, &rx, "both ask", |_, s| s.is_asking() && s.children()[0].state == ChildState::Asking);
        s.answer("b", Answer::Reject);
        until(&s, &rx, "idle", idle);
        let id = s.children()[0].id.clone();
        let child = s.child(&id).unwrap();
        match action {
            "failed-undo" => {
                std::fs::create_dir_all(file.with_extension("undo").join("staged.json")).unwrap();
                assert!(s.stage_undo(&prompt, false).is_err());
                assert!(s.child(&id).is_some() && child.is_asking());
                s.stop();
            }
            "undo" => {
                s.stage_undo(&prompt, false).unwrap();
                assert!(s.child(&id).is_none() && s.children().is_empty());
                assert!(child.shown().is_empty());
                let boundary = s.undo_boundary().unwrap();
                model.push(fake::anthropic_turn(
                    &[],
                    &[Call("again", "Task", json!({"description":"again","prompt":"go","resume":id}))],
                    Tokens::default(),
                ));
                model.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
                s.try_send("again", Some(&boundary)).unwrap();
                until(&s, &rx, "idle", idle);
                assert!(s.children().is_empty());
            }
            "stop" => {
                s.stop();
                until(&s, &rx, "child stops", |_, s| s.children()[0].state == ChildState::Stopped);
                assert!(!s.send_if_idle("automatic"));
                drop(s);
                let reopened = open();
                reopened.settle().unwrap();
                assert!(
                    !reopened
                        .shown()
                        .iter()
                        .any(|x| matches!(x.kind, claude_switch_agent::shown::ShownKind::Background(_)))
                );
            }
            _ => {
                let retained = s.handle();
                drop(s);
                assert!(!child.is_asking());
                // The closed child's driver task must see its final Idle and transition to Stopped.
                let deadline = Instant::now() + Duration::from_secs(30);
                while !retained.children().iter().any(|c| c.state == ChildState::Stopped) {
                    assert!(
                        Instant::now() < deadline,
                        "closing child driver task stayed behind: {:?}",
                        retained.children()
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                drop(retained);
            }
        }
        assert!(!child.is_asking());
    }
}

#[test]
fn child_and_parent_draw_from_one_budget() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t", "Task", json!({"description":"check","prompt":"check"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&[], &[Call("read", "Read", json!({"file_path":"missing.txt"}))], Tokens::default()),
        fake::anthropic_turn(&["ok"], &[], Tokens::default()),
    ]);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
    config.max_turns = 22;
    let (tx, rx) = mpsc::channel();
    let s = Session::open(
        "limited",
        config,
        Conversation::empty(),
        Arc::new(move || {
            let _ = tx.send(());
        }),
    )
    .unwrap();
    s.send("start");
    let events = until(&s, &rx, "limited", idle);
    assert!(events.iter().any(|e| matches!(e, Event::Idle(claude_switch_agent::End::Done))));
    assert_eq!(model.model_requests().len(), 3);
    assert!(model.model_requests()[2].json()["messages"].to_string().contains("reserved for the parent"));
    assert!(s.budget_notice().contains("tab 2, subagents 1"));
    for _ in 0..19 {
        drop(s.begin_review().unwrap().unwrap());
    }
    assert!(s.automatic().is_err());
}

#[test]
fn reviews_and_continuations_keep_the_count_on_reopen() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
    config.max_turns = 1;
    let file = std::env::temp_dir().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let (tx, rx) = mpsc::channel();
    let wake: claude_switch_agent::Wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let open = || Session::open_file("s", config.clone(), &file, wake.clone()).unwrap();
    let s = open();
    drop(s.begin_review().unwrap().unwrap());
    let next = s.reopen_file(config.clone(), wake.clone(), None).unwrap();
    assert!(!next.send_if_idle("continue"));
    drop(s);
    drop(next);
    let s = open();
    assert!(s.begin_review().is_err());
    assert!(!s.send_if_idle("retry"));
    s.send("fresh");
    until(&s, &rx, "idle", idle);
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn resumed_child_refreshes_the_key_and_masks_both_keys_in_its_result() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("one", "Task", json!({"description":"Read","prompt":"first"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["first result"], &[], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let dir = std::env::temp_dir().join(format!("cs-resume-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("fixture-earlier"), "sonnet");
    config.cwd = dir.clone();
    config.claude_home = None;
    let key = Arc::new(std::sync::Mutex::new("fixture-earlier"));
    let saved = key.clone();
    let (tx, wake) = mpsc::channel();
    let file = dir.join("parent.jsonl");
    let s = Session::open_tab(
        "parent".into(),
        config,
        Some(&file),
        Arc::new(move || {
            let _ = tx.send(());
        }),
        Some(Arc::new(move || Ok(Secret::new(*saved.lock().unwrap())))),
    )
    .unwrap();
    s.send("start");
    until(&s, &wake, "first", idle);
    let id = s.children()[0].id.clone();
    *key.lock().unwrap() = "fixture-later";
    s.key_change_flag().store(true, std::sync::atomic::Ordering::Release);
    model.push(fake::anthropic_turn(
        &[],
        &[Call("two", "Task", json!({"description":"Check","prompt":"second","resume":id}))],
        Tokens::default(),
    ));
    model.push(fake::anthropic_turn(&["fixture-earlier and fixture-later"], &[], Tokens::default()));
    model.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    s.send("continue");
    until(&s, &wake, "resumed", idle);
    let requests = model.model_requests();
    assert!(requests[4].headers.values().any(|value| value.contains("fixture-later")));
    let result = requests[5].json()["messages"].to_string();
    assert!(result.contains("[key removed] and [key removed]"));
    assert!(!result.contains("fixture-"));
    drop(s);
    assert!(!std::fs::read_to_string(file).unwrap().contains("fixture-"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn child_background_shell_lifecycle_across_close_undo_switch_and_handover() {
    for mode in ["close", "undo", "switch", "switch_then_undo", "handover"] {
        let dir = std::env::temp_dir().join(format!("cs-child-shell-{mode}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cmd = if cfg!(windows) {
            "Write-Output ('CHILD_BG_' + 'OUTPUT'); Set-Content -Path 'started' -Value '1'; while (-not (Test-Path 'release')) { Start-Sleep -Milliseconds 50 }; Set-Content -Path 'escaped_marker' -Value '1'"
        } else {
            "printf 'CHILD_BG_%s\\n' OUTPUT; touch started; while [ ! -f release ]; do sleep 0.05; done; touch escaped_marker"
        };
        let mut replies = vec![
            fake::anthropic_turn(
                &[],
                &[Call("t1", "Task", json!({"description": "bg child", "prompt": "Start bg shell"}))],
                Tokens::default(),
            ),
            fake::anthropic_turn(
                &[],
                &[Call("cb1", "Bash", json!({"command": cmd, "run_in_background": true, "description": "child bg"}))],
                Tokens::default(),
            ),
            fake::anthropic_turn(&["Child finished."], &[], Tokens::default()),
            fake::anthropic_turn(&["Parent finished."], &[], Tokens::default()),
        ];
        if mode == "switch" {
            replies.extend([
                fake::anthropic_turn(&[], &[Call("r1", "BashOutput", json!({"bash_id": "bash_1"}))], Tokens::default()),
                fake::anthropic_turn(&["Read child shell output."], &[], Tokens::default()),
                fake::anthropic_turn(&[], &[Call("k1", "KillShell", json!({"shell_id": "bash_1"}))], Tokens::default()),
                fake::anthropic_turn(&["Killed child shell."], &[], Tokens::default()),
            ]);
        } else if mode == "handover" {
            replies.extend([
                fake::anthropic_turn(&["Handover received."], &[], Tokens::default()),
                fake::anthropic_turn(&["Child shell woke handover."], &[], Tokens::default()),
            ]);
        }
        let model = FakeModel::start(replies);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        config.cwd = dir.clone();
        config.claude_home = None;
        let (tx, rx) = mpsc::channel();
        let wake = Arc::new({
            let tx = tx.clone();
            move || {
                let _ = tx.send(());
            }
        });
        let file = dir.join("parent.jsonl");
        let s = Arc::new(Session::open_file("parent", config.clone(), &file, wake.clone()).unwrap());
        let prompt_id = s.send("launch child with bg shell");
        until(&s, &rx, "parent and finished child idle with child shell running", |events, s| {
            for c in s.children() {
                for ask in &c.asks {
                    s.answer_child(&c.id, &ask.id, Answer::Once);
                }
            }
            idle(events, s) && dir.join("started").exists() && s.children().iter().any(|c| c.state == ChildState::Done)
        });
        // The finished subagent's background command belongs to the conversation and is listed on
        // the parent's Shells list (which feeds the Shells panel).
        assert!(
            s.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()),
            "{mode}: parent shells must list the finished child's running command: {:?}",
            s.shells()
        );
        let child_id = s.children()[0].id.clone();
        let held_child = s.child(&child_id).expect("retained finished child session");

        match mode {
            "close" => {
                s.close();
                claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
                std::fs::write(dir.join("release"), "1").unwrap();
                std::thread::sleep(Duration::from_millis(300));
                assert!(!dir.join("escaped_marker").exists(), "close must end the finished child's shell");
            }
            "undo" => {
                s.stage_undo(&prompt_id, false).unwrap();
                claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
                std::fs::write(dir.join("release"), "1").unwrap();
                std::thread::sleep(Duration::from_millis(300));
                assert!(!dir.join("escaped_marker").exists(), "undo must end the finished child's shell");
            }
            "switch" => {
                let mut next_cfg = config.clone();
                next_cfg.model = "opus".into();
                let next = s.reopen_file(next_cfg, wake.clone(), None).unwrap();
                assert!(
                    next.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()),
                    "model switch must carry the finished child's shell: {:?}",
                    next.shells()
                );
                next.send("read child shell");
                let events = until(&next, &rx, "BashOutput on carried child shell", idle);
                assert!(
                    events.iter().any(|e| matches!(e, Event::ToolResult { id, output, .. } if id == "r1" && output.contains("CHILD_BG_OUTPUT"))),
                    "BashOutput on replacement must read carried child shell output: {events:?}"
                );
                next.send("kill child shell");
                until(&next, &rx, "KillShell on carried child shell", idle);
                assert!(
                    next.shells().iter().any(|sh| sh.id == "bash_1"
                        && matches!(sh.ended, Some((claude_switch_agent::tools::shells::Ending::Killed, _)))),
                    "KillShell on replacement must end carried child shell: {:?}",
                    next.shells()
                );
                std::fs::write(dir.join("release"), "1").unwrap();
                std::thread::sleep(Duration::from_millis(300));
                assert!(!dir.join("escaped_marker").exists(), "killed carried child shell must not escape");
                drop(next);
            }
            "switch_then_undo" => {
                let mut next_cfg = config.clone();
                next_cfg.model = "opus".into();
                let next = s.reopen_file(next_cfg, wake.clone(), None).unwrap();
                assert!(next.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()));
                next.stage_undo(&prompt_id, false).unwrap();
                claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));
                std::fs::write(dir.join("release"), "1").unwrap();
                std::thread::sleep(Duration::from_millis(300));
                assert!(
                    !dir.join("escaped_marker").exists(),
                    "undo of the launching prompt after a model switch must still end the child's shell"
                );
                drop(next);
            }
            "handover" => {
                let next_file = dir.join("next.jsonl");
                let next = Session::open_file("next", config.clone(), &next_file, wake.clone()).unwrap();
                s.handover_to(s.version(), &next).unwrap();
                assert!(
                    next.shells().iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()),
                    "handover must carry the finished child's shell: {:?}",
                    next.shells()
                );
                next.send("continue");
                until(&next, &rx, "handover first turn", idle);
                let reqs_before = model.model_requests().len();
                std::fs::write(dir.join("release"), "1").unwrap();
                until(&next, &rx, "carried child shell wakes handover", |_, sess| {
                    !sess.is_running() && model.model_requests().len() > reqs_before
                });
                assert!(dir.join("escaped_marker").exists(), "carried child shell must finish in handover");
                assert_eq!(model.model_requests().len(), reqs_before + 1, "carried child shell wakes once");
                drop(next);
            }
            _ => unreachable!(),
        }
        drop(held_child);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn subagent_cannot_read_or_kill_parent_or_sibling_shells() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = std::env::temp_dir().join(format!("cs-agent-sub-isolation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bg_cmd = |marker: &str, ready: &str| {
        if cfg!(windows) {
            format!(
                "Write-Output ('{marker}_' + 'SECRET'); Set-Content -Path '{ready}' -Value '1'; \
                 while (!(Test-Path 'release_all')) {{ Start-Sleep -Milliseconds 30 }}"
            )
        } else {
            format!("printf '{marker}_%s\\n' SECRET; touch {ready}; while [ ! -e release_all ]; do sleep 0.03; done")
        }
    };
    let parent_cmd = bg_cmd("PARENT", "p_ready");
    let child_a_cmd = bg_cmd("CHILDA", "a_ready");
    let child_b_cmd = bg_cmd("CHILDB", "b_ready");
    let dir_for_handler = dir.clone();
    let child_b_probe_results = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let probe_sink = child_b_probe_results.clone();
    let parent_step = Arc::new(AtomicUsize::new(0));
    let child_a_step = Arc::new(AtomicUsize::new(0));
    let child_b_step = Arc::new(AtomicUsize::new(0));

    let model = FakeModel::start_dynamic(move |rec| {
        let j = rec.json();
        let body = j["messages"].to_string();
        let is_child = j["system"].to_string().contains("subagent");
        if is_child && body.contains("CHILD_A_PROMPT") {
            match child_a_step.fetch_add(1, Ordering::SeqCst) {
                0 => fake::anthropic_turn(
                    &[],
                    &[Call(
                        "ca_bash",
                        "Bash",
                        json!({"command": child_a_cmd, "run_in_background": true, "description": "child A bg"}),
                    )],
                    Tokens::default(),
                ),
                _ => fake::anthropic_turn(&["Child A started its shell."], &[], Tokens::default()),
            }
        } else if is_child && body.contains("CHILD_B_PROMPT") {
            match child_b_step.fetch_add(1, Ordering::SeqCst) {
                0 => fake::anthropic_turn(
                    &[],
                    &[Call(
                        "cb_bash",
                        "Bash",
                        json!({"command": child_b_cmd, "run_in_background": true, "description": "child B bg"}),
                    )],
                    Tokens::default(),
                ),
                1 => {
                    // Wait until child B's own shell wrote its output before probing.
                    let deadline = std::time::Instant::now() + Duration::from_secs(30);
                    while !dir_for_handler.join("b_ready").exists() && std::time::Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    fake::anthropic_turn(
                        &[],
                        &[
                            Call("read_parent", "BashOutput", json!({"bash_id": "bash_1"})),
                            Call("read_sibling", "BashOutput", json!({"bash_id": "bash_2"})),
                            Call("read_own", "BashOutput", json!({"bash_id": "bash_3"})),
                            Call("kill_parent", "KillShell", json!({"shell_id": "bash_1"})),
                            Call("kill_sibling", "KillShell", json!({"shell_id": "bash_2"})),
                            Call("kill_own", "KillShell", json!({"shell_id": "bash_3"})),
                        ],
                        Tokens::default(),
                    )
                }
                _ => {
                    // Capture all tool_result blocks that Child B received.
                    let mut sink = probe_sink.lock().unwrap();
                    if let Some(msgs) = j["messages"].as_array() {
                        for m in msgs {
                            if let Some(blocks) = m["content"].as_array() {
                                for b in blocks {
                                    if b["type"] == "tool_result" {
                                        let id = b["tool_use_id"].as_str().unwrap_or_default().to_owned();
                                        let content = b["content"].to_string();
                                        sink.push((id, content));
                                    }
                                }
                            }
                        }
                    }
                    fake::anthropic_turn(&["Child B done."], &[], Tokens::default())
                }
            }
        } else {
            match parent_step.fetch_add(1, Ordering::SeqCst) {
                0 => fake::anthropic_turn(
                    &[],
                    &[Call(
                        "p_bash",
                        "Bash",
                        json!({"command": parent_cmd, "run_in_background": true, "description": "parent bg"}),
                    )],
                    Tokens::default(),
                ),
                1 => fake::anthropic_turn(
                    &[],
                    &[Call("t_a", "Task", json!({"description": "child A", "prompt": "CHILD_A_PROMPT"}))],
                    Tokens::default(),
                ),
                2 => fake::anthropic_turn(
                    &[],
                    &[Call("t_b", "Task", json!({"description": "child B", "prompt": "CHILD_B_PROMPT"}))],
                    Tokens::default(),
                ),
                3 => fake::anthropic_turn(&["All children done."], &[], Tokens::default()),
                4 => {
                    // Wait until child A's shell wrote its output before the parent reads it.
                    let deadline = std::time::Instant::now() + Duration::from_secs(30);
                    while !dir_for_handler.join("a_ready").exists() && std::time::Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    fake::anthropic_turn(
                        &[],
                        &[
                            Call("p_read_a", "BashOutput", json!({"bash_id": "bash_2"})),
                            Call("p_kill_a", "KillShell", json!({"shell_id": "bash_2"})),
                            Call("p_kill_p", "KillShell", json!({"shell_id": "bash_1"})),
                        ],
                        Tokens::default(),
                    )
                }
                _ => fake::anthropic_turn(&["Parent cleaned up."], &[], Tokens::default()),
            }
        }
    });

    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.clone();
    config.claude_home = None;
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let file = dir.join("parent.jsonl");
    let s = Arc::new(Session::open_file("parent", config, &file, wake).unwrap());
    s.send("start isolation test");

    use std::sync::atomic::AtomicBool;
    let child_a_asked = AtomicBool::new(false);
    let child_b_asked = AtomicBool::new(false);
    until(&s, &rx, "parent and both children finish", |events, sess| {
        for e in events {
            if let Event::Ask { id, .. } = e {
                sess.answer(id, Answer::Once);
            }
        }
        for c in sess.children() {
            for ask in &c.asks {
                if c.title == "child A" {
                    child_a_asked.store(true, Ordering::SeqCst);
                }
                if c.title == "child B" {
                    child_b_asked.store(true, Ordering::SeqCst);
                }
                sess.answer_child(&c.id, &ask.id, Answer::Once);
            }
        }
        idle(events, sess)
    });

    assert!(
        child_a_asked.load(Ordering::SeqCst),
        "child A's Bash call must still ask permission under child A's own policy"
    );
    assert!(
        child_b_asked.load(Ordering::SeqCst),
        "child B's Bash call must still ask permission under child B's own policy"
    );

    let results = child_b_probe_results.lock().unwrap();
    let result_of =
        |id: &str| -> String { results.iter().find(|(k, _)| k == id).map(|(_, v)| v.clone()).unwrap_or_default() };
    assert!(
        result_of("read_parent").contains("No background shell has the ID bash_1")
            && !result_of("read_parent").contains("PARENT_SECRET"),
        "child B must not read parent's shell bash_1: {}",
        result_of("read_parent")
    );
    assert!(
        result_of("read_sibling").contains("No background shell has the ID bash_2")
            && !result_of("read_sibling").contains("CHILDA_SECRET"),
        "child B must not read sibling child A's shell bash_2: {}",
        result_of("read_sibling")
    );
    assert!(
        result_of("read_own").contains("CHILDB_SECRET"),
        "child B must be able to read its own shell bash_3: {}",
        result_of("read_own")
    );
    assert!(
        result_of("kill_parent").contains("No background shell has the ID bash_1"),
        "child B must not kill parent's shell bash_1: {}",
        result_of("kill_parent")
    );
    assert!(
        result_of("kill_sibling").contains("No background shell has the ID bash_2"),
        "child B must not kill sibling child A's shell bash_2: {}",
        result_of("kill_sibling")
    );
    assert!(
        result_of("kill_own").contains("Ended bash_3"),
        "child B must be able to kill its own shell bash_3: {}",
        result_of("kill_own")
    );

    // Parent's and child A's shells must still be running; parent sees all three while each child sees only its own.
    let parent_shells = s.shells();
    assert!(
        parent_shells.iter().any(|sh| sh.id == "bash_1" && sh.ended.is_none()),
        "parent's bash_1 must still be running: {parent_shells:?}"
    );
    assert!(
        parent_shells.iter().any(|sh| sh.id == "bash_2" && sh.ended.is_none()),
        "child A's bash_2 must still be running: {parent_shells:?}"
    );
    assert!(
        parent_shells
            .iter()
            .any(|sh| sh.id == "bash_3"
                && matches!(sh.ended, Some((claude_switch_agent::tools::shells::Ending::Killed, _)))),
        "child B's bash_3 must be recorded as killed on parent's panel: {parent_shells:?}"
    );
    for c in s.children() {
        let cs = s.child(&c.id).expect("child session");
        let ids: Vec<String> = cs.shells().into_iter().map(|sh| sh.id).collect();
        if c.title == "child A" {
            assert_eq!(ids, vec!["bash_2".to_owned()], "child A must list only its own shell");
        } else if c.title == "child B" {
            assert_eq!(ids, vec!["bash_3".to_owned()], "child B must list only its own shell");
        }
    }

    // Parent can read child A's shell and kill both parent's and child A's shells.
    s.send("parent reads child A and cleans up");
    let events = until(&s, &rx, "parent reads and kills", idle);
    assert!(
        events.iter().any(|e| matches!(e, Event::ToolResult { id, output, .. } if id == "p_read_a" && output.contains("CHILDA_SECRET"))),
        "parent must be able to read child A's shell output: {events:?}"
    );
    assert!(
        s.shells().iter().all(|sh| sh.ended.is_some()),
        "parent must be able to kill both bash_1 and bash_2: {:?}",
        s.shells()
    );
    let _ = std::fs::write(dir.join("release_all"), "1");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn undo_with_reused_task_call_id_keeps_surviving_child_shell() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = std::env::temp_dir().join(format!("cs-agent-sub-reused-undo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let bg_cmd = |ready: &str, release: &str, done: &str| {
        if cfg!(windows) {
            format!(
                "Set-Content -Path '{ready}' -Value '1'; \
                 while (!(Test-Path '{release}')) {{ Start-Sleep -Milliseconds 30 }}; \
                 Set-Content -Path '{done}' -Value '1'"
            )
        } else {
            format!("touch {ready}; while [ ! -e {release} ]; do sleep 0.03; done; touch {done}")
        }
    };
    let cmd1 = bg_cmd("ready_1", "release_1", "survived_1");
    let cmd1_late = bg_cmd("ready_1b", "release_1b", "survived_1b");
    let cmd2 = bg_cmd("ready_2", "release_2", "escaped_2");

    let (release_child1b, child1b_gate) = mpsc::channel::<()>();
    let child1b_gate = std::sync::Mutex::new(Some(child1b_gate));

    let parent_step = Arc::new(AtomicUsize::new(0));
    let c1_step = Arc::new(AtomicUsize::new(0));
    let c1b_step = Arc::new(AtomicUsize::new(0));
    let c2_step = Arc::new(AtomicUsize::new(0));

    let model = FakeModel::start_dynamic(move |rec| {
        let j = rec.json();
        let body = j["messages"].to_string();
        let is_child = j["system"].to_string().contains("subagent");
        if is_child && body.contains("CHILD_ONE_A") {
            match c1_step.fetch_add(1, Ordering::SeqCst) {
                0 => fake::anthropic_turn(
                    &[],
                    &[Call("b_c1", "Bash", json!({"command": cmd1, "run_in_background": true}))],
                    Tokens::default(),
                ),
                _ => fake::anthropic_turn(&["Child 1A done."], &[], Tokens::default()),
            }
        } else if is_child && body.contains("CHILD_ONE_B") {
            match c1b_step.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    if let Some(gate) = child1b_gate.lock().unwrap().take() {
                        fake::Reply::Gate(
                            gate,
                            Box::new(fake::anthropic_turn(
                                &[],
                                &[Call("b_c1b", "Bash", json!({"command": cmd1_late, "run_in_background": true}))],
                                Tokens::default(),
                            )),
                        )
                    } else {
                        fake::anthropic_turn(&["Child 1B unexpected."], &[], Tokens::default())
                    }
                }
                _ => fake::anthropic_turn(&["Child 1B done."], &[], Tokens::default()),
            }
        } else if is_child && body.contains("CHILD_TWO") {
            match c2_step.fetch_add(1, Ordering::SeqCst) {
                0 => fake::anthropic_turn(
                    &[],
                    &[Call("b_c2", "Bash", json!({"command": cmd2, "run_in_background": true}))],
                    Tokens::default(),
                ),
                _ => fake::anthropic_turn(&["Child 2 done."], &[], Tokens::default()),
            }
        } else {
            match parent_step.fetch_add(1, Ordering::SeqCst) {
                // Prompt 1 launches both Child 1A (foreground) and Child 1B (background) using call id "call_dup".
                0 => fake::anthropic_turn(
                    &[],
                    &[Call("call_dup", "Task", json!({"description": "child 1A", "prompt": "CHILD_ONE_A"}))],
                    Tokens::default(),
                ),
                1 => fake::anthropic_turn(
                    &[],
                    &[Call(
                        "call_dup_bg",
                        "Task",
                        json!({"description": "child 1B", "prompt": "CHILD_ONE_B", "run_in_background": true}),
                    )],
                    Tokens::default(),
                ),
                2 => fake::anthropic_turn(&["Prompt 1 done."], &[], Tokens::default()),
                // Prompt 2 reuses BOTH provider call ids ("call_dup" and "call_dup_bg")!
                3 => fake::anthropic_turn(
                    &[],
                    &[Call("call_dup", "Task", json!({"description": "child 2", "prompt": "CHILD_TWO"}))],
                    Tokens::default(),
                ),
                4 => fake::anthropic_turn(
                    &[],
                    &[Call("call_dup_bg", "Glob", json!({"pattern": "*.none"}))],
                    Tokens::default(),
                ),
                _ => fake::anthropic_turn(&["Prompt 2 done."], &[], Tokens::default()),
            }
        }
    });

    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.clone();
    config.claude_home = None;
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let file = dir.join("parent.jsonl");
    let s = Arc::new(Session::open_file("parent", config, &file, wake).unwrap());

    let approve_children = |sess: &Session| {
        for c in sess.children() {
            for ask in &c.asks {
                sess.answer_child(&c.id, &ask.id, Answer::Once);
            }
        }
    };

    // Prompt 1: Child 1A starts bash_1 immediately; Child 1B stays gated in the background.
    let _p1 = s.send("prompt one");
    until(&s, &rx, "prompt 1 idle with bash_1 running", |events, sess| {
        approve_children(sess);
        idle(events, sess) && dir.join("ready_1").exists()
    });

    // Prompt 2: reuses call ids "call_dup" (launching Child 2 -> bash_2) and "call_dup_bg".
    let p2 = s.send("prompt two");
    until(&s, &rx, "prompt 2 idle with bash_2 running", |events, sess| {
        approve_children(sess);
        idle(events, sess) && dir.join("ready_2").exists()
    });

    // Now release Child 1B (launched by Prompt 1 under "call_dup_bg") AFTER Prompt 2 reused "call_dup_bg".
    // Child 1B starts bash_3, which must carry Prompt 1's launch identity rather than Prompt 2's.
    release_child1b.send(()).unwrap();
    until(&s, &rx, "child 1B finishes and starts bash_3", |_, sess| {
        approve_children(sess);
        dir.join("ready_1b").exists()
            && sess.children().iter().any(|c| c.title == "child 1B" && c.state == ChildState::Done)
            && !sess.is_running()
    });

    // Undo ONLY Prompt 2: Child 2's bash_2 must be ended, while BOTH Prompt 1 shells (bash_1 and bash_3) MUST survive!
    s.stage_undo(&p2, false).unwrap();
    claude_switch_agent::tools::shells::wait_closing(Duration::from_secs(5));

    std::fs::write(dir.join("release_1"), "1").unwrap();
    std::fs::write(dir.join("release_1b"), "1").unwrap();
    std::fs::write(dir.join("release_2"), "1").unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    while (!dir.join("survived_1").exists() || !dir.join("survived_1b").exists()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::sleep(Duration::from_millis(200));

    assert!(
        dir.join("survived_1").exists(),
        "undoing Prompt 2 must NOT kill Prompt 1's child shell even when call_dup was reused: {:?}",
        s.shells()
    );
    assert!(
        dir.join("survived_1b").exists(),
        "undoing Prompt 2 must NOT kill Prompt 1's late-starting child shell when call_dup_bg was reused: {:?}",
        s.shells()
    );
    assert!(
        !dir.join("escaped_2").exists(),
        "undoing Prompt 2 MUST still kill Prompt 2's own child shell: {:?}",
        s.shells()
    );
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stop_does_not_leave_child_running_when_racing_task_start() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = std::env::temp_dir().join(format!("cs-stop-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let child_called_after_stop = Arc::new(AtomicBool::new(false));
    let stopped_flag = Arc::new(AtomicBool::new(false));
    let child_flag = child_called_after_stop.clone();
    let stop_check = stopped_flag.clone();
    let model = FakeModel::start_dynamic(move |req| {
        let json = req.json();
        let sys = json["system"].to_string();
        if sys.contains("You are a subagent:") {
            if stop_check.load(Ordering::Acquire) {
                // Allow a child that already sent its HTTP request before Stop finished,
                // but never a second round after Stop has settled.
                if json["messages"].as_array().is_some_and(|a| a.len() > 1) {
                    child_flag.store(true, Ordering::Release);
                }
            }
            return fake::anthropic_turn(&[], &[Call("g1", "Glob", json!({"pattern": "*.rs"}))], Tokens::default());
        }
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "race child", "prompt": "List files"}))],
            Tokens::default(),
        )
    });

    for round in 0..10 {
        stopped_flag.store(false, Ordering::Release);
        let history = dir.join(format!("race_{round}.jsonl"));
        let mut cfg = Config::new(Format::Anthropic, &model.url, Secret::new("test-key"), "sonnet");
        cfg.cwd = dir.clone();
        cfg.system_prompt = "Parent.".into();
        cfg.claude_home = None;
        cfg.wake = true;
        let (tx, rx) = std::sync::mpsc::channel();
        let s = Session::open_file(
            format!("race_{round}"),
            cfg,
            &history,
            Arc::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        s.send("Start a subagent");
        std::thread::sleep(Duration::from_millis((round as u64) * 3));
        s.stop();
        stopped_flag.store(true, Ordering::Release);
        until(&s, &rx, "parent and children settled after Stop", |_, sess| {
            !sess.is_running() && !sess.is_asking() && !sess.has_active_children()
        });
        assert!(!s.has_active_children(), "round {round}: Stop must leave no active child running: {:?}", s.children());
        s.close();
        drop(s);
    }
    assert!(
        !child_called_after_stop.load(Ordering::Acquire),
        "a child whose parent was Stopped must not continue running additional tool rounds"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session kept in a file, as a tab opens it.
fn open_saved(model: &FakeModel, dir: &std::path::Path) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.to_path_buf();
    config.system_prompt = "Parent prompt.".into();
    config.context_window = Some(272_000);
    config.claude_home = None;
    config.wake = true;
    (Session::open_file("parent", config, &dir.join("parent.jsonl"), wake).unwrap(), rx)
}

/// Each Task call shown, by its description, with the subagent it opens.
fn task_rows(s: &Session) -> Vec<(String, Option<String>)> {
    use claude_switch_agent::shown::ShownKind;
    s.shown()
        .into_iter()
        .filter_map(|row| match row.kind {
            ShownKind::Tool { name, input, .. } if name == "Task" => {
                Some((input["description"].as_str().unwrap().to_owned(), row.subagent))
            }
            _ => None,
        })
        .collect()
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("cs-agent-sub-{name}-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn each_task_call_names_its_own_subagent_also_after_a_reopen() {
    let task = |id, input| Call(id, "Task", input);
    let answer = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![
        // Two of one step with the same words: only the record can tell them apart.
        fake::anthropic_turn(
            &[],
            &[
                task("t1", json!({"description": "Look", "prompt": "same words"})),
                task("t2", json!({"description": "Look", "prompt": "same words"})),
                task("t3", json!({"description": "No agent", "prompt": "x", "subagent_type": "nobody"})),
                task("t4", json!({"description": "No child", "prompt": "x", "resume": "unknown"})),
            ],
            Tokens::default(),
        ),
        answer("child"),
        answer("child"),
        answer("both"),
    ]);
    let dir = scratch("links");
    let (s, wake) = open_saved(&model, &dir);
    s.send("first");
    until(&s, &wake, "first idle", idle);
    let of = |call: &str| s.children().into_iter().find(|c| c.call == call).map(|c| c.id);
    let (one, two) = (of("t1").unwrap(), of("t2").unwrap());
    assert_ne!(one, two);
    // The provider uses a call id again, for a call that goes on with the second child.
    model.push(fake::anthropic_turn(
        &[],
        &[task("t1", json!({"description": "Again", "prompt": "more", "resume": two.clone()}))],
        Tokens::default(),
    ));
    model.push(answer("resumed answer"));
    model.push(answer("done"));
    s.send("second");
    until(&s, &wake, "second idle", idle);
    let expected = [
        ("Look".to_owned(), Some(one.clone())),
        ("Look".to_owned(), Some(two.clone())),
        ("No agent".to_owned(), None),
        ("No child".to_owned(), None),
        ("Again".to_owned(), Some(two.clone())),
    ];
    assert_eq!(task_rows(&s), expected);
    s.close();
    drop(s);

    let (again, _wake) = open_saved(&model, &dir);
    assert_eq!(task_rows(&again), expected);
    let children = again.children();
    assert_eq!(children.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), [one.as_str(), two.as_str()]);
    assert!(children.iter().all(|c| c.state == ChildState::Done && c.ended_ms.is_some()), "{children:?}");
    assert!(!again.has_active_children());
    let read = format!("{:?}", again.past_child(&two).unwrap().unwrap());
    assert!(read.contains("same words") && read.contains("resumed answer"), "{read}");
    assert!(again.past_child("unknown").is_none());
    // Its file is gone: nothing to open, and the row stays.
    drop(again);
    std::fs::remove_file(dir.join("parent.agents").join(format!("{one}.jsonl"))).unwrap();
    let (last, _wake) = open_saved(&model, &dir);
    assert_eq!(task_rows(&last)[0], ("Look".to_owned(), None));
    assert_eq!(last.children().len(), 1);
    drop(last);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_task_names_its_subagent_while_it_runs_and_one_cut_off_reopens_as_stopped() {
    let (_open_gate, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Slow", "prompt": "wait"}))],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(fake::anthropic_turn(&["late"], &[], Tokens::default()))),
    ]);
    let dir = scratch("cut-off");
    let (s, wake) = open_saved(&model, &dir);
    s.send("go");
    until(&s, &wake, "the child runs", |_, s| s.children().iter().any(|c| c.state == ChildState::Running));
    let id = s.children()[0].id.clone();
    assert_eq!(task_rows(&s), [("Slow".to_owned(), Some(id.clone()))]);
    until(&s, &wake, "the child asked its model", |_, _| model.model_requests().len() == 2);
    // The file as a crash leaves it now, in another folder.
    let copy = scratch("cut-off-copy");
    std::fs::create_dir_all(copy.join("parent.agents")).unwrap();
    std::fs::copy(dir.join("parent.jsonl"), copy.join("parent.jsonl")).unwrap();
    let child = format!("{id}.jsonl");
    std::fs::copy(dir.join("parent.agents").join(&child), copy.join("parent.agents").join(&child)).unwrap();
    let (again, _wake) = open_saved(&model, &copy);
    assert_eq!(task_rows(&again), [("Slow".to_owned(), Some(id))]);
    assert_eq!(again.children()[0].state, ChildState::Stopped);
    drop(again);
    s.stop();
    until(&s, &wake, "stopped", |_, s| !s.is_running() && !s.has_active_children());
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&copy);
}

#[test]
fn an_undone_task_takes_its_subagent_along_also_from_the_reopened_session() {
    let task = |id| {
        fake::anthropic_turn(&[], &[Call(id, "Task", json!({"description": id, "prompt": "go"}))], Tokens::default())
    };
    let answer = |text: &str| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![
        task("kept"),
        answer("child"),
        answer("one"),
        task("undone"),
        answer("child"),
        answer("two"),
        answer("three"),
    ]);
    let dir = scratch("undone");
    let (s, wake) = open_saved(&model, &dir);
    s.send("first");
    until(&s, &wake, "first idle", idle);
    s.send("second");
    until(&s, &wake, "second idle", idle);
    // Undone in a session that only knows both children from the file.
    s.close();
    drop(s);
    let (s, _wake) = open_saved(&model, &dir);
    assert_eq!(s.children().len(), 2);
    let mut prompts = s
        .shown()
        .into_iter()
        .filter(|r| matches!(&r.kind, claude_switch_agent::shown::ShownKind::Prompt(t) if t == "second"));
    let prompt = prompts.next_back().unwrap().message_id.unwrap();
    s.stage_undo(&prompt, false).unwrap();
    let titles = |s: &Session| s.children().into_iter().map(|c| c.title).collect::<Vec<_>>();
    assert_eq!(titles(&s), ["kept"]);
    // A redo brings it back, here and in a session opened while the undo was staged.
    let back = |s: &Session| {
        s.redo(false).unwrap();
        assert_eq!(titles(s), ["kept", "undone"]);
        let rows = task_rows(s);
        assert!(rows.len() == 2 && rows.iter().all(|(_, child)| child.is_some()), "{rows:?}");
        let child = rows[1].1.clone().unwrap();
        assert!(format!("{:?}", s.past_child(&child).unwrap().unwrap()).contains("child"));
    };
    back(&s);
    s.stage_undo(&prompt, false).unwrap();
    s.close();
    drop(s);
    let (s, _wake) = open_saved(&model, &dir);
    assert_eq!(titles(&s), ["kept"]);
    back(&s);
    s.stage_undo(&prompt, false).unwrap();
    s.close();
    drop(s);
    let (s, wake) = open_saved(&model, &dir);
    assert_eq!(s.children().len(), 1, "the undo is still staged, not final");
    s.try_send("third", s.undo_boundary().as_ref()).unwrap();
    until(&s, &wake, "third idle", idle);
    s.close();
    drop(s);
    let (again, _wake) = open_saved(&model, &dir);
    assert_eq!(again.children().iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["kept"]);
    assert_eq!(task_rows(&again).len(), 1);
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_redo_brings_back_a_child_that_ran_in_this_session() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Done", "prompt": "go"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["child"], &[], Tokens::default()),
        fake::anthropic_turn(&["one"], &[], Tokens::default()),
    ]);
    let dir = scratch("redo-live");
    let (s, wake) = open_saved(&model, &dir);
    s.send("first");
    until(&s, &wake, "idle", idle);
    let prompt = s.shown()[0].message_id.clone().unwrap();
    s.stage_undo(&prompt, false).unwrap();
    assert!(s.children().is_empty());
    s.redo(false).unwrap();
    assert_eq!(s.children()[0].state, ChildState::Done);
    assert_eq!(task_rows(&s)[0].1.as_deref(), Some(s.children()[0].id.as_str()));
    assert!(!s.has_active_children());
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_subagent_record_that_could_not_be_saved_is_tried_again_and_said() {
    // What cannot be written: everything of it, or only how it ended.
    for broken in ["native-child", "\"state\":\"done\""] {
        for retried_by_a_message in [true, false] {
            let model = FakeModel::start(vec![
                fake::anthropic_turn(
                    &[],
                    &[Call("t1", "Task", json!({"description": "Look", "prompt": "go"}))],
                    Tokens::default(),
                ),
                fake::anthropic_turn(&["child"], &[], Tokens::default()),
                fake::anthropic_turn(&["one"], &[], Tokens::default()),
                fake::anthropic_turn(&["two"], &[], Tokens::default()),
            ]);
            let dir = scratch("unsaved");
            let (s, wake) = open_saved(&model, &dir);
            assert!(!s.children_unsaved());
            s.fail_history_on(Some(broken));
            s.send("first");
            until(&s, &wake, "first idle", idle);
            assert!(s.children_unsaved(), "{broken}");
            s.fail_history_on(None);
            if retried_by_a_message {
                s.send("second");
                until(&s, &wake, "second idle", idle);
                assert!(!s.children_unsaved(), "{broken}");
            }
            s.close();
            drop(s);
            let (again, _wake) = open_saved(&model, &dir);
            assert_eq!(again.children().len(), 1, "{broken}");
            assert_eq!(again.children()[0].state, ChildState::Done, "{broken}");
            assert_eq!(task_rows(&again), [("Look".to_owned(), Some(again.children()[0].id.clone()))]);
            drop(again);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[test]
fn a_state_word_of_a_newer_version_reads_as_ended() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Look", "prompt": "go"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["child"], &[], Tokens::default()),
        fake::anthropic_turn(&["one"], &[], Tokens::default()),
    ]);
    let dir = scratch("newer-word");
    let (s, wake) = open_saved(&model, &dir);
    s.send("first");
    until(&s, &wake, "idle", idle);
    s.close();
    drop(s);
    let file = dir.join("parent.jsonl");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"state\":\"done\""), "{text}");
    std::fs::write(&file, text.replace("\"state\":\"done\"", "\"state\":\"archived\"")).unwrap();
    let (again, _wake) = open_saved(&model, &dir);
    let child = &again.children()[0];
    assert_eq!(child.state, ChildState::Stopped);
    assert!(child.ended_ms.is_some() && !again.has_active_children());
    assert_eq!(task_rows(&again)[0].1.as_ref(), Some(&child.id));
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unsaved_subagent_record_goes_along_when_the_model_is_changed() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t1", "Task", json!({"description": "Look", "prompt": "go"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["child"], &[], Tokens::default()),
        fake::anthropic_turn(&["one"], &[], Tokens::default()),
    ]);
    let dir = scratch("unsaved-switch");
    let (s, wake) = open_saved(&model, &dir);
    s.fail_history_on(Some("native-child"));
    s.send("first");
    until(&s, &wake, "first idle", idle);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "haiku");
    config.cwd = dir.clone();
    config.claude_home = None;
    let next = s.reopen_file(config, Arc::new(|| {}), None).unwrap();
    drop(s);
    next.close();
    drop(next);
    let (again, _wake) = open_saved(&model, &dir);
    assert_eq!(again.children().len(), 1);
    assert_eq!(again.children()[0].state, ChildState::Done);
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

fn turn_of(call: Call) -> Reply {
    fake::anthropic_turn(&[], &[call], Tokens::default())
}

/// Until the turn is over, allowing what a subagent or the chat itself asks.
fn allowing(
    s: &Session,
    wake: &mpsc::Receiver<()>,
    what: &str,
    done: impl Fn(&[Event], &Session) -> bool,
) -> Vec<Event> {
    until(s, wake, what, |events, s| {
        for c in s.children() {
            for ask in &c.asks {
                s.answer_child(&c.id, &ask.id, Answer::Once);
            }
        }
        for e in events {
            if let Event::Ask { id, .. } = e {
                s.answer(id, Answer::Once);
            }
        }
        done(events, s)
    })
}

/// A subagent is not told of the end of background work. It waits for it with BashOutput, which
/// answers as soon as the command ends, and may not sleep instead.
#[test]
fn a_subagent_waits_for_its_command_with_bash_output_and_not_by_sleeping() {
    let (build, sleep) = if cfg!(windows) {
        ("Start-Sleep 2; Write-Output ('BUILT_' + 'IT')", "Set-Content slept 1; Start-Sleep 100")
    } else {
        ("sleep 2; printf 'BUILT_%s\\n' IT", "touch slept; sleep 100")
    };
    let model = FakeModel::start(vec![
        turn_of(Call("t1", "Task", json!({"description": "Build", "prompt": "Build it"}))),
        turn_of(Call("start", "Bash", json!({"command": build, "run_in_background": true}))),
        turn_of(Call("sleep", "Bash", json!({"command": sleep, "timeout": 200_000}))),
        turn_of(Call("wait", "BashOutput", json!({"bash_id": "bash_1", "wait_seconds": 600}))),
        fake::anthropic_turn(&["It is built."], &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "waits");
    s.send("build");
    allowing(&s, &wake, "the build is waited for", idle);
    let r: Vec<_> = model.model_requests().iter().map(|r| r.json()).collect();
    let tool = |body: &serde_json::Value, name: &str| {
        body["tools"].as_array().unwrap().iter().find(|t| t["name"] == name).unwrap().clone()
    };
    // Only the subagent, which needs it, is offered the wait.
    assert!(tool(&r[0], "BashOutput")["input_schema"]["properties"]["wait_seconds"].is_null());
    assert!(!tool(&r[0], "Bash").to_string().contains("wait_seconds"));
    assert!(!tool(&r[1], "BashOutput")["input_schema"]["properties"]["wait_seconds"].is_null());
    assert!(tool(&r[1], "Bash").to_string().contains("wait_seconds"));
    let last = |i: usize| r[i]["messages"].as_array().unwrap().last().unwrap().to_string();
    assert!(last(2).contains("wait_seconds"), "{}", last(2));
    assert!(last(3).contains("Nothing of this command was run") && last(3).contains("wait_seconds"), "{}", last(3));
    assert!(!s.cwd().join("slept").exists());
    assert!(last(4).contains("finished, exit code 0") && last(4).contains("BUILT_IT"), "{}", last(4));
}

/// An agent whose file leaves BashOutput out is not told to wait with it, and may sleep: it has no
/// other way.
#[test]
fn a_subagent_without_bash_output_is_not_told_to_wait_with_it() {
    let (held, looped) = if cfg!(windows) {
        ("Start-Sleep 5", "foreach ($i in 1..2) { Start-Sleep 1 }; Write-Output ('SLEPT_' + 'IT')")
    } else {
        ("sleep 5", "for i in 1 2; do sleep 1; done; printf 'SLEPT_%s\\n' IT")
    };
    let model = FakeModel::start(vec![
        turn_of(Call("t1", "Task", json!({"description": "Run", "prompt": "Run it", "subagent_type": "runner"}))),
        turn_of(Call("start", "Bash", json!({"command": held, "run_in_background": true}))),
        turn_of(Call("loop", "Bash", json!({"command": looped, "timeout": 200_000}))),
        fake::anthropic_turn(&["It ran."], &[], Tokens::default()),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open_with(&model, "nowait", |config| {
        let file = config.cwd.join(".claude/agents/runner.md");
        std::fs::write(file, "---\nname: runner\ndescription: Runs\ntools: Read, Bash\n---\nYou run things.\n")
            .unwrap();
    });
    s.send("run");
    allowing(&s, &wake, "it ran", idle);
    let r: Vec<_> = model.model_requests().iter().map(|r| r.json()).collect();
    assert_eq!(tool_names(&r[1]), ["Read", "Bash"]);
    let last = |i: usize| r[i]["messages"].as_array().unwrap().last().unwrap().to_string();
    assert!(last(2).contains("bash_1"), "{}", last(2));
    assert!(last(3).contains("SLEPT_IT"), "{}", last(3));
    assert!(r[1..4].iter().all(|body| !body.to_string().contains("wait_seconds")));
}

/// The main chat is told of the end, so its long sleep is refused too, before the user is asked
/// about it; a short one runs.
#[test]
fn the_main_chat_may_sleep_only_shortly() {
    let command = |seconds: u32| {
        if cfg!(windows) {
            format!("Start-Sleep {seconds}; Write-Output ('SLEPT_' + 'IT')")
        } else {
            format!("sleep {seconds}; printf 'SLEPT_%s\\n' IT")
        }
    };
    let model = FakeModel::start(vec![
        turn_of(Call("long", "Bash", json!({"command": command(100)}))),
        turn_of(Call("short", "Bash", json!({"command": command(1)}))),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "sleeps");
    s.send("go");
    let events = allowing(&s, &wake, "both answered", idle);
    let result = |call: &str| {
        events
            .iter()
            .find_map(|e| match e {
                Event::ToolResult { id, output, is_error, .. } if id == call => Some((output.clone(), *is_error)),
                _ => None,
            })
            .unwrap()
    };
    let (long, error) = result("long");
    assert!(error && long.contains("you are told when it ends") && !long.contains("wait_seconds"), "{long}");
    let asked: Vec<_> =
        events.iter().filter_map(|e| if let Event::Ask { id, .. } = e { Some(id) } else { None }).collect();
    assert_eq!(asked, ["short"]);
    let (short, error) = result("short");
    assert!(!error && short.contains("SLEPT_IT"), "{short}");
}

/// Stop is heard while a subagent waits.
#[test]
fn stop_ends_a_subagents_wait() {
    let held = if cfg!(windows) { "Start-Sleep 60" } else { "sleep 60" };
    let model = FakeModel::start(vec![
        turn_of(Call("t1", "Task", json!({"description": "Build", "prompt": "Build it"}))),
        turn_of(Call("start", "Bash", json!({"command": held, "run_in_background": true}))),
        turn_of(Call("wait", "BashOutput", json!({"bash_id": "bash_1", "wait_seconds": 600}))),
    ]);
    let (s, wake) = open(&model, "stopwait");
    s.send("build");
    allowing(&s, &wake, "the wait is asked for", |_, _| model.model_requests().len() == 3);
    std::thread::sleep(Duration::from_millis(500));
    assert!(s.is_running(), "it waits");
    s.stop();
    until(&s, &wake, "stopped", |_, s| !s.is_running());
    s.close();
}

#[test]
fn a_child_read_uses_its_own_image_capability_even_when_the_parent_can_see() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jP9sAAAAASUVORK5CYII=";
    for supports in [false, true] {
        let read =
            |id| fake::anthropic_turn(&[], &[Call(id, "Read", json!({"file_path": "one.png"}))], Tokens::default());
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[Call("task", "Task", json!({"description":"Inspect", "prompt":"Read one.png", "model":"haiku"}))],
                Tokens::default(),
            ),
            read("child-read"),
            fake::anthropic_turn(&["Checked."], &[], Tokens::default()),
            read("parent-read"),
            fake::anthropic_turn(&["Done."], &[], Tokens::default()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one.png"), STANDARD.decode(png).unwrap()).unwrap();
        let (session, wake) = open_with(&model, "image", |config| {
            config.cwd = dir.path().to_owned();
            config.model_images.insert("sonnet".into(), true);
            config.model_images.insert("haiku".into(), supports);
        });
        session.send("Delegate and then read one.png yourself.");
        until(&session, &wake, "both reads finished", idle);
        let requests = model.model_requests();
        assert_eq!(requests.len(), 5);
        let child = requests[2].json();
        assert_eq!(child["model"], "haiku");
        let messages = child["messages"].to_string();
        assert!(messages.contains("child-read"));
        assert_eq!(messages.contains(png), supports);
        assert_eq!(messages.contains("image/png"), supports);
        assert_eq!(messages.contains("no confirmed picture support"), !supports, "{messages}");
        let parent = requests[4].json();
        assert_eq!(parent["model"], "sonnet");
        assert!(parent["messages"].to_string().contains(png));
    }
}

#[test]
fn refreshing_image_support_reaches_running_and_future_children() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jP9sAAAAASUVORK5CYII=";
    let (release, gate) = mpsc::channel();
    let task = |id| {
        fake::anthropic_turn(
            &[],
            &[Call(id, "Task", json!({"prompt":"Read one.png", "model":"haiku"}))],
            Tokens::default(),
        )
    };
    let read = |id| fake::anthropic_turn(&[], &[Call(id, "Read", json!({"file_path":"one.png"}))], Tokens::default());
    let done = || fake::anthropic_turn(&["Done."], &[], Tokens::default());
    let model = FakeModel::start(vec![
        task("first"),
        Reply::Gate(gate, Box::new(read("running-read"))),
        done(),
        task("second"),
        read("future-read"),
        done(),
        done(),
    ]);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("one.png"), STANDARD.decode(png).unwrap()).unwrap();
    let (session, wake) = open_with(&model, "live-image", |config| {
        config.cwd = dir.path().to_owned();
        config.model_images.insert("haiku".into(), true);
    });
    session.send("Have two children read one.png in sequence.");
    until(&session, &wake, "first child request", |_, _| model.model_requests().len() == 2);
    session.set_model_images(std::collections::HashMap::from([("haiku".into(), false)]));
    release.send(()).unwrap();
    until(&session, &wake, "both children finished", idle);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 7);
    for (index, id) in [(2, "running-read"), (5, "future-read")] {
        let child = requests[index].json();
        assert_eq!(child["model"], "haiku");
        let messages = child["messages"].to_string();
        assert!(messages.contains(id) && messages.contains("no confirmed picture support"), "{messages}");
        assert!(!messages.contains(png) && !messages.contains("image/png"));
    }
}

#[test]
fn subagent_limit_survives_immediate_close_and_model_change() {
    let model = FakeModel::start(vec![]);
    let dir = tempfile::tempdir().unwrap();
    let (chat, _) = open_saved(&model, dir.path());
    chat.set_subagent_limit(2);
    chat.set_subagent_limit(10);
    chat.close();
    drop(chat);
    let (chat, _) = open_saved(&model, dir.path());
    assert_eq!(chat.subagent_limit(), 10);
    assert_eq!(chat.set_subagent_limit(99), 16);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "opus");
    config.cwd = dir.path().to_path_buf();
    let switched = chat.reopen_file(config, Arc::new(|| {}), None).unwrap();
    assert_eq!(switched.subagent_limit(), 16);
}

#[test]
fn subagent_limit_uses_the_setting_only_for_new_chats() {
    let model = FakeModel::start(vec![]);
    let dir = tempfile::tempdir().unwrap();
    let open = |name: &str, limit: usize| {
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
        config.cwd = dir.path().to_path_buf();
        config.subagent_limit = limit;
        Session::open_file(name, config, &dir.path().join(format!("{name}.jsonl")), Arc::new(|| {})).unwrap()
    };
    assert_eq!(open("new", 12).subagent_limit(), 12);
    assert_eq!(open("new", 3).subagent_limit(), 12);
    // The original default needs no new record. An existing chat without one keeps four.
    assert_eq!(open("old", 4).subagent_limit(), 4);
    assert_eq!(open("old", 3).subagent_limit(), 4);
}

#[test]
fn subagent_limit_warns_on_failed_write_and_retries_on_close() {
    let model = FakeModel::start(vec![]);
    let dir = tempfile::tempdir().unwrap();
    let (chat, wake) = open_saved(&model, dir.path());
    chat.fail_history_on(Some("native-subagent-limit"));
    chat.set_subagent_limit(10);
    until(&chat, &wake, "failed limit save", |_, s| s.children_unsaved());
    chat.fail_history_on(None);
    drop(chat);
    let (chat, _) = open_saved(&model, dir.path());
    assert_eq!(chat.subagent_limit(), 10);
}

#[test]
fn subagent_limit_reload_on_writer_takeover() {
    let model = FakeModel::start(vec![]);
    let dir = tempfile::tempdir().unwrap();
    let (owner, _) = open_saved(&model, dir.path());
    let (reader, _) = open_saved(&model, dir.path());
    assert!(reader.is_read_only());
    assert_eq!(reader.set_subagent_limit(14), 4);
    owner.set_subagent_limit(7);
    drop(owner);
    reader.prepare_action().unwrap();
    assert_eq!(reader.subagent_limit(), 7);
}

#[test]
fn subagent_limit_refuses_background_and_resume_without_changing_the_original() {
    let (release, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("old", "Task", json!({"description":"Old","prompt":"first job"}))],
            Tokens::default(),
        ),
        fake::anthropic_turn(&["first result"], &[], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "limit-resume");
    s.set_subagent_limit(1);
    s.send("start");
    until(&s, &wake, "idle", idle);
    let old = s.children()[0].clone();
    model.push(fake::anthropic_turn(
        &[],
        &[
            Call("busy", "Task", json!({"description":"Busy","prompt":"second job"})),
            Call("bg", "Task", json!({"description":"Later","prompt":"more","run_in_background":true})),
            Call("resume", "Task", json!({"description":"Resume","prompt":"again","resume":old.id})),
        ],
        Tokens::default(),
    ));
    model.push(Reply::Gate(gate, Box::new(fake::anthropic_turn(&["second result"], &[], Tokens::default()))));
    model.push(fake::anthropic_turn(&["done"], &[], Tokens::default()));
    s.send("continue");
    until(&s, &wake, "second job", |_, _| model.model_requests().len() >= 5);
    let children = s.children();
    assert_eq!(children.len(), 2);
    assert_eq!(children[0], old);
    assert_eq!(children[1].call, "busy");
    release.send(()).unwrap();
    until(&s, &wake, "idle", idle);
    let requests = model.model_requests();
    assert_eq!(requests.len(), 6);
    assert_eq!(requests[5].json()["messages"].to_string().matches("Not started: 1 of 1").count(), 2);
    assert_eq!(s.children()[0], old);
}

#[test]
fn a_promoted_task_reads_parent_and_user_messages_once() {
    let (release, gate) = mpsc::channel();
    let say = |text| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t", "Task", json!({"description":"Check","prompt":"work"}))],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(say("first reply"))),
    ]);
    let (s, wake) = open(&model, "promote");
    s.send("go");
    until(&s, &wake, "child started", |_, s| s.can_move_foreground() && model.model_requests().len() == 2);
    let id = s.children()[0].id.clone();
    model.push(fake::anthropic_turn(
        &[],
        &[Call("m", "SendMessage", json!({"id":id,"message":"parent-note-1"}))],
        Tokens::default(),
    ));
    model.push(say("waiting"));
    let queued = s.send("change course");
    assert!(s.move_foreground(&queued));
    until(&s, &wake, "parent idle", idle);
    assert!(model.model_requests()[3].json()["messages"].to_string().contains("Message queued"));
    assert!(s.message_child(&id, "user-note-2"));
    model.push(say("parent note received"));
    model.push(say("child-finished-3"));
    model.push(say("done"));
    release.send(()).unwrap();
    until(&s, &wake, "one report", |_, s| {
        !s.has_active_children() && !s.is_running() && model.model_requests().len() >= 7
    });
    let requests = model.model_requests();
    assert_eq!(requests.len(), 7);
    let child = requests[5].json()["messages"].to_string();
    assert_eq!(child.matches("parent-note-1").count(), 1);
    assert_eq!(child.matches("user-note-2").count(), 1);
    assert!(child.contains("not user approval"));
    assert_eq!(requests[6].json()["messages"].to_string().matches("child-finished-3").count(), 1);
    assert!(!s.message_child(&id, "late"));
    assert!(!s.stop_child(&id));
}

#[test]
fn stopping_one_background_task_reports_its_end_once() {
    let (_release, gate) = mpsc::channel();
    let say = |text| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t", "Task", json!({"description":"Check","prompt":"work"}))],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(say("too late"))),
        say("waiting"),
        say("done"),
    ]);
    let (s, wake) = open(&model, "stop-one");
    s.send("go");
    until(&s, &wake, "child started", |_, s| s.can_move_foreground() && model.model_requests().len() == 2);
    let queued = s.send("do something else");
    assert!(s.move_foreground(&queued));
    until(&s, &wake, "parent idle", idle);
    let id = s.children()[0].id.clone();
    assert!(s.stop_child(&id));
    assert!(!s.stop_child(&id));
    until(&s, &wake, "child ended", |_, s| !s.has_active_children());
    assert_eq!(s.children()[0].state, ChildState::Stopped);
    assert!(s.has_pending_news() || model.model_requests().len() == 4 || s.is_running(), "missing stop notification");
    until(&s, &wake, "one stop report", |_, s| !s.is_running() && model.model_requests().len() == 4);
    assert!(!s.has_pending_news());
}

#[test]
fn a_child_message_that_needs_permission_keeps_the_slot() {
    let (release, gate) = mpsc::channel();
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t", "Task", json!({"description":"Check","prompt":"work"}))],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(fake::anthropic_turn(&["first complete reply"], &[], Tokens::default()))),
        fake::anthropic_turn(&[], &[Call("ask", "Bash", json!({"command":"echo hello"}))], Tokens::default()),
        fake::anthropic_turn(&["second reply"], &[], Tokens::default()),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "queued-ask");
    s.send("go");
    until(&s, &wake, "first child turn", |_, _| model.model_requests().len() == 2);
    let id = s.children()[0].id.clone();
    assert!(s.message_child(&id, "check the greeting"));
    release.send(()).unwrap();
    until(&s, &wake, "permission", |_, s| s.children()[0].state == ChildState::Asking);
    assert!(s.has_active_children());
    s.answer_child(&id, "ask", Answer::Once);
    until(&s, &wake, "idle", idle);
    assert!(model.model_requests()[4].json()["messages"].to_string().contains("second reply"));
    assert!(model.model_requests()[4].json()["messages"].to_string().contains("first complete reply"));
}

#[test]
fn parent_kill_shell_stops_a_promoted_task_by_subagent_id() {
    let (_release, gate) = mpsc::channel();
    let say = |text| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("task", "Task", json!({"description":"Review","prompt":"work"}))],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(say("too late"))),
    ]);
    let (s, wake) = open(&model, "parent-kill");
    s.send("review");
    until(&s, &wake, "child started", |_, s| s.can_move_foreground() && model.model_requests().len() == 2);
    let id = s.children()[0].id.clone();
    model.push(fake::anthropic_turn(&[], &[Call("kill", "KillShell", json!({"shell_id":id}))], Tokens::default()));
    model.push(say("stopped"));
    // A stop report may arrive during the turn or wake the parent after it.
    model.push(say("acknowledged"));
    let queued = s.send("stop that review");
    assert!(s.move_foreground(&queued));
    let events = until(&s, &wake, "parent stopped the child", |events, s| idle(events, s) && !s.has_active_children());
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult {id, output, is_error:false}
        if id == "kill" && output.contains("Stop requested"))));
    assert_eq!(s.children()[0].state, ChildState::Stopped);
    assert!(!s.stop_child(&id));
}

#[test]
fn task_cannot_resume_a_finished_workflow_agent() {
    let say = |text| fake::anthropic_turn(&[text], &[], Tokens::default());
    let plan = json!({"steps":[{"id":"review","agent":{"prompt":"Review this."}}]});
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("flow", "Workflow", json!({"plan":plan}))], Tokens::default()),
        say("reviewed"),
        say("done"),
    ]);
    let (s, wake) = open_with(&model, "workflow-resume", |config| config.workflows = true);
    s.send("run the workflow");
    until(&s, &wake, "workflow done", idle);
    let agents = s.children();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0].kind, "workflow");
    assert!(!s.has_active_children());
    assert!(!s.message_child(&agents[0].id, "more"));
    model.push(fake::anthropic_turn(
        &[],
        &[Call(
            "resume",
            "Task",
            json!({
                "description":"Resume", "prompt":"more", "resume":agents[0].id
            }),
        )],
        Tokens::default(),
    ));
    model.push(say("done"));
    s.send("continue");
    let events = until(&s, &wake, "resume refused", idle);
    assert!(events.iter().any(|e| matches!(e, Event::ToolResult {id, output, is_error:true}
        if id == "resume" && output.contains("Unknown subagent ID"))));
    assert_eq!(s.children(), agents);
    assert_eq!(model.model_requests().len(), 5);
}

#[test]
fn unread_message_preserves_the_child_exit_reason() {
    for stopped in [false, true] {
        let (release, gate) = mpsc::channel();
        let model = FakeModel::start(vec![
            fake::anthropic_turn(
                &[],
                &[Call("t", "Task", json!({"description":"Check","prompt":"work"}))],
                Tokens::default(),
            ),
            Reply::Gate(gate, Box::new(fake::error(true, 401, "authentication_error", "invalid key"))),
            fake::anthropic_turn(&["done"], &[], Tokens::default()),
        ]);
        let (s, wake) = open(&model, if stopped { "miss-stop" } else { "miss-fail" });
        s.send("go");
        until(&s, &wake, "child started", |_, _| model.model_requests().len() == 2);
        let id = s.children()[0].id.clone();
        assert!(s.message_child(&id, "queued-note"));
        if stopped {
            assert!(s.stop_child(&id));
        } else {
            release.send(()).unwrap();
        }
        let events = until(&s, &wake, "end reported", idle);
        let reason = if stopped { "was stopped" } else { "failed" };
        assert!(
            events.iter().any(|e| matches!(e, Event::ToolResult {id, output, is_error:true}
            if id == "t" && output.contains(reason) && output.contains("before reading a queued message"))),
            "{events:?}"
        );
    }
}

#[test]
fn one_press_moves_all_tasks_of_this_step_only() {
    let (_a, a) = mpsc::channel();
    let (_b, b) = mpsc::channel();
    let (next, c) = mpsc::channel();
    let task = |id| Call(id, "Task", json!({"description":id,"prompt":id}));
    let held = |gate| Reply::Gate(gate, Box::new(fake::anthropic_turn(&["result"], &[], Tokens::default())));
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[task("first"), task("second")], Tokens::default()),
        held(a),
        held(b),
        fake::anthropic_turn(&[], &[task("next")], Tokens::default()),
        held(c),
        fake::anthropic_turn(&["done"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, "move-step");
    s.send("go");
    until(&s, &wake, "both children started", |_, s| s.can_move_foreground() && model.model_requests().len() == 3);
    let queued = s.send("change course");
    assert!(s.move_foreground(&queued));
    until(&s, &wake, "next foreground step", |_, s| s.can_move_foreground() && model.model_requests().len() == 5);
    let request = model.model_requests()[3].json()["messages"].to_string();
    assert_eq!(request.matches("Subagent ID:").count(), 2);
    assert!(request.contains("change course"));
    next.send(()).unwrap();
    until(&s, &wake, "next answer", idle);
    assert_eq!(s.children().iter().filter(|c| c.state == ChildState::Running).count(), 2);
    s.stop();
}
