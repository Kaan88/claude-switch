//! Cards nobody answers (`Config::answer_within`): the time is given by the tests, but for the one
//! that looks at the timer itself.

use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::subagents::ChildState;
use claude_switch_agent::{
    ANSWER_WITHIN, Answer, AnswerBy, Config, End, Event, Format, Secret, Session, was_unanswered,
};
use serde_json::{Value, json};

type Opened = (Session, mpsc::Receiver<()>);

fn open_with(model: &FakeModel, dir: &Path, set: impl FnOnce(&mut Config)) -> Opened {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("k"), "sonnet");
    config.cwd = dir.to_owned();
    config.claude_home = None;
    config.answer_within = Some(ANSWER_WITHIN);
    set(&mut config);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open_file("s", config, &dir.join("s.jsonl"), wake).unwrap(), rx)
}

fn open(model: &FakeModel, dir: &Path) -> Opened {
    open_with(model, dir, |_| {})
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

fn asked(s: &Session, wake: &mpsc::Receiver<()>, n: usize) {
    until(s, wake, |e| e.iter().filter(|e| matches!(e, Event::Ask { .. })).count() == n);
}

fn idle(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::Idle(_)))
}

fn result<'a>(events: &'a [Event], call: &str) -> (&'a str, bool) {
    let mut all = events.iter().filter_map(|e| match e {
        Event::ToolResult { id, output, is_error } if id == call => Some((output.as_str(), *is_error)),
        _ => None,
    });
    let first = all.next().unwrap_or_else(|| panic!("{call} has no result: {events:?}"));
    assert!(all.next().is_none(), "{call} was answered twice: {events:?}");
    first
}

fn calls(calls: &[Call]) -> Reply {
    fake::anthropic_turn(&[], calls, Tokens::default())
}

fn says(text: &str) -> Reply {
    fake::anthropic_turn(&[text], &[], Tokens::default())
}

fn bash(command: &str) -> Value {
    json!({"command": command})
}

fn question() -> Value {
    json!({"questions": [{"question": "Which?", "header": "Q", "multiSelect": false,
        "options": [{"label": "A", "description": "a"}, {"label": "B", "description": "b"}]}]})
}

/// A moment after a card that came up now has given up.
fn later() -> Instant {
    Instant::now() + ANSWER_WITHIN
}

#[test]
fn a_permission_is_declined_and_the_same_call_does_not_ask_again_that_turn() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![
        calls(&[Call("b1", "Bash", bash("echo one > one.txt"))]),
        calls(&[Call("b2", "Bash", json!({"command": "echo one > one.txt", "outside_sandbox": true}))]),
        says("Skipped it."),
        calls(&[Call("b3", "Bash", bash("echo one > one.txt"))]),
        says("Done."),
    ]);
    let (s, wake) = open(&model, dir.path());
    s.send("go");
    asked(&s, &wake, 1);
    let Some(AnswerBy::At(at)) = s.answer_by("b1") else { panic!("{:?}", s.answer_by("b1")) };
    assert_eq!(s.expire_asks(at - Duration::from_millis(1)), 0, "not before its time");
    assert_eq!(s.expire_asks(at), 1);
    let events = until(&s, &wake, idle);
    let (text, failed) = result(&events, "b1");
    assert!(failed && was_unanswered(text) == Some(false), "{text}");
    for words in ["Nobody answered", "did not refuse", "needs no permission", "in another form", "what was skipped"] {
        assert!(text.contains(words), "{words}: {text}");
    }
    assert!(!text.contains("The user declined"));
    assert!(!events.iter().any(|e| matches!(e, Event::Ask { .. })), "it asked again: {events:?}");
    assert!(was_unanswered(result(&events, "b2").0).is_some());
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    // The user's next message is a new turn: it may ask.
    s.send("try again");
    asked(&s, &wake, 1);
    s.answer("b3", Answer::Once);
    let events = until(&s, &wake, idle);
    assert!(!result(&events, "b3").1);
    assert!(dir.path().join("one.txt").exists());
}

