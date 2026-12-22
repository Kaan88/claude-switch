//! How long a service has not answered (`Session::silence`): a model that streams its thinking or a
//! tool call's arguments answers all the while, in every format and in a subagent; one that only
//! keeps the connection open does not.

use std::sync::Arc;
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Config, Format, Secret, Session};
use oi_kit_provider_types::alive::answers;
use serde_json::json;

const PIECES: usize = 30;
const EVERY: Duration = Duration::from_millis(100);
/// Well over the time between two pieces and well under all of them together.
const LIMIT: Duration = Duration::from_millis(1500);

/// `reply` with `piece` sent over and over, slowly, after its event number `at`.
fn slowly(reply: Reply, at: usize, piece: &str) -> Reply {
    let Reply::Sse(mut events) = reply else { unreachable!() };
    events.splice(at + 1..at + 1, (0..PIECES).map(|_| (EVERY, piece.to_owned())));
    Reply::Sse(events)
}

fn data(value: serde_json::Value) -> String {
    format!("data: {value}\n\n")
}

fn read() -> [Call<'static>; 1] {
    [Call("r", "Read", json!({"file_path": "note.txt"}))]
}

/// Runs one turn whose first answer is `first`, and gives the longest silence seen.
fn longest(name: &str, format: Format, subagent: bool, first: fn() -> Reply) -> Duration {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "note").unwrap();
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        let child = body["system"].to_string().contains("You are a subagent");
        let done = body.to_string().contains(if subagent && !child { "Child done." } else { "    1" });
        match (done, subagent && !child) {
            (true, _) => match format {
                Format::Anthropic => fake::anthropic_turn(&["Child done."], &[], Tokens::default()),
                Format::OpenAi => fake::openai_turn(&["Done."], &[], None),
                Format::Responses => fake::responses_turn(&["Done."], &[], Tokens::default()),
            },
            (false, true) => {
                let task = json!({"description": "Do", "prompt": "Do it"});
                fake::anthropic_turn(&[], &[Call("t", "Task", task)], Tokens::default())
            }
            (false, false) => first(),
        }
    });
    let mut config = Config::new(format, &model.url, Secret::new("synthetic"), "sonnet");
    config.cwd = dir.path().to_path_buf();
    config.claude_home = None;
    let session = Session::open_file(name, config, &dir.path().join("s.jsonl"), Arc::new(|| ())).unwrap();
    session.send("go");
    let until = Instant::now() + Duration::from_secs(40);
    let mut most = Duration::ZERO;
    while session.is_running() {
        assert!(Instant::now() < until, "{name}: the turn did not end");
        let who = match (subagent, session.children().first()) {
            (true, Some(child)) => session.child(&child.id),
            (true, None) => None,
            (false, _) => None,
        };
        let since = if subagent { who.and_then(|s| s.silence().since()) } else { session.silence().since() };
        most = most.max(since.map_or(Duration::ZERO, |since| since.elapsed()));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(session.silence().since(), None, "{name}: no call is under way");
    let last = model.model_requests().last().unwrap().json().to_string();
    assert!(last.contains("note"), "{name}: the call ran: {last}");
    most
}

fn thinking() -> Reply {
    let turn = fake::anthropic_turn_with_thought(Some("Hm."), &[], &read(), Tokens::default());
    slowly(
        turn,
        2,
        &data(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "."}})),
    )
}

#[test]
fn slow_thinking_and_slow_arguments_are_answers_in_every_format() {
    let anthropic: fn() -> Reply = || {
        let piece = json!({"type": "content_block_delta", "index": 0,
                           "delta": {"type": "input_json_delta", "partial_json": " "}});
        slowly(fake::anthropic_turn(&[], &read(), Tokens::default()), 2, &data(piece))
    };
    let chat: fn() -> Reply = || {
        let piece = json!({"id": "chatcmpl-fake", "object": "chat.completion.chunk", "created": 1, "model": "fake",
                           "choices": [{"index": 0, "finish_reason": null,
                                        "delta": {"tool_calls": [{"index": 0, "function": {"arguments": " "}}]}}]});
        slowly(fake::openai_turn(&[], &read(), None), 1, &data(piece))
    };
    let responses: fn() -> Reply = || {
        let piece = json!({"type": "response.function_call_arguments.delta", "sequence_number": 2, "item_id": "fc_0",
                           "output_index": 1, "delta": " "});
        slowly(fake::responses_turn(&[], &read(), Tokens::default()), 0, &data(piece))
    };
    let cases = [
        ("thinking", Format::Anthropic, false, thinking as fn() -> Reply),
        ("thinking-child", Format::Anthropic, true, thinking),
        ("arguments", Format::Anthropic, false, anthropic),
        ("chat", Format::OpenAi, false, chat),
        ("responses", Format::Responses, false, responses),
    ];
    std::thread::scope(|scope| {
        for (name, format, subagent, first) in cases {
            scope.spawn(move || {
                let most = longest(name, format, subagent, first);
                assert!(most < LIMIT, "{name}: silent for {most:?} while it answered");
                assert!(most > Duration::ZERO, "{name}: nothing was measured");
            });
        }
    });
}

#[test]
fn a_service_that_only_keeps_the_connection_open_is_silent() {
    let pings: fn() -> Reply = || {
        let turn = fake::anthropic_turn(&[], &read(), Tokens::default());
        slowly(turn, 0, ": keep-alive\n\nevent: ping\ndata: {\"type\": \"ping\"}\n\n")
    };
    let nothing: fn() -> Reply = || {
        let Reply::Sse(mut events) = fake::anthropic_turn(&[], &read(), Tokens::default()) else { unreachable!() };
        events[1].0 = EVERY * PIECES as u32;
        Reply::Sse(events)
    };
    std::thread::scope(|scope| {
        for (name, subagent, first) in [("pings", false, pings), ("nothing", false, nothing), ("child", true, nothing)]
        {
            scope.spawn(move || {
                let most = longest(name, Format::Anthropic, subagent, first);
                assert!(most > LIMIT, "{name}: only {most:?} of silence was seen");
            });
        }
    });
}

#[test]
fn a_timers_line_is_no_answer_and_a_piece_of_one_is() {
    for line in [
        "",
        "  ",
        ": keep-alive",
        ": OPENROUTER PROCESSING",
        "event: ping",
        "event: content_block_delta",
        "data:",
        "data: {}",
        r#"data: {"type": "ping"}"#,
        r#"data: {"type":"keepalive","sequence_number":3}"#,
    ] {
        assert!(!answers(line), "{line}");
    }
    for line in [
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"a"}}"#,
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{"}}"#,
        r#"data: {"type":"response.function_call_arguments.delta","delta":"a"}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"a"}}]}}]}"#,
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ping"}}"#,
        r#"{"message":{"content":"a"}}"#,
        "data: [DONE]",
    ] {
        assert!(answers(line), "{line}");
    }
}
