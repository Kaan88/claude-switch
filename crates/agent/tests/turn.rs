//! N1: one turn of text against the scripted gateway, in both wire formats.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, FakeModel, Reply, Tokens};
use claude_switch_agent::{Config, End, Event, Failure, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;

const KEY: &str = "sk-test-key-0123456789";

fn config(format: Format, url: &str) -> Config {
    let mut c = Config::new(format, format!("{url}/v1"), Secret::new(KEY), "sonnet[1m]");
    c.system_prompt = "You are a test.".into();
    c.claude_home = None;
    c
}

fn open(format: Format, model: &FakeModel) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("s1", config(format, &model.url), Conversation::empty(), wake).unwrap(), rx)
}

/// Collects events until the turn is idle.
fn until_idle(session: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut all = Vec::new();
    loop {
        all.extend(session.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) {
            return all;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no Idle in time: {all:?}");
        let _ = wake.recv_timeout(left.min(Duration::from_millis(200)));
    }
}

fn text(events: &[Event]) -> String {
    events.iter().filter_map(|e| if let Event::Text { text, .. } = e { Some(text.as_str()) } else { None }).collect()
}

fn end(events: &[Event]) -> End {
    events.iter().find_map(|e| if let Event::Idle(end) = e { Some(end.clone()) } else { None }).unwrap()
}

#[test]
fn an_anthropic_turn_streams_text_and_reports_cache_use() {
    let answer = "The quick brown fox jumps over the lazy dog, twice. Ü and 日本 too.";
    let p = fake::pieces(answer, 30);
    let pieces: Vec<&str> = p.iter().map(String::as_str).collect();
    let model = FakeModel::start(vec![fake::anthropic_turn(
        &pieces,
        &[],
        Tokens { input: 1200, output: 40, cache_read: 1000, cache_write: 150 },
    )]);
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("hello");
    let events = until_idle(&session, &wake);
    assert_eq!(text(&events), answer);
    assert_eq!(end(&events), End::Done);
    let usage = events.iter().find_map(|e| if let Event::Usage(u) = e { Some(*u) } else { None }).expect("usage");
    assert_eq!(usage.output, 40);
    assert_eq!(usage.cache_read, Some(1000));
    assert_eq!(usage.cache_write, Some(150));
    assert_eq!((usage.input, usage.uncached(), usage.context(0)), (2350, 1200, 2390), "cached tokens count once");

    let reqs = model.model_requests();
    assert_eq!(reqs.len(), 1);
    let r = &reqs[0];
    assert_eq!(r.path, "/v1/messages");
    assert_eq!(r.header("x-api-key"), Some(KEY));
    assert!(r.header("anthropic-version").is_some());
    let body = r.json();
    assert_eq!(body["model"], "sonnet[1m]");
    assert_eq!(body["stream"], true);
    assert!(body.get("output_config").is_none(), "Default names no effort: {body}");
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert_eq!(body["max_tokens"], 64_000 / 3);
    let system = body["system"].to_string();
    assert!(system.contains("You are a test."), "{system}");

    // The answer is stored as one assistant message.
    let conv = session.conversation();
    let shown = conv.messages().iter().filter(|m| m.is_user_visible()).count();
    assert_eq!(shown, 2, "{:?}", conv.messages());
}

#[test]
fn an_openai_turn_goes_to_chat_completions_with_an_effort() {
    let model = FakeModel::start(vec![fake::openai_turn(
        &["Hello ", "there."],
        &[],
        Some(Tokens { input: 500, output: 3, ..Tokens::default() }),
    )]);
    let (tx, wake) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut c = config(Format::OpenAi, &model.url);
    c.model = "gpt-6.2-sol".into();
    c.effort = Some(claude_switch_agent::Effort::High);
    let session = Session::open(
        "s2",
        c,
        Conversation::empty(),
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    )
    .unwrap();
    session.send("hi");
    let events = until_idle(&session, &wake);
    assert_eq!(text(&events), "Hello there.");
    assert_eq!(end(&events), End::Done);
    assert!(events.iter().any(|e| matches!(e, Event::Usage(u) if u.input == 500 && u.output == 3)), "{events:?}");
    let r = &model.model_requests()[0];
    assert_eq!(r.path, "/v1/chat/completions");
    assert_eq!(r.header("authorization"), Some(format!("Bearer {KEY}").as_str()));
    let body = r.json();
    assert_eq!(body["reasoning_effort"], "high", "{body}");
    if let Some(m) = body.get("max_tokens").or(body.get("max_completion_tokens")) {
        assert!(m.as_i64().unwrap() >= 32000, "{body}");
    }
}

#[test]
fn default_effort_names_none_whatever_claude_settings_say() {
    let tmp = tempfile::tempdir().unwrap();
    let claude_dir = tmp.path().join(".claude");
    std::fs::create_dir_all(&claude_dir).unwrap();
    std::fs::write(claude_dir.join("settings.json"), r#"{"effortLevel":"medium"}"#).unwrap();

    // Claude on Default: effortLevel has no say, the provider applies its own.
    let model = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
    let (tx, wake) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut c = config(Format::Anthropic, &model.url);
    c.claude_home = Some(tmp.path().to_path_buf());
    assert_eq!(c.effort, None);
    let session = Session::open(
        "s-claude-default",
        c,
        Conversation::empty(),
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    )
    .unwrap();
    session.send("hi");
    let _ = until_idle(&session, &wake);
    let body = model.model_requests()[0].json();
    assert!(body.get("output_config").is_none(), "{body}");
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert_eq!(session.default_effort(), None);

    // With the endpoint's advertised default: shown, still not sent. An explicit choice is sent.
    for (explicit, sent) in [(None, None), (Some(claude_switch_agent::Effort::Low), Some("low"))] {
        let model = FakeModel::start(vec![fake::anthropic_turn(&["ok"], &[], Tokens::default())]);
        let (tx, wake) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let mut c = config(Format::Anthropic, &model.url);
        c.claude_home = Some(tmp.path().to_path_buf());
        c.default_efforts.insert(c.model.clone(), claude_switch_agent::Effort::High);
        c.effort = explicit;
        let session = Session::open(
            "s-claude-advertised",
            c,
            Conversation::empty(),
            Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            }),
        )
        .unwrap();
        assert_eq!(session.default_effort(), Some(claude_switch_agent::Effort::High));
        session.send("hi");
        let _ = until_idle(&session, &wake);
        assert_eq!(model.model_requests()[0].json()["output_config"]["effort"].as_str(), sent);
    }

    // OpenAI on Default does not force reasoning_effort: high.
    let model = FakeModel::start(vec![fake::openai_turn(&["ok"], &[], None)]);
    let (tx, wake) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut c = config(Format::OpenAi, &model.url);
    c.model = "gpt-6.2-sol".into();
    c.claude_home = Some(tmp.path().to_path_buf());
    assert_eq!(c.effort, None);
    let session = Session::open(
        "s-openai-default",
        c,
        Conversation::empty(),
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    )
    .unwrap();
    session.send("hi");
    let _ = until_idle(&session, &wake);
    assert!(
        model.model_requests()[0].json().get("reasoning_effort").is_none(),
        "OpenAI default must not force reasoning_effort: {}",
        model.model_requests()[0].json()
    );
}