#[test]
fn a_question_is_left_to_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![calls(&[Call("q1", "AskUserQuestion", question())]), says("A, then.")]);
    let (s, wake) = open(&model, dir.path());
    s.send("go");
    asked(&s, &wake, 1);
    assert_eq!(s.expire_asks(later()), 1);
    let events = until(&s, &wake, idle);
    let (text, _) = result(&events, "q1");
    assert_eq!(was_unanswered(text), Some(true));
    for words in ["Choose the best option yourself", "say which", "not the user's approval", "irreversible"] {
        assert!(text.contains(words), "{words}: {text}");
    }
    let sent = model.model_requests()[1].json()["messages"].to_string();
    assert!(sent.contains("Choose the best option yourself"));
}

/// Two cards of one reply: one is answered, the other gives up; the user's own answer stands, also
/// when it comes in the very moment its card gives up.
#[test]
fn each_card_has_its_own_end() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![
        calls(&[
            Call("b1", "Bash", bash("echo one > one.txt")),
            Call("b2", "Bash", bash("echo two > two.txt")),
            Call("w1", "Write", json!({"file_path": "three.txt", "content": "3"})),
        ]),
        says("Done."),
    ]);
    let (s, wake) = open(&model, dir.path());
    s.send("go");
    asked(&s, &wake, 3);
    s.answer("b1", Answer::Once);
    s.answer("w1", Answer::RejectWith("not that one".into()));
    assert_eq!(s.answer_by("b1"), None);
    assert_eq!(s.expire_asks(later()), 1, "only the one that still waits");
    assert_eq!(s.expire_asks(later()), 0);
    s.answer("b2", Answer::Once);
    let events = until(&s, &wake, idle);
    assert!(!result(&events, "b1").1);
    assert_eq!(was_unanswered(result(&events, "b2").0), Some(false));
    assert!(dir.path().join("one.txt").exists() && !dir.path().join("two.txt").exists());
    assert!(!dir.path().join("three.txt").exists());
    assert_eq!(model.model_requests().len(), 2, "one reply to all three");
}

#[test]
fn a_user_at_the_cards_starts_their_time_again() {
    let dir = tempfile::tempdir().unwrap();
    let model =
        FakeModel::start(vec![calls(&[Call("b1", "Bash", bash("echo one")), Call("b2", "Bash", bash("echo two"))])]);
    let (s, wake) = open(&model, dir.path());
    s.send("go");
    asked(&s, &wake, 2);
    let typed = Instant::now() + Duration::from_secs(290);
    s.asks_shown(typed);
    assert_ne!(s.answer_by("b1"), Some(AnswerBy::At(typed + ANSWER_WITHIN)), "being shown again is no answer");
    s.keep_asks(typed);
    assert_eq!(s.expire_asks(later()), 0);
    for call in ["b1", "b2"] {
        assert_eq!(s.answer_by(call), Some(AnswerBy::At(typed + ANSWER_WITHIN)));
    }
    s.stop();
}

/// The conversation comes back with its card in a tab nobody has looked at: no time runs, so no
/// request is paid for, until it is shown.
#[test]
fn a_card_that_came_back_waits_to_be_shown() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![calls(&[Call("b1", "Bash", bash("echo one"))]), says("Skipped it.")]);
    let (s, wake) = open(&model, dir.path());
    s.send("go");
    asked(&s, &wake, 1);
    s.close();
    drop(s);
    let (s, wake) = open(&model, dir.path());
    asked(&s, &wake, 1);
    assert_eq!(s.answer_by("b1"), Some(AnswerBy::OnceShown));
    assert_eq!(s.expire_asks(later() + ANSWER_WITHIN), 0);
    assert_eq!(model.model_requests().len(), 1);
    let shown = Instant::now();
    s.asks_shown(shown);
    assert_eq!(s.answer_by("b1"), Some(AnswerBy::At(shown + ANSWER_WITHIN)));
    assert_eq!(s.expire_asks(shown + ANSWER_WITHIN), 1);
    let events = until(&s, &wake, idle);
    assert!(was_unanswered(result(&events, "b1").0).is_some());
}

