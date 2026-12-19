//! Sessions nobody answers (`Config::unattended`), and what a model's use of one call id twice does.

use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::config::Unattended;
use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn open(model: &FakeModel, unattended: Option<Unattended>) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = std::env::temp_dir();
    config.claude_home = None;
    config.unattended = unattended;
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

fn until(s: &Session, wake: &mpsc::Receiver<()>, done: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if done(&all) {
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

fn idle(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::Idle(_)))
}

fn bash(id: &str) -> Reply {
    fake::anthropic_turn(&[], &[Call(id, "Bash", json!({"command": "echo hi"}))], Tokens::default())
}

fn says(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

/// A message that arrives in the very moment a call is declined steers the turn: there is no pause
/// in which it could start a turn of its own and take this one's end away.
#[test]
fn a_declined_call_never_pauses_its_turn() {
    let model = FakeModel::start(vec![bash("t1"), says("Done.")]);
    let session: Arc<OnceLock<Session>> = Arc::default();
    let there = session.clone();
    let decline = Unattended(Arc::new(move |name, _| {
        let s = there.get().unwrap();
        assert!(s.is_running() && !s.is_asking());
        s.send("and this");
        format!("{name} is not for this job")
    }));
    let (s, wake) = open(&model, Some(decline));
    let s = session.get_or_init(|| s);
    s.send("go");
    let events = until(s, &wake, idle);
    let order: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Taken(1) => Some("taken"),
            Event::Declined { id, .. } if id == "t1" => Some("declined"),
            Event::ToolResult { output, is_error: true, .. } if output == "Bash is not for this job" => Some("result"),
            Event::Ask { .. } => Some("ask"),
            Event::Idle(End::Done) => Some("idle"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["taken", "declined", "result", "taken", "idle"], "{events:?}");
    assert!(!s.is_running());
    let second = model.model_requests()[1].json()["messages"].to_string();
    assert!(second.contains("and this") && second.contains("is not for this job"), "{second}");
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Calling)).count(), 2);
}

#[test]
fn a_call_id_used_again_in_a_later_turn_asks_again() {
    let model = FakeModel::start(vec![bash("t1"), says("One."), bash("t1"), says("Two.")]);
    let (s, wake) = open(&model, None);
    for prompt in ["first", "second"] {
        s.send(prompt);
        until(&s, &wake, |e| e.iter().any(|e| matches!(e, Event::Ask { id, .. } if id == "t1")));
        s.answer("t1", Answer::Reject);
        let events = until(&s, &wake, idle);
        assert!(events.iter().any(|e| matches!(e, Event::ToolResult { is_error: true, .. })), "{prompt}: {events:?}");
    }
    // And where nobody answers, both are declined.
    let model = FakeModel::start(vec![bash("t1"), says("One."), bash("t1"), says("Two.")]);
    let (s, wake) = open(&model, Some(Unattended(Arc::new(|_, _| "no".into()))));
    for prompt in ["first", "second"] {
        s.send(prompt);
        let events = until(&s, &wake, idle);
        assert!(events.iter().any(|e| matches!(e, Event::Declined { .. })), "{prompt}: {events:?}");
    }
}
