//! The ! prefix belongs to the composer. A generated prompt never asks to execute a command.
use std::sync::Arc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, FakeModel, Tokens};
use claude_switch_agent::{Answer, Config, End, Event, Format, Secret, Session};

fn open(model: &FakeModel, dir: &std::path::Path) -> Session {
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::new("test-command-key"), "sonnet");
    config.cwd = dir.to_owned();
    config.claude_home = None;
    Session::open_file("commands", config, &dir.join("commands.jsonl"), Arc::new(|| {})).unwrap()
}

fn until(session: &Session, test: impl Fn(&Event) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    loop {
        events.extend(session.drain());
        if events.iter().any(&test) {
            return events;
        }
        assert!(Instant::now() < deadline, "missing session event: {events:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn box_command_waits_for_permission_and_preserves_the_result_without_inference() {
    for allow in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let model = FakeModel::start(Vec::new());
        let session = open(&model, dir.path());
        let script = "!echo ran > proof".to_owned();
        assert!(session.try_box_command("m1".into(), script.clone()).unwrap());
        let ask = until(&session, |e| matches!(e, Event::Ask { .. }));
        let call = ask
            .iter()
            .find_map(|e| match e {
                Event::Ask { id, name, input } if name == "Bash" && input["command"] == script[1..] => Some(id),
                _ => None,
            })
            .unwrap();
        assert!(!dir.path().join("proof").exists());
        assert!(session.try_box_command("m2".into(), script.clone()).is_err());
        session.answer(call, if allow { Answer::Once } else { Answer::Reject });
        let events = until(&session, |e| matches!(e, Event::Idle(_)));
        assert!(events.contains(&Event::Idle(End::Done)), "{events:?}");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::ToolResult { id, is_error, .. } if id == call && *is_error != allow))
        );
        assert_eq!(dir.path().join("proof").exists(), allow);
        assert!(!session.try_box_command("m1".into(), script.clone()).unwrap());
        assert!(session.admitted_calls().is_empty());
        drop(session);
        let reopened = open(&model, dir.path());
        assert!(!reopened.try_box_command("m1".into(), script).unwrap());
        assert!(model.model_requests().is_empty());
    }
}

#[test]
fn box_commands_do_not_run_redacted_text_or_turn_generated_messages_into_commands() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(vec![fake::anthropic_turn(&["OK"], &[], Tokens::default())]);
    let session = open(&model, dir.path());
    assert!(session.try_box_command("m0".into(), "!  ".into()).is_err());
    assert!(session.try_box_command("m1".into(), "!echo test-command-key > proof".into()).unwrap());
    let events = until(&session, |e| matches!(e, Event::Idle(_)));
    assert!(events.iter().any(|e| matches!(e, Event::Idle(End::Failed { .. }))));
    assert!(!format!("{events:?}").contains("test-command-key"));
    assert!(!dir.path().join("proof").exists());
    session.send_handover("!echo ran > proof".into());
    let events = until(&session, |e| matches!(e, Event::Idle(_)));
    assert!(events.contains(&Event::Idle(End::Done)));
    assert_eq!(model.model_requests().len(), 1);
    assert!(!dir.path().join("proof").exists());
}

#[test]
fn box_command_masks_a_key_first_loaded_by_the_submission_worker() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(Vec::new());
    let mut config = Config::new(Format::Anthropic, &model.url, Secret::default(), "sonnet");
    config.cwd = dir.path().to_owned();
    config.claude_home = None;
    let key = "runtime-command-key";
    let file = dir.path().join("commands.jsonl");
    let session = Session::open_tab(
        "commands".into(),
        config,
        Some(&file),
        Arc::new(|| {}),
        Some(Arc::new(move || Ok(Secret::new(key)))),
    )
    .unwrap();
    assert_eq!(session.mask_text(key), key);
    assert!(session.try_box_command("m1".into(), format!("!echo {key} > proof")).unwrap());
    let events = until(&session, |e| matches!(e, Event::Idle(_)));
    assert!(events.iter().any(|e| matches!(e, Event::Unsent(lost)
        if lost.len() == 1 && lost[0].id == "m1" && lost[0].text == "!echo [key removed] > proof")));
    assert!(!format!("{events:?}").contains(key));
    assert!(!std::fs::read_to_string(file).unwrap().contains(key));
    assert!(!dir.path().join("proof").exists());
    assert!(model.model_requests().is_empty());
}

#[test]
fn a_strict_reasoning_provider_accepts_a_normal_prompt_after_a_box_command() {
    strict_replay(PriorTurn::Empty);
}

#[test]
fn strict_replay_after_a_summary_without_retained_messages_and_a_box_command() {
    strict_replay(PriorTurn::SummaryOnly);
}

#[test]
fn strict_replay_after_compaction_and_a_box_command() {
    strict_replay(PriorTurn::Compacted);
}

#[test]
fn strict_replay_after_a_stopped_prompt_and_a_box_command() {
    strict_replay(PriorTurn::Stopped);
}

#[test]
fn strict_replay_after_compacting_a_stopped_prompt_and_running_a_box_command() {
    strict_replay(PriorTurn::StoppedThenCompacted);
}

