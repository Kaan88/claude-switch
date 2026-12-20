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
    config.subagent_models = vec!["haiku".into(), "opus".into()];
    config.claude_home = None;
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
    assert_eq!(s.children().len(), 2);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::ToolResult { id, output, .. } if id == "reused-task" && output == "Second child answer"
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
    assert_eq!(results, ["First child answer", "Second child answer"]);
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
fn with_a_limit_of_one_the_second_child_waits_for_the_first() {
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
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(model.model_requests().len(), 2, "the second waits for a place");
    let mut states: Vec<_> = s.children().iter().map(|c| format!("{:?}", c.state)).collect();
    states.sort();
    assert_eq!(states, ["Running", "Waiting"], "either may take the place first");
    open_gate.send(()).unwrap();
    until(&s, &wake, "idle", idle);
    assert!(s.children().iter().all(|c| c.state == ChildState::Done));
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
