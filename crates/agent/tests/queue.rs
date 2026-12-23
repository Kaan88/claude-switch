//! Messages that wait behind a turn, when the turn does not end well.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Config, End, Event, Format, Secret, Session};
use serde_json::json;

struct Tab {
    s: Session,
    woke: mpsc::Receiver<()>,
    _dir: tempfile::TempDir,
}

fn open(model: &FakeModel, change: impl FnOnce(&mut Config)) -> Tab {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.path().to_owned();
    config.claude_home = None;
    change(&mut config);
    let (tx, woke) = mpsc::channel();
    let wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let s = Session::open_file("s", config, &dir.path().join("s.jsonl"), wake).unwrap();
    Tab { s, woke, _dir: dir }
}

impl Tab {
    /// The events until no turn runs.
    fn rest(&self) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut all = Vec::new();
        loop {
            // Before the events are taken: the end of the turn is queued by then.
            let running = self.s.is_running();
            all.extend(self.s.drain());
            if !running {
                return all;
            }
            assert!(Instant::now() < deadline, "{all:?}");
            let _ = self.woke.recv_timeout(Duration::from_millis(50));
        }
    }
}

fn says(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

fn refused() -> Reply {
    fake::error(true, 401, "authentication_error", "invalid key")
}

fn ends(events: &[Event]) -> Vec<&End> {
    events.iter().filter_map(|e| if let Event::Idle(end) = e { Some(end) } else { None }).collect()
}

/// The ids of the messages that came back, one list for each event.
fn back(events: &[Event]) -> Vec<Vec<&str>> {
    let unsent = events.iter().filter_map(|e| if let Event::Unsent(all) = e { Some(all) } else { None });
    unsent.map(|all| all.iter().map(|u| u.id.as_str()).collect()).collect()
}

#[test]
fn messages_behind_a_failed_turn_come_back_in_order_and_none_is_sent() {
    let (release, gate) = mpsc::channel();
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(refused())), says("Good."), says("Good too.")]);
    let tab = open(&model, |_| ());
    tab.s.send("first");
    let waiting = [tab.s.send("second"), tab.s.send("third"), tab.s.send("fourth")];
    release.send(()).unwrap();
    let events = tab.rest();
    assert!(matches!(ends(&events)[..], [End::Failed { .. }]), "{events:?}");
    assert_eq!(back(&events), [waiting.each_ref().map(String::as_str)], "{events:?}");
    assert_eq!(model.model_requests().len(), 1, "a waiting message went into the same failure");
    // The user sends one again once the cause is gone.
    tab.s.send("second");
    assert_eq!(ends(&tab.rest()), [&End::Done]);
    assert!(!model.model_requests()[1].json().to_string().contains("third"));
}

/// A message that is given between the end of a turn and the word of it would overtake the ones that
/// this turn gives back.
#[test]
fn a_message_does_not_pass_the_end_of_a_turn_that_was_not_told_of() {
    let (release, gate) = mpsc::channel();
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(refused())), says("Good.")]);
    let tab = open(&model, |_| ());
    tab.s.send("first");
    assert_eq!(tab.s.send_after_ends("u2".into(), "second"), Some(true));
    release.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while tab.s.is_running() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(tab.s.send_after_ends("u3".into(), "third"), None);
    assert!(!tab.s.is_running());
    assert_eq!(back(&tab.rest()), [["u2"]]);
    assert_eq!(tab.s.send_after_ends("u3".into(), "third"), Some(true));
    assert_eq!(ends(&tab.rest()), [&End::Done]);
    assert_eq!(tab.s.send_after_ends("u3".into(), "third"), Some(false), "it was recorded");
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn an_error_that_passes_holds_no_message() {
    let (release, gate) = mpsc::channel();
    let busy = fake::error(true, 500, "api_error", "the backend is down");
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(busy)), says("One."), says("Two.")]);
    let tab = open(&model, |_| ());
    tab.s.send("first");
    tab.s.send("second");
    release.send(()).unwrap();
    let events = tab.rest();
    assert_eq!(model.model_requests().len(), 3, "the refused request was sent again");
    assert_eq!(ends(&events), [&End::Done, &End::Done]);
    assert!(back(&events).is_empty());
}

/// The user's next message starts the count of calls over, so it does not meet the same limit.
#[test]
fn a_message_behind_a_turn_at_its_limit_goes_on() {
    let (release, gate) = mpsc::channel();
    let call = fake::anthropic_turn(&[], &[Call("a", "Glob", json!({"pattern": "*.none"}))], Tokens::default());
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(call)), says("Two.")]);
    let tab = open(&model, |c| c.max_turns = 1);
    tab.s.send("first");
    tab.s.send("second");
    release.send(()).unwrap();
    let events = tab.rest();
    assert_eq!(ends(&events), [&End::TurnLimit, &End::Done]);
    assert!(back(&events).is_empty());
}