#[test]
fn an_endpoint_without_usage_still_ends_the_turn() {
    let model = FakeModel::start(vec![fake::openai_turn(&["ok"], &[], None)]);
    let (session, wake) = open(Format::OpenAi, &model);
    session.send("hi");
    let events = until_idle(&session, &wake);
    assert_eq!(end(&events), End::Done);
    assert!(!events.iter().any(|e| matches!(e, Event::Usage(_))), "{events:?}");
}

#[test]
fn a_refused_key_ends_the_turn_without_showing_the_key() {
    let model = FakeModel::start(vec![fake::error(true, 401, "authentication_error", "invalid x-api-key")]);
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("hi");
    let events = until_idle(&session, &wake);
    match end(&events) {
        End::Failed { kind, message } => {
            assert_eq!(kind, Failure::Auth, "{message}");
            assert!(!message.contains(KEY));
        }
        other => panic!("{other:?}"),
    }
    assert!(!format!("{events:?}").contains(KEY));
}

#[test]
fn a_conversation_too_long_is_told_apart() {
    let model = FakeModel::start(vec![fake::error(
        true,
        400,
        "invalid_request_error",
        "prompt is too long: the conversation is longer than the model's context window",
    )]);
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("hi");
    let events = until_idle(&session, &wake);
    assert!(matches!(end(&events), End::Failed { kind: Failure::ContextFull, .. }), "{events:?}");
    assert_eq!(model.model_requests().len(), 1, "a too-long conversation is not retried");
}