#[test]
fn a_stopped_or_closed_session_and_one_without_a_limit_expire_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let ask = || calls(&[Call("b1", "Bash", bash("echo one"))]);
    let model = FakeModel::start(vec![ask(), ask()]);
    let (s, wake) = open(&model, dir.path());
    s.send("go");
    asked(&s, &wake, 1);
    s.stop();
    until(&s, &wake, idle);
    assert_eq!((s.answer_by("b1"), s.expire_asks(later())), (None, 0));
    s.send("go");
    asked(&s, &wake, 1);
    s.close();
    assert_eq!(s.expire_asks(later()), 0);
    assert_eq!(model.model_requests().len(), 2);

    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![ask()]);
    let (s, wake) = open_with(&model, dir.path(), |c| c.answer_within = None);
    s.send("go");
    asked(&s, &wake, 1);
    s.asks_shown(Instant::now());
    s.keep_asks(Instant::now());
    assert_eq!((s.answer_by("b1"), s.expire_asks(later())), (None, 0));
    s.stop();
}

/// A subagent's card: it goes, the subagent works on, and the parent gets its answer.
#[test]
fn a_subagents_card_gives_up_and_the_parent_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![
        calls(&[Call("t1", "Task", json!({"description": "Do", "prompt": "Do it"}))]),
        calls(&[Call("c1", "Bash", bash("echo child"))]),
        says("Child skipped it."),
        says("Done."),
    ]);
    let (s, wake) = open(&model, dir.path());
    s.send("go");
    until(&s, &wake, |_| s.children().iter().any(|c| c.state == ChildState::Asking));
    let child = s.child(&s.children()[0].id).unwrap();
    assert!(matches!(child.answer_by("c1"), Some(AnswerBy::At(_))));
    assert_eq!(child.expire_asks(later()), 1);
    let events = until(&s, &wake, idle);
    assert!(result(&events, "t1").0.contains("Child skipped it."));
    let info = &s.children()[0];
    assert!(info.asks.is_empty() && info.state == ChildState::Done, "{info:?}");
}

/// The timer itself, with a short time.
#[test]
fn the_timer_settles_a_card_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![calls(&[Call("b1", "Bash", bash("echo one"))]), says("Skipped it.")]);
    let (s, wake) = open_with(&model, dir.path(), |c| c.answer_within = Some(Duration::from_millis(100)));
    s.send("go");
    let events = until(&s, &wake, idle);
    assert!(was_unanswered(result(&events, "b1").0).is_some());
}

/// While a subagent's card is up, the parent keeps what ended in the background for later. With the
/// last card gone it hears at once, not only when the subagent ends.
#[test]
fn a_childs_last_card_going_lets_the_parent_hear_its_news() {
    for expire in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (release, gate) = mpsc::channel();
        let gate = std::sync::Mutex::new(Some(gate));
        let model = FakeModel::start_dynamic(move |request| {
            let body = request.json();
            let text = body["messages"].to_string();
            if body["system"].to_string().contains("You are a subagent") {
                return match text.contains("tool_result") {
                    false => calls(&[Call("c1", "Read", json!({"file_path": ".env"}))]),
                    true => fake::Reply::Gate(gate.lock().unwrap().take().unwrap(), Box::new(says("Child done."))),
                };
            }
            if text.contains("news-of-it") && text.contains("Waiting.") {
                return says("Heard.");
            }
            if text.contains("tool_result") {
                return says("Waiting.");
            }
            let slow = if cfg!(windows) { "Start-Sleep 1; 'news-' + 'of-it'" } else { "sleep 1; echo news-''of-it" };
            calls(&[
                Call("t1", "Task", json!({"description": "Do", "prompt": "Do it", "run_in_background": true})),
                Call("b1", "Bash", json!({"command": slow, "run_in_background": true})),
            ])
        });
        let (s, wake) = open_with(&model, dir.path(), |c| {
            c.wake = true;
            c.rules.write().unwrap().open = true;
        });
        s.send("go");
        until(&s, &wake, idle);
        until(&s, &wake, |_| s.shells().iter().any(|x| !x.is_call && x.ended.is_some()));
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!s.drain().iter().any(|e| matches!(e, Event::Woke)), "the card holds it");
        let id = s.children()[0].id.clone();
        if expire {
            assert_eq!(s.child(&id).unwrap().expire_asks(later()), 1);
        } else {
            assert!(s.answer_child_card(&id, "c1", None, Answer::Reject, || {}));
        }
        until(&s, &wake, |e| e.iter().any(|e| matches!(e, Event::Text { text, .. } if text.contains("Heard"))));
        assert_eq!(s.children()[0].state, ChildState::Running, "it is still at work");
        release.send(()).unwrap();
        until(&s, &wake, |_| s.children()[0].state == ChildState::Done);
        s.close();
    }
}
