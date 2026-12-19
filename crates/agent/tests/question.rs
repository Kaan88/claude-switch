//! M2 P5: questions for the user; the answers are the call's result.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Tokens};
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn open(model: &FakeModel) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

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
fn a_question_asks_and_the_reply_is_its_result() {
    let input = json!({"questions": [{"question": "Which database?", "header": "Database", "multiSelect": false,
        "options": [{"label": "SQLite", "description": "a file"}, {"label": "Postgres", "description": "a server"}]}]});
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&[], &[Call("q1", "AskUserQuestion", input)], Tokens::default()),
        fake::anthropic_turn(&["SQLite then."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model);
    s.send("Set up storage");
    let events = settle(&s, &wake);
    assert!(
        events.iter().any(|e| matches!(e, Event::Ask { id, name, .. } if id == "q1" && name == "AskUserQuestion")),
        "{events:?}"
    );
    s.answer("q1", Answer::Reply("\"Which database?\"=\"SQLite\"".into()));
    let events = settle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ToolResult { is_error: false, output, .. } if output.contains("SQLite"))),
        "{events:?}"
    );
    assert_eq!(model.model_requests().len(), 2);
    let second = model.model_requests()[1].json()["messages"].to_string();
    assert!(second.contains("Which database?") && second.contains("SQLite"), "{second}");
    assert!(!second.contains("No one could answer"), "the handler did not run: {second}");
}