/// The gateway finds out only after the answer's stream has begun.
#[test]
fn a_conversation_too_long_is_told_apart_in_a_stream_too() {
    let message = "prompt is too long: the conversation is longer than the model's context window";
    let error =
        |code: Option<&str>| serde_json::json!({"type": "invalid_request_error", "message": message, "code": code});
    for (format, event) in [
        (
            Format::Anthropic,
            format!("event: error\ndata: {}\n\n", serde_json::json!({"type": "error", "error": error(None)})),
        ),
        (Format::OpenAi, format!("data: {}\n\n", serde_json::json!({"error": error(Some("context_length_exceeded"))}))),
    ] {
        let model = FakeModel::start(vec![Reply::Sse(vec![(std::time::Duration::ZERO, event)])]);
        let (session, wake) = open(format, &model);
        session.send("hi");
        let events = until_idle(&session, &wake);
        assert!(matches!(end(&events), End::Failed { kind: Failure::ContextFull, .. }), "{format:?}: {events:?}");
        assert_eq!(model.model_requests().len(), 1);
    }
}

#[test]
fn a_cut_stream_fails_the_turn_and_keeps_the_history_well_formed() {
    let Reply::Sse(mut chunks) = fake::anthropic_turn(&["partial answer ", "more"], &[], Tokens::default()) else {
        unreachable!()
    };
    chunks.truncate(4);
    let model = FakeModel::start(vec![Reply::SseCut(chunks)]);
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("hi");
    let events = until_idle(&session, &wake);
    assert!(matches!(end(&events), End::Failed { .. }), "{events:?}");
    assert!(!format!("{events:?}").contains(KEY));
}

#[test]
fn stop_in_mid_stream_ends_the_turn_as_stopped() {
    let Reply::Sse(mut chunks) = fake::anthropic_turn(&["first ", "second ", "third"], &[], Tokens::default()) else {
        unreachable!()
    };
    for c in chunks.iter_mut().skip(3) {
        c.0 = Duration::from_millis(300);
    }
    let model = FakeModel::start(vec![Reply::Sse(chunks)]);
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("hi");
    // Wait for the first piece, then stop.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    while !seen.iter().any(|e| matches!(e, Event::Text { .. })) {
        assert!(Instant::now() < deadline, "no text");
        let _ = wake.recv_timeout(Duration::from_millis(100));
        seen.extend(session.drain());
    }
    session.stop();
    seen.extend(until_idle(&session, &wake));
    assert_eq!(end(&seen), End::Stopped);
    // The session takes the next message.
    let deadline = Instant::now() + Duration::from_secs(30);
    while session.is_running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    model.push(fake::anthropic_turn(&["again"], &[], Tokens::default()));
    session.send("go on");
    let events = until_idle(&session, &wake);
    assert_eq!(text(&events), "again");
    let body = model.model_requests().last().unwrap().json();
    let roles: Vec<&str> = body["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles.first(), Some(&"user"));
    assert_eq!(roles.last(), Some(&"user"), "{body}");
}

#[test]
fn a_message_sent_while_a_turn_runs_goes_after_it() {
    let (gate_tx, gate_rx) = mpsc::channel();
    let model = FakeModel::start(vec![
        Reply::Gate(gate_rx, Box::new(fake::anthropic_turn(&["one"], &[], Tokens::default()))),
        fake::anthropic_turn(&["two"], &[], Tokens::default()),
    ]);
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("first");
    session.send("second");
    gate_tx.send(()).unwrap();
    let mut events = until_idle(&session, &wake);
    if events.iter().filter(|e| matches!(e, Event::Idle(_))).count() < 2 {
        events.retain(|e| !matches!(e, Event::Idle(_)));
        events.extend(until_idle(&session, &wake));
    }
    assert_eq!(text(&events), "onetwo");
    assert_eq!(model.model_requests().len(), 2);
}

