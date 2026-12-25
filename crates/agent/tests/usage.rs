//! Token counts from the wire to [`Usage`] and the session's file, for each format: cached tokens
//! are part of the input and counted once, and what an endpoint does not report is not zero.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use claude_switch_agent::{Answer, Config, Event, Format, Secret, Session, Usage};
use serde_json::{Value, json};

/// Runs one turn over `script`: the usage events and the `usage` of each answer in the file.
fn counts(name: &str, format: Format, script: Vec<Reply>) -> (Vec<Usage>, Vec<Value>, FakeModel) {
    let dir = std::env::temp_dir().join(format!("cs-agent-usage-{name}-{format:?}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let model = FakeModel::start(script);
    let (tx, wake) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut config = Config::new(format, &model.url, Secret::new("k"), "some-model");
    config.cwd = dir.clone();
    config.claude_home = None;
    let file = dir.join("s.jsonl");
    let told = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let s = Session::open_file("s", config, &file, told).unwrap();
    s.send("hello");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    while !events.iter().any(|e| matches!(e, Event::Idle(_))) {
        assert!(Instant::now() < deadline, "{events:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
        events.extend(s.drain());
    }
    let usages = events.into_iter().filter_map(|e| if let Event::Usage(u) = e { Some(u) } else { None }).collect();
    let saved = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|r| r["type"] == "assistant")
        .map(|r| r["message"]["usage"].clone())
        .collect();
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
    (usages, saved, model)
}

/// A whole Chat Completions answer with `usage` as given.
fn chat(usage: Value) -> Reply {
    let chunk = |v: Value| (Duration::ZERO, format!("data: {v}\n\n"));
    let head = |choices: Value| json!({"id": "c", "object": "chat.completion.chunk", "created": 1, "model": "m", "choices": choices});
    let mut last = head(json!([]));
    last["usage"] = usage;
    Reply::Sse(vec![
        chunk(head(json!([{"index": 0, "delta": {"role": "assistant", "content": "Hi."}, "finish_reason": null}]))),
        chunk(head(json!([{"index": 0, "delta": {}, "finish_reason": "stop"}]))),
        chunk(last),
        (Duration::ZERO, "data: [DONE]\n\n".into()),
    ])
}

#[test]
fn cached_tokens_are_counted_once_in_every_format() {
    // Anthropic counts them beside the input, the OpenAI formats inside it.
    let reports = [
        (
            Format::Anthropic,
            fake::anthropic_turn(
                &["Hi."],
                &[],
                Tokens { input: 300, output: 20, cache_read: 61_000, cache_write: 700 },
            ),
            Some(700),
            (62_000, 300),
        ),
        (
            Format::OpenAi,
            // As the gateway writes a Gemini Neon answer.
            chat(json!({"prompt_tokens": 62_000, "completion_tokens": 20, "total_tokens": 62_020,
                "prompt_tokens_details": {"cached_tokens": 61_000, "audio_tokens": 0},
                "completion_tokens_details": {"reasoning_tokens": 12, "audio_tokens": 0}})),
            None,
            (62_000, 1_000),
        ),
        (
            Format::Responses,
            fake::responses_turn(
                &["Hi."],
                &[],
                Tokens { input: 62_000, output: 20, cache_read: 61_000, cache_write: 0 },
            ),
            None,
            (62_000, 1_000),
        ),
    ];
    for (format, reply, written, (input, uncached)) in reports {
        let (u, saved, _) = counts("cached", format, vec![reply]);
        let reasoning = (format == Format::OpenAi).then_some(12);
        assert_eq!(
            u,
            [Usage { input, output: 20, reasoning, cache_read: Some(61_000), cache_write: written, calls: 1 }],
            "{format:?}"
        );
        assert_eq!((u[0].uncached(), u[0].context(0)), (uncached, 62_020), "{format:?}");
        // In the file, Claude Code's way: the input without the cached part, which is beside it.
        assert_eq!(saved[0]["input_tokens"], uncached, "{format:?}");
        assert_eq!(saved[0]["reasoning_tokens"], json!(reasoning), "{format:?}");
        assert_eq!(saved[0]["output_tokens"], 20, "{format:?}");
        assert_eq!(saved[0]["cache_read_input_tokens"], 61_000, "{format:?}");
        assert_eq!(saved[0]["cache_creation_input_tokens"], json!(written), "{format:?}");
    }
}

#[test]
fn a_count_that_is_not_reported_is_not_zero() {
    let plain = json!({"prompt_tokens": 500, "completion_tokens": 5, "total_tokens": 505});
    let (u, saved, _) = counts("silent", Format::OpenAi, vec![chat(plain.clone())]);
    assert_eq!((u[0].cache_read, u[0].cache_write, u[0].uncached()), (None, None, 500));
    assert!(saved[0].get("cache_read_input_tokens").is_none(), "{}", saved[0]);
    let mut zero = plain;
    zero["prompt_tokens_details"] = json!({"cached_tokens": 0});
    zero["completion_tokens_details"] = json!({"reasoning_tokens": 0});
    let (u, saved, _) = counts("zero", Format::OpenAi, vec![chat(zero)]);
    assert_eq!(u[0].cache_read, Some(0), "reported as none");
    assert_eq!(u[0].reasoning, Some(0));
    assert_eq!(saved[0]["reasoning_tokens"], 0);
    assert_eq!(saved[0]["cache_read_input_tokens"], 0);
    // No usage at all.
    let (u, saved, _) = counts("none", Format::OpenAi, vec![fake::openai_turn(&["Hi."], &[], None)]);
    assert!(u.is_empty() && saved[0].is_null(), "{u:?} {saved:?}");
}

/// The gateway's zeros for an answer that ends in tool calls are no count, and the sum it sends at
/// the turn's end is not taken for the context's size.
#[test]
fn a_turns_sum_is_not_the_context() {
    let silent = |id| fake::openai_turn(&[], &[Call(id, "Glob", json!({"pattern": "*"}))], Some(Tokens::default()));
    let sum = Tokens { input: 180_000, output: 600, cache_read: 120_000, ..Tokens::default() };
    let (u, saved, model) =
        counts("sum", Format::OpenAi, vec![silent("c1"), silent("c2"), fake::openai_turn(&["Done."], &[], Some(sum))]);
    assert_eq!(u.len(), 1, "{u:?}");
    assert_eq!((u[0].calls, u[0].input, u[0].cache_read), (3, 180_000, Some(120_000)), "the whole sum, for the cost");
    assert_eq!(u[0].context(0), 60_200, "the average of the three calls");
    assert_eq!(u[0].context(62_000), 62_000, "a context does not shrink in a turn");
    assert!(saved[0].is_null() && saved[1].is_null() && saved[2]["output_tokens"] == 600, "{saved:?}");
    for r in model.model_requests() {
        assert_eq!(r.header("model-gateway-usage"), Some("response"), "asked to count each answer");
    }
}

#[test]
fn counts_add_up_without_turning_unreported_into_zero() {
    let silent = Usage { input: 10, output: 1, calls: 1, ..Usage::default() };
    let told = Usage { input: 100, output: 2, cache_read: Some(60), cache_write: None, calls: 1, ..Usage::default() };
    assert_eq!(silent.plus(silent).cache_read, None);
    let both = silent.plus(told);
    assert_eq!((both.input, both.cache_read, both.cache_write, both.calls), (110, Some(60), None, 2));
}

/// A turn that waits for an answer when the session is closed goes on from the file, and the
/// gateway's sum over the whole turn is still shared out over its calls: the calls before the
/// answer that came without a count are not lost with the session that made them.
#[test]
fn a_turn_resumed_after_reopening_still_shares_the_turns_sum_over_its_calls() {
    let dir = std::env::temp_dir().join(format!("cs-agent-usage-reopen-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let zeros = Tokens::default();
    let sum = Tokens { input: 180_000, output: 600, cache_read: 120_000, ..Tokens::default() };
    let model = FakeModel::start(vec![
        fake::openai_turn(&[], &[Call("c1", "Glob", json!({"pattern": "*"}))], Some(zeros)),
        fake::openai_turn(&[], &[Call("w1", "Write", json!({"file_path": "new.txt", "content": "x"}))], Some(zeros)),
        fake::openai_turn(&["Done."], &[], Some(sum)),
    ]);
    let file = dir.join("s.jsonl");
    let open = || {
        let (tx, wake) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let told = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let mut config = Config::new(Format::OpenAi, &model.url, Secret::new("k"), "some-model");
        config.cwd = dir.clone();
        config.claude_home = None;
        let s = Session::open_file("s", config, &file, told).unwrap();
        (s, wake)
    };
    fn wait(s: &Session, wake: &mpsc::Receiver<()>, until: &str, mut done: impl FnMut(&Session) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(s) {
            assert!(Instant::now() < deadline, "{until}");
            let _ = wake.recv_timeout(Duration::from_millis(50));
        }
    }
    let (s, wake) = open();
    s.send("hello");
    wait(&s, &wake, "the ask", |s| s.is_asking());
    assert!(!dir.join("new.txt").exists());
    drop(s);
    let (s, wake) = open();
    wait(&s, &wake, "the ask again", |s| s.is_asking());
    let mut events = Vec::new();
    s.answer("w1", Answer::Once);
    wait(&s, &wake, "the end", |s| {
        events.extend(s.drain());
        events.iter().any(|e| matches!(e, Event::Idle(_)))
    });
    let usages: Vec<Usage> =
        events.into_iter().filter_map(|e| if let Event::Usage(u) = e { Some(u) } else { None }).collect();
    assert_eq!(usages.len(), 1, "{usages:?}");
    assert_eq!((usages[0].calls, usages[0].input), (3, 180_000), "the two calls before the ask are still counted");
    assert_eq!(usages[0].context(0), 60_200, "the average of the turn's three calls, not their sum");
    assert!(dir.join("new.txt").is_file(), "the allowed call ran once the session was opened again");
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}
/// Some services count thinking outside `completion_tokens`. Only their own total says so: then it
/// is output too, as everywhere else.
#[test]
fn thinking_reported_beside_completion_tokens_is_part_of_the_output() {
    let read = |completion: i64, total: Option<i64>| {
        let mut usage = serde_json::json!({
            "prompt_tokens": 100,
            "completion_tokens": completion,
            "completion_tokens_details": {"reasoning_tokens": 40}
        });
        if let Some(total) = total {
            usage["total_tokens"] = total.into();
        }
        let usage = oi_kit_provider_types::formats::openai::get_usage(&usage);
        assert_eq!(usage.reasoning_tokens, Some(40));
        (usage.output_tokens, usage.total_tokens)
    };
    assert_eq!(read(0, Some(140)), (Some(40), Some(140)));
    assert_eq!(read(10, Some(150)), (Some(50), Some(150)));
    // OpenAI's own form: already in `completion_tokens`.
    assert_eq!(read(50, Some(150)), (Some(50), Some(150)));
    assert_eq!(read(50, None), (Some(50), Some(150)));
    // A total that fits neither says nothing.
    assert_eq!(read(10, Some(999)), (Some(10), Some(999)));
}
