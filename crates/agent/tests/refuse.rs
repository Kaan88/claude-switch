//! A session that runs no tool ([`Config::refuse_tools`], the cache trial's): its tools are
//! offered as usual, and every call is refused before anything happens; none asks, so the turn
//! never waits for an answer nobody will give.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Recorded, Reply, Tokens};
use claude_switch_agent::{Config, Event, Format, REFUSED, Secret, Session};
use serde_json::json;

fn turn(cwd: &std::path::Path, script: Vec<Reply>) -> (Vec<Event>, Vec<Recorded>) {
    let model = FakeModel::start(script);
    let (tx, wake) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let told = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = cwd.to_path_buf();
    config.claude_home = None;
    config.system_prompt = "Test.".into();
    config.refuse_tools = true;
    config.max_turns = 5;
    let s = Session::open("s", config, Default::default(), told).unwrap();
    s.send("Read the file outside, then write one here");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    while !events.iter().any(|e| matches!(e, Event::Idle(_))) {
        assert!(Instant::now() < deadline, "no end: asked {:?}, {events:?}", s.is_asking());
        let _ = wake.recv_timeout(Duration::from_millis(50));
        events.extend(s.drain());
    }
    (events, model.model_requests())
}

#[test]
fn no_tool_runs_though_the_tools_are_offered_and_none_asks() {
    let dir = std::env::temp_dir().join(format!("cs-agent-refuse-{}", uuid::Uuid::new_v4().simple()));
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    // Above the session's folder, where nothing is private: an absolute path reaches it, as `..` would.
    std::fs::write(dir.join("outside.txt"), "the text outside the folder").unwrap();
    let outside = dir.join("outside.txt").to_string_lossy().into_owned();
    let zeros = Tokens::default();
    let (events, requests) = turn(
        &work,
        vec![
            fake::anthropic_turn(&["Reading it."], &[Call("r1", "Read", json!({"file_path": outside}))], zeros),
            // One that would ask: the turn would wait for an answer.
            fake::anthropic_turn(
                &["Writing one."],
                &[Call("w1", "Write", json!({"file_path": "new.txt", "content": "x"}))],
                zeros,
            ),
            fake::anthropic_turn(&["Done."], &[], zeros),
        ],
    );

    let body = requests[0].json();
    let names: Vec<&str> = body["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"Read") && names.contains(&"Write"), "offered as ever: {names:?}");
    // Three model calls: each refusal is the call's result, and the turn went on to its end.
    assert_eq!(requests.len(), 3, "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Ask { .. })), "{events:?}");
    for (i, id) in ["r1", "w1"].into_iter().enumerate() {
        assert!(
            events.iter().any(|e| matches!(e, Event::ToolResult { id: r, is_error: true, output } if r == id && output.contains(REFUSED))),
            "{events:?}"
        );
        assert!(requests[i + 1].json()["messages"].to_string().contains(REFUSED), "the model reads why, call {id}");
    }
    // Nothing ran: the file outside was never read, and none was written.
    for r in &requests {
        let sent = String::from_utf8_lossy(&r.body);
        assert!(!sent.contains("the text outside the folder"), "{sent}");
    }
    assert!(!work.join("new.txt").exists());
    let _ = std::fs::remove_dir_all(dir);
}