#[test]
fn a_busy_gateway_is_asked_again_after_its_retry_after() {
    let busy = || {
        fake::Reply::status_with(
            429,
            &[("retry-after", "1"), ("x-should-retry", "true")],
            serde_json::json!({"type": "error", "error": {"type": "rate_limit_error", "message": "the gateway is busy"}}),
        )
    };
    let model = FakeModel::start(vec![busy(), fake::anthropic_turn(&["fine"], &[], Tokens::default())]);
    let (session, wake) = open(Format::Anthropic, &model);
    let started = Instant::now();
    session.send("hi");
    let events = until_idle(&session, &wake);
    assert_eq!(end(&events), End::Done, "{events:?}");
    assert_eq!(text(&events), "fine");
    assert_eq!(model.model_requests().len(), 2);
    assert!(started.elapsed() >= Duration::from_millis(900));
}

/// What the owner's gateway answers when a key has as many runs as it may have
/// (`Refusal::KeyBusy`), on both routes; it always says `retry-after: 1`.
fn too_many_runs(format: Format, after: &str) -> Reply {
    let message = "this key has as many runs as it may have; try again shortly";
    let body = match format {
        Format::Anthropic => {
            serde_json::json!({"type": "error", "error": {"type": "rate_limit_error", "message": message}})
        }
        _ => serde_json::json!({"error": {"message": message, "type": "requests", "param": null,
            "code": "rate_limit_exceeded"}}),
    };
    Reply::status_with(429, &[("x-should-retry", "true"), ("retry-after", after)], body)
}

#[test]
fn a_key_with_too_many_runs_is_waited_for_and_no_tool_runs_twice() {
    claude_switch_agent::retry::first_wait_ms(5);
    for format in [Format::Anthropic, Format::OpenAi] {
        let call = [fake::Call("r1", "Read", serde_json::json!({"file_path": "Cargo.toml"}))];
        let mut script = vec![match format {
            Format::Anthropic => fake::anthropic_turn(&[], &call, Tokens::default()),
            _ => fake::openai_turn(&[], &call, None),
        }];
        script.extend((0..8).map(|_| too_many_runs(format, "0")));
        script.push(match format {
            Format::Anthropic => fake::anthropic_turn(&["fine"], &[], Tokens::default()),
            _ => fake::openai_turn(&["fine"], &[], None),
        });
        let model = FakeModel::start(script);
        let (session, wake) = open(format, &model);
        session.send("hi");
        let events = until_idle(&session, &wake);
        assert_eq!(end(&events), End::Done, "{events:?}");
        assert_eq!(text(&events), "fine");
        assert_eq!(events.iter().filter(|e| matches!(e, Event::ToolResult { .. })).count(), 1, "{events:?}");
        let asked = model.model_requests();
        assert_eq!(asked.len(), 10);
        assert!(asked[2..].iter().all(|r| r.body == asked[1].body), "the same model call, nothing else");
        let waits: Vec<_> =
            events.iter().filter_map(|e| if let Event::Busy(w) = e { Some(*w) } else { None }).collect();
        assert_eq!(waits.iter().filter(|w| w.is_some()).count(), 8, "{waits:?}");
        assert_eq!(waits.last(), Some(&None), "told that the wait is over: {waits:?}");
    }
}

#[test]
fn a_gateway_that_stays_busy_is_not_an_account_out_of_usage() {
    claude_switch_agent::retry::first_wait_ms(5);
    let model = FakeModel::start_dynamic(|_| too_many_runs(Format::Anthropic, "0"));
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("hi");
    let events = until_idle(&session, &wake);
    let End::Failed { kind, message } = end(&events) else { panic!("{events:?}") };
    assert_eq!(kind, Failure::Other, "{message}");
    assert!(message.starts_with("The gateway stayed busy.") && message.contains("not out of usage"), "{message}");
    assert!(message.contains("as many runs as it may have"), "what the gateway said is kept: {message}");
    assert_eq!(session.last_usage_stop(), None);
}

