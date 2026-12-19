//! M4 A8: the Responses format, as ChatGPT sign-in takes it: `/v1/responses`, the system prompt as
//! `instructions` (never a `system` message), `store` off, streamed, and a tool call's result sent
//! back in the next request.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn settle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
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
fn a_responses_turn_sends_instructions_and_returns_a_tool_result() {
    let dir = std::env::temp_dir().join(format!("cs-responses-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "alpha\n").unwrap();
    let model = FakeModel::start(vec![
        fake::responses_turn(
            &["Reading."],
            &[Call("call_1", "Read", json!({"file_path": "a.txt"}))],
            Tokens::default(),
        ),
        fake::responses_turn(&["It says alpha."], &[], Tokens { input: 50, output: 4, ..Tokens::default() }),
    ]);
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new("access"), "gpt-6");
    config.system_prompt = "You are a test.".into();
    config.cwd = dir.clone();
    config.claude_home = None;
    let s = Session::open("s", config, Conversation::empty(), wake).unwrap();
    s.send("What is in a.txt?");
    let mut events = settle(&s, &rx);
    if s.is_asking() {
        s.answer("call_1", Answer::Once);
        events.extend(settle(&s, &rx));
    }
    let text: String = events
        .iter()
        .filter_map(|e| if let Event::Text { text, .. } = e { Some(text.as_str()) } else { None })
        .collect();
    assert!(text.contains("It says alpha."), "{events:?}");

    let requests = model.model_requests();
    assert_eq!(requests.len(), 2);
    let first = requests[0].json();
    assert_eq!(requests[0].path, "/v1/responses");
    assert_eq!(requests[0].header("authorization"), Some("Bearer access"));
    assert_eq!(first["instructions"], "You are a test.");
    assert_eq!(first["store"], false);
    assert_eq!(first["stream"], true);
    let input = first["input"].as_array().unwrap();
    assert!(!input.iter().any(|i| i["role"] == "system"), "{input:?}");
    let second = requests[1].json();
    assert_eq!(second["instructions"], "You are a test.", "the same on every request");
    let items = second["input"].to_string();
    assert!(items.contains("function_call_output") && items.contains("alpha"), "{items}");
    let _ = std::fs::remove_dir_all(dir);
}