enum PriorTurn {
    Empty,
    SummaryOnly,
    Compacted,
    Stopped,
    StoppedThenCompacted,
}

fn strict_replay(prior: PriorTurn) {
    use claude_switch_agent::providers::Choice;
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start_dynamic(|request| {
        for message in request.json()["messages"].as_array().unwrap() {
            if message["role"] == "assistant"
                && message["tool_calls"].is_array()
                && message["reasoning_content"].as_str().is_none_or(|text| text.trim().is_empty())
            {
                return fake::Reply::status(400, serde_json::json!({"error":{"message":"missing reasoning_content"}}));
            }
        }
        fake::openai_turn(&["OK"], &[], Some(Tokens::default()))
    });
    let mut config = Config::for_provider(
        Choice { id: "custom_deepseek".into(), values: Default::default() },
        Secret::new("test-command-key"),
        "deepseek-chat",
    );
    config.reroute = Some(model.url.clone());
    config.cwd = dir.path().to_owned();
    config.claude_home = None;
    let session =
        Session::open_file("commands", config.clone(), &dir.path().join("commands.jsonl"), Arc::new(|| {})).unwrap();
    match prior {
        PriorTurn::Empty => {}
        PriorTurn::SummaryOnly => {
            session.compact("A summary without earlier messages.", session.version()).unwrap();
        }
        PriorTurn::Compacted => {
            session.send("Summarize the notes.");
            let events = until(&session, |e| matches!(e, Event::Idle(_)));
            assert!(events.contains(&Event::Idle(End::Done)), "{events:?}");
            session.compact("The notes were summarized.", session.version()).unwrap();
        }
        PriorTurn::Stopped | PriorTurn::StoppedThenCompacted => {
            let (release, gate) = std::sync::mpsc::channel();
            model.push(fake::Reply::Gate(gate, Box::new(fake::openai_turn(&["too late"], &[], None))));
            session.send("A question left unanswered.");
            let deadline = Instant::now() + Duration::from_secs(20);
            while model.model_requests().is_empty() {
                assert!(Instant::now() < deadline, "the unanswered prompt never reached the provider");
                std::thread::sleep(Duration::from_millis(10));
            }
            session.stop();
            let events = until(&session, |e| matches!(e, Event::Idle(_)));
            assert!(events.contains(&Event::Idle(End::Stopped)), "{events:?}");
            drop(release);
            if matches!(prior, PriorTurn::StoppedThenCompacted) {
                session.compact("The last question is still open.", session.version()).unwrap();
            }
        }
    }
    model.clear_requests();
    assert!(session.try_box_command("m1".into(), "!echo local-proof".into()).unwrap());
    let ask = until(&session, |e| matches!(e, Event::Ask { .. }));
    let id = ask.iter().find_map(|e| if let Event::Ask { id, .. } = e { Some(id) } else { None }).unwrap();
    session.answer(id, Answer::Once);
    let events = until(&session, |e| matches!(e, Event::Idle(_)));
    assert!(events.contains(&Event::Idle(End::Done)), "{events:?}");
    assert!(model.model_requests().is_empty());
    session.send("What did the command print?");
    let live = until(&session, |e| matches!(e, Event::Idle(_)));
    let request = model.model_requests()[0].json();
    assert!(
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool" && m["content"].to_string().contains("local-proof"))
    );
    drop(session);
    let reopened = Session::open_file("commands", config, &dir.path().join("commands.jsonl"), Arc::new(|| {})).unwrap();
    reopened.send("What was the command?");
    let restored = until(&reopened, |e| matches!(e, Event::Idle(_)));
    assert!(
        live.contains(&Event::Idle(End::Done)) && restored.contains(&Event::Idle(End::Done)),
        "live: {live:?}, reopened: {restored:?}"
    );
    assert_eq!(model.model_requests().len(), 2);
    for r in model.model_requests() {
        assert!(r.json()["messages"].as_array().unwrap().iter().any(|m| m["tool_calls"].is_array()
            && m["reasoning_content"] == "The user requested this shell command directly."));
    }
}

#[test]
fn a_new_box_command_asks_again_after_an_unanswered_card() {
    let dir = tempfile::tempdir().unwrap();
    let model = FakeModel::start(Vec::new());
    let session = open(&model, dir.path());
    for (id, answer) in [("first", Answer::Unanswered), ("retry", Answer::Once)] {
        assert!(session.try_box_command(id.into(), "!echo ran > proof".into()).unwrap());
        let events = until(&session, |e| matches!(e, Event::Ask { .. } | Event::Idle(_)));
        let call = events.iter().find_map(|event| match event {
            Event::Ask { id, name, .. } if name == "Bash" => Some(id),
            _ => None,
        });
        assert!(!dir.path().join("proof").exists());
        session.answer(call.unwrap_or_else(|| panic!("missing {id} permission card: {events:?}")), answer);
        until(&session, |e| matches!(e, Event::Idle(_)));
    }
    assert!(dir.path().join("proof").exists());
}