#[test]
fn stop_ends_the_wait_for_a_busy_gateway_at_once() {
    let model = FakeModel::start_dynamic(|_| too_many_runs(Format::Anthropic, "30"));
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("hi");
    let deadline = Instant::now() + Duration::from_secs(20);
    let wait = loop {
        if let Some(wait) = session.drain().into_iter().find_map(|e| if let Event::Busy(w) = e { w } else { None }) {
            break wait;
        }
        assert!(Instant::now() < deadline, "no wait was told");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    };
    assert_eq!(wait, Duration::from_secs(30), "the gateway's own Retry-After");
    let stopped = Instant::now();
    session.stop();
    assert_eq!(end(&until_idle(&session, &wake)), End::Stopped);
    assert!(stopped.elapsed() < Duration::from_secs(5), "{:?}", stopped.elapsed());
    assert_eq!(model.model_requests().len(), 1);
}

/// The same status, type and code as a busy key; only `Retry-After` is missing
/// (the gateway's `whole_error` takes it off).
#[test]
fn a_gateway_login_at_its_limit_is_still_out_of_usage() {
    let limit = || {
        Reply::status_with(
            429,
            &[("x-should-retry", "false")],
            serde_json::json!({"error": {"message": "the gateway's Codex login has reached its usage limit",
                "type": "requests", "param": null, "code": "rate_limit_exceeded"}}),
        )
    };
    let model = FakeModel::start((0..4).map(|_| limit()).collect());
    let (session, wake) = open(Format::OpenAi, &model);
    session.send("hi");
    let events = until_idle(&session, &wake);
    assert!(matches!(end(&events), End::Failed { kind: Failure::Exhausted, .. }), "{events:?}");
    assert!(session.last_usage_stop().is_some());
    assert!(!events.iter().any(|e| matches!(e, Event::Busy(_))), "{events:?}");
}

#[test]
fn a_login_out_of_usage_ends_the_turn_as_exhausted() {
    let limit = || {
        fake::Reply::status_with(
            429,
            &[("retry-after", "0"), ("x-should-retry", "false")],
            serde_json::json!({"type": "error", "error": {"type": "rate_limit_error",
                "message": "the rate or usage limit of the gateway's Claude login is reached; try again later"}}),
        )
    };
    let model = FakeModel::start(vec![limit(), limit(), limit(), limit(), limit()]);
    let (session, wake) = open(Format::Anthropic, &model);
    session.send("hi");
    let events = until_idle(&session, &wake);
    assert!(matches!(end(&events), End::Failed { kind: Failure::Exhausted, .. }), "{events:?}");
}

#[test]
fn a_server_error_fails_the_turn_after_the_retries() {
    let err = || fake::error(false, 500, "server_error", "the Claude CLI failed");
    let model = FakeModel::start(vec![err(), fake::openai_turn(&["recovered"], &[], None)]);
    let (session, wake) = open(Format::OpenAi, &model);
    session.send("hi");
    let events = until_idle(&session, &wake);
    assert_eq!(end(&events), End::Done, "{events:?}");
    assert_eq!(text(&events), "recovered");
}

/// Streams recorded from the owner's gateway (`examples/record.rs`), played back whole: each must
/// end its turn with text. None are in the repository until the owner records them.
#[test]
fn recorded_gateway_streams_end_their_turn_with_text() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    for (dir, format) in [("anthropic", Format::Anthropic), ("openai", Format::OpenAi)] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("sse") {
                continue;
            }
            let body = std::fs::read_to_string(&path).unwrap();
            let model = FakeModel::start(vec![Reply::Sse(vec![(Duration::ZERO, body)])]);
            let (session, wake) = open(format, &model);
            session.send("Hello");
            let events = until_idle(&session, &wake);
            assert_eq!(end(&events), End::Done, "{}: {events:?}", path.display());
            assert!(!text(&events).is_empty(), "{}: no text", path.display());
        }
    }
}

#[test]
fn a_session_is_no_longer_running_once_its_end_of_turn_is_out() {
    // Whoever wakes on Idle and finds nothing queued must see the session idle: a subagent's
    // driver waits for the next wake otherwise, and none comes.
    let model = FakeModel::start((0..30).map(|_| fake::anthropic_turn(&["ok"], &[], Tokens::default())).collect());
    let (session, wake) = open(Format::Anthropic, &model);
    for _ in 0..30 {
        session.send("go");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let events = session.drain();
            if events.iter().any(|e| matches!(e, Event::Idle(_))) {
                assert!(!session.is_running(), "running after its Idle");
                break;
            }
            assert!(Instant::now() < deadline, "no Idle");
            let _ = wake.recv_timeout(Duration::from_millis(1));
        }
    }
}
