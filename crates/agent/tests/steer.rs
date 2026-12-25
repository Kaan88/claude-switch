//! M2 P4: a message sent while a turn runs goes in after the step's tool results.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::shown::ShownKind;
use claude_switch_agent::{Config, End, Event, Format, Secret, Session, steer};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

fn open(model: &FakeModel, format: Format) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let config = Config::new(format, &model.url, Secret::new("k"), "sonnet");
    assert!(config.provider.is_none());
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

fn until_idle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) && !s.is_running() {
            all.extend(s.drain());
            return all;
        }
        assert!(Instant::now() < deadline, "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

fn todo() -> serde_json::Value {
    json!({"todos": [{"content": "Look", "status": "in_progress", "activeForm": "Looking"}]})
}

fn prompts(s: &Session) -> Vec<String> {
    s.shown()
        .into_iter()
        .filter_map(|x| match x.kind {
            ShownKind::Prompt(p) => Some(p),
            _ => None,
        })
        .collect()
}

#[test]
fn a_message_sent_during_a_step_goes_in_after_its_results() {
    for format in [Format::Anthropic, Format::OpenAi, Format::Responses] {
        let (gate_tx, gate_rx) = mpsc::channel();
        let call = [Call("c1", "TodoWrite", todo())];
        let first = match format {
            Format::Anthropic => fake::anthropic_turn(&[], &call, Tokens::default()),
            Format::OpenAi => fake::openai_turn(&[], &call, None),
            Format::Responses => fake::responses_turn(&[], &call, Tokens::default()),
        };
        let last = match format {
            Format::Anthropic => fake::anthropic_turn(&["Using tabs."], &[], Tokens::default()),
            Format::OpenAi => fake::openai_turn(&["Using tabs."], &[], None),
            Format::Responses => fake::responses_turn(&["Using tabs."], &[], Tokens::default()),
        };
        let model = FakeModel::start(vec![Reply::Gate(gate_rx, Box::new(first)), last]);
        let (s, wake) = open(&model, format);
        s.send("Tidy the file");
        s.send("use tabs");
        gate_tx.send(()).unwrap();
        let events = until_idle(&s, &wake);
        assert_eq!(events.iter().filter(|e| matches!(e, Event::Idle(_))).count(), 1, "one turn: {events:?}");
        assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{events:?}");
        let requests = model.model_requests();
        assert_eq!(requests.len(), 2, "{format:?}");
        let key = if format == Format::Responses { "input" } else { "messages" };
        let second = requests[1].json()[key].to_string();
        let wrapped = serde_json::to_string(&steer::wrap("use tabs")).unwrap();
        let wrapped = &wrapped[1..wrapped.len() - 1];
        assert!(second.contains(wrapped), "{format:?}: {second}");
        assert!(second.find("Look").unwrap() < second.find(wrapped).unwrap(), "after the results: {second}");
        assert_eq!(prompts(&s), vec!["Tidy the file", "use tabs"]);
    }
}

#[test]
fn a_message_taken_back_before_it_goes_in_is_not_sent() {
    let (gate_tx, gate_rx) = mpsc::channel();
    let model = FakeModel::start(vec![
        Reply::Gate(
            gate_rx,
            Box::new(fake::anthropic_turn(&[], &[Call("c1", "TodoWrite", todo())], Tokens::default())),
        ),
        fake::anthropic_turn(&["Done."], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, Format::Anthropic);
    s.send("Tidy the file");
    s.send("use tabs");
    assert!(s.take_back("use tabs"));
    assert!(!s.take_back("use tabs"), "only once");
    let sent = s.send("use spaces");
    let returned = s.send("use spaces");
    assert!(s.take_back_submission(&returned));
    gate_tx.send(()).unwrap();
    let events = until_idle(&s, &wake);
    assert!(events.contains(&Event::Taken(sent)));
    assert!(!events.contains(&Event::Taken(returned)));
    assert_eq!(model.model_requests().len(), 2);
    assert!(!model.model_requests()[1].json()["messages"].to_string().contains("use tabs"));
    assert_eq!(prompts(&s), vec!["Tidy the file", "use spaces"]);
}

#[test]
fn only_a_saved_steering_message_refreshes_the_budget() {
    for retract in [true, false] {
        let (tx, rx) = mpsc::channel();
        let call = fake::anthropic_turn(&[], &[Call("c", "TodoWrite", todo())], Tokens::default());
        let model = FakeModel::start(vec![
            Reply::Gate(rx, Box::new(call)),
            fake::anthropic_turn(&["ok"], &[], Tokens::default()),
        ]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
        config.max_turns = 1;
        let (wake, events) = mpsc::channel();
        let s = Session::open(
            "s",
            config,
            Conversation::empty(),
            Arc::new(move || {
                let _ = wake.send(());
            }),
        )
        .unwrap();
        s.send("start");
        let deadline = Instant::now() + Duration::from_secs(10);
        while model.model_requests().is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let id = s.send("change");
        if retract {
            assert!(s.take_back_submission(&id));
        }
        tx.send(()).unwrap();
        let seen = until_idle(&s, &events);
        assert_eq!(model.model_requests().len(), if retract { 1 } else { 2 });
        assert_eq!(seen.contains(&Event::Taken(id)), !retract);
        assert!(s.automatic().is_err());
    }
}

#[test]
fn a_message_sent_at_a_permission_card_stays_behind_an_earlier_message() {
    let (release, gate) = mpsc::channel();
    let ask = fake::anthropic_turn(&[], &[Call("c1", "Bash", json!({"command":"echo test"}))], Tokens::default());
    let done = || fake::anthropic_turn(&["done"], &[], Tokens::default());
    let model = FakeModel::start(vec![Reply::Gate(gate, Box::new(ask)), done(), done()]);
    let (s, wake) = open(&model, Format::Anthropic);
    s.send("first");
    s.send("second");
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !s.is_asking() {
        assert!(Instant::now() < deadline);
        let _ = wake.recv_timeout(Duration::from_millis(20));
    }
    s.drain();
    s.send("third");
    until_idle(&s, &wake);
    assert_eq!(prompts(&s), vec!["first", "second", "third"]);
}

#[test]
fn changing_the_subagent_limit_preserves_the_task_definition() {
    let model = FakeModel::start(vec![
        fake::anthropic_turn(&["one"], &[], Tokens::default()),
        fake::anthropic_turn(&["two"], &[], Tokens::default()),
    ]);
    let (s, wake) = open(&model, Format::Anthropic);
    for n in [2, 11] {
        assert_eq!(s.set_subagent_limit(n), n);
        s.send("go");
        until_idle(&s, &wake);
    }
    let tasks: Vec<_> = model
        .model_requests()
        .iter()
        .map(|r| r.json()["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Task").unwrap().clone())
        .collect();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0], tasks[1]);
}

#[test]
fn gateway_steering_does_not_attribute_parent_messages_to_the_user() {
    let (release, gate) = mpsc::channel();
    let say = |text| fake::anthropic_turn(&[text], &[], Tokens::default());
    let model = FakeModel::start(vec![
        fake::anthropic_turn(
            &[],
            &[Call("t", "Task", json!({"description":"Check","prompt":"work"}))],
            Tokens::default(),
        ),
        Reply::Gate(gate, Box::new(fake::anthropic_turn(&[], &[Call("c", "TodoWrite", todo())], Tokens::default()))),
    ]);
    let (s, wake) = open(&model, Format::Anthropic);
    s.send("go");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !s.can_move_foreground() || model.model_requests().len() < 2 {
        s.drain();
        assert!(Instant::now() < deadline);
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
    let id = s.children()[0].id.clone();
    model.push(fake::anthropic_turn(
        &[],
        &[Call("m", "SendMessage", json!({"id":id,"message":"check again"}))],
        Tokens::default(),
    ));
    model.push(say("waiting"));
    let queued = s.send("change course");
    assert!(s.move_foreground(&queued));
    until_idle(&s, &wake);
    model.push(say("child finished"));
    model.push(say("done"));
    release.send(()).unwrap();
    until_idle(&s, &wake);
    let messages = model.model_requests()[4].json()["messages"].to_string();
    assert!(messages.contains("not user approval") && messages.contains("check again"), "{messages}");
    assert!(!messages.contains("The user sent this"), "{messages}");
    assert!(messages.contains("This arrived while you were working"));
}
