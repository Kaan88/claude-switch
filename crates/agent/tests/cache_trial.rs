//! The `cache_trial` example against the scripted server: three new sessions of a long invented
//! conversation, three requests each, tools offered but never run, and the limits that refuse a
//! request beyond them at the client, oi-kit's own tries again included.

#[path = "../examples/cache_trial/trial.rs"]
mod trial;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use serde_json::{Value, json};
use trial::{MAX_INPUT, MAX_REQUESTS, MAX_TRIALS, Options, run, summary};

const KEY: &str = "sk-trial-key-123456";

fn options(model: &FakeModel, more: &[&str]) -> Options {
    static SEED: AtomicU64 = AtomicU64::new(7);
    let seed = SEED.fetch_add(1, Ordering::Relaxed).to_string();
    let mut args = vec!["--base-url", &model.url, "--model", "neon", "--key-env", "TRIAL_KEY", "--seed", &seed];
    args.extend(more);
    let variable = |name: &str| (name == "TRIAL_KEY").then(|| KEY.to_owned());
    Options::parse(args.into_iter().map(str::to_owned), variable).unwrap()
}

/// A trial's three answers as an endpoint gives them that counts each by itself.
fn trial_script() -> Vec<Reply> {
    let late = |r: Reply| match r {
        Reply::Sse(mut pieces) => {
            pieces[1].0 = Duration::from_millis(60);
            pieces.last_mut().unwrap().0 = Duration::from_millis(60);
            Reply::Sse(pieces)
        }
        other => other,
    };
    let each = Tokens { input: 61_200, output: 9, cache_read: 58_000, cache_write: 0 };
    vec![
        late(fake::openai_turn(&["About a harbour."], &[], Some(each))),
        late(fake::openai_turn(&["About a ledger."], &[], Some(each))),
        late(fake::openai_turn(&["About an orchard."], &[], Some(Tokens { input: 61_400, ..each }))),
    ]
}

#[test]
fn three_trials_of_three_requests_are_counted_and_timed() {
    let model = FakeModel::start((0..MAX_TRIALS).flat_map(|_| trial_script()).collect());
    let o = options(&model, &[]);
    let mut lines = Vec::new();
    let (rows, failed) = run(&o, &mut |l| lines.push(l.to_owned()));
    assert_eq!(failed, None, "{lines:#?}");
    let requests = model.model_requests();
    assert_eq!((rows.len(), requests.len()), (MAX_TRIALS * MAX_REQUESTS, MAX_TRIALS * MAX_REQUESTS));

    for (i, r) in requests.iter().enumerate() {
        let body = r.json();
        let names: Vec<&str> =
            body["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Read", "Grep", "Glob"], "offered as a tab's are");
        let text = body["messages"].to_string();
        assert!(text.len() > 300_000 && text.len() < 340_000, "{} bytes", text.len());
        assert!(!text.contains("pub fn"), "tool results contain prose");
        assert!(!body.to_string().contains("Project instructions"), "no file of a folder above is sent");
        let history = |r: &fake::Recorded| -> Vec<Value> { r.json()["messages"].as_array().unwrap().clone() };
        if i % MAX_REQUESTS > 0 {
            let (before, now) = (history(&requests[i - 1]), history(r));
            assert!(now.len() > before.len() && now[..before.len()] == before, "request {i} goes on from the last");
        } else if i > 0 {
            let (before, now) = (history(&requests[i - 1]), history(r));
            assert_ne!(before[1], now[1], "another trial, other text");
            assert_ne!(r.header("model-gateway-session"), requests[i - 1].header("model-gateway-session"));
        }
    }
    let out = lines.join("\n");
    assert!(
        out.contains("trial 1 request 2 (the next turn): input 61200: cached 58000 (94.8%), uncached 3200; output 9"),
        "{out}"
    );
    assert!(
        out.contains("trial 3 request 3 (the turn after): input 61400: cached 58000 (94.5%), uncached 3400"),
        "{out}"
    );
    assert!(rows.iter().all(|r| r.total >= Duration::from_millis(60)), "{rows:?}");
    let end = summary(&rows);
    assert!(end.contains("request 2 (3): first token ") && end.contains("all requests (9)"), "{end}");
    let input: u64 = rows.iter().map(|r| r.usage.unwrap().input).sum();
    assert_eq!(input, 551_400);
    assert!(end.contains("cached tokens reported: 522000 of 551400 input (94.7%)"), "{end}");
    assert!(!out.contains(KEY) && !end.contains(KEY));
    assert!(!trial::root(&o).exists(), "its folder is gone");
}

/// No tool runs in a trial: a call is refused before anything happens, and the trial ends with it.
/// Nothing of what the call asked for reaches the provider.
#[test]
fn a_tool_call_ends_the_trial_and_nothing_of_the_call_is_sent() {
    let outside = std::env::temp_dir().join(format!("cs-cache-trial-outside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("private.txt"), "the text outside the trial's folder").unwrap();
    let path = outside.join("private.txt").to_string_lossy().into_owned();
    let model = FakeModel::start(vec![
        fake::openai_turn(&[], &[Call("r1", "Read", json!({"file_path": path}))], None),
        fake::openai_turn(&["the text outside the trial's folder"], &[], None),
    ]);
    let (rows, failed) = run(&options(&model, &["--trials", "1", "--tokens", "2000"]), &mut |_| ());
    let why = failed.unwrap();
    assert!(why.contains("the model called Read"), "{why}");
    let requests = model.model_requests();
    assert_eq!(requests.len(), 1, "nothing went out after the call: {why}");
    assert!(rows.is_empty());
    let sent = String::from_utf8_lossy(&requests[0].body);
    assert!(!sent.contains("the text outside the trial's folder"), "{sent}");
    let _ = std::fs::remove_dir_all(&outside);
}

/// A request oi-kit tries again after a failure is one more request: the fourth of a trial is
/// refused at the client, and nothing goes out for it.
#[test]
fn a_tried_again_request_is_one_more_and_the_fourth_is_refused() {
    let says = || fake::openai_turn(&["No."], &[], Some(Tokens { input: 2_000, ..Tokens::default() }));
    let model = FakeModel::start(vec![says(), says(), fake::error(false, 500, "server", "busy"), says()]);
    let (rows, failed) = run(&options(&model, &["--trials", "1", "--tokens", "2000"]), &mut |_| ());
    let why = failed.unwrap();
    assert!(why.contains(&format!("a trial makes at most {MAX_REQUESTS} requests")), "{why}");
    assert_eq!((rows.len(), model.model_requests().len()), (2, 3), "the fourth was never sent: {why}");
}

/// The input a run sends is limited too: the request that would pass the limit is refused.
#[test]
fn the_request_that_would_pass_the_input_limit_is_refused() {
    let big = Tokens { input: 195_000, output: 1, ..Tokens::default() };
    let says = || fake::openai_turn(&["No."], &[], Some(big));
    let model = FakeModel::start((0..4).map(|_| says()).collect());
    let (rows, failed) = run(&options(&model, &["--trials", "1", "--tokens", "2000"]), &mut |_| ());
    let why = failed.unwrap();
    assert!(why.contains(&format!("would pass {MAX_INPUT}")), "{why}");
    assert_eq!((rows.len(), model.model_requests().len()), (2, 2), "the 15% margin blocks the third: {why}");
}

#[test]
fn no_input_count_stops_the_run_after_the_answer() {
    for usage in [None, Some(Tokens { output: 1, ..Tokens::default() })] {
        let model = FakeModel::start(vec![fake::openai_turn(&["No."], &[], usage)]);
        let o = options(&model, &["--tokens", "2000"]);
        let (rows, failed) = run(&o, &mut |_| ());
        assert_eq!((rows.len(), model.model_requests().len()), (1, 1));
        assert_eq!(failed.as_deref(), Some("the endpoint reported no input tokens for the last request"));
        assert!(!trial::root(&o).exists(), "its folder is gone");
    }
}

#[test]
fn a_refused_request_stops_without_exposing_the_key() {
    let model = FakeModel::start(vec![fake::error(false, 401, "auth", &format!("bad key {KEY}"))]);
    let (rows, failed) = run(&options(&model, &["--tokens", "2000"]), &mut |_| ());
    let why = failed.unwrap();
    assert!(rows.is_empty() && !why.contains(KEY), "{why}");
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn the_trial_does_not_follow_even_a_same_origin_redirect() {
    let model = FakeModel::start(
        (0..MAX_REQUESTS)
            .map(|_| Reply::status_with(307, &[("Location", "/redirect-target")], json!({"error": "redirected"})))
            .collect(),
    );
    let (rows, failed) = run(&options(&model, &["--tokens", "2000"]), &mut |_| ());
    let requests = model.requests();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|r| r.path == "/v1/chat/completions"), "a redirect target was contacted");
    assert!(rows.is_empty() && failed.is_some());
}

#[test]
fn the_command_line_names_the_variable_not_the_key_and_no_more_trials_than_a_run_may_make() {
    let parse = |args: &[&str]| Options::parse(args.iter().map(|a| a.to_string()), |_| None).map(|_| ());
    assert_eq!(parse(&["--key-env", "NO_SUCH"]), Err("The variable NO_SUCH is not set.".into()));
    assert!(parse(&["--key", "sk"]).is_err());
    assert!(parse(&["--base-url", "http://x"]).is_err());
    let trials = |n: &str| {
        Options::parse(["--base-url", "http://x", "--model", "m", "--trials", n].iter().map(|a| a.to_string()), |_| {
            None
        })
        .map(|o| o.trials)
    };
    assert_eq!(trials("2"), Ok(2));
    assert_eq!(trials(&MAX_TRIALS.to_string()), Ok(MAX_TRIALS));
    for n in ["0", "4", "10"] {
        assert_eq!(trials(n), Err(format!("--trials {n}: 1 to {MAX_TRIALS}.")));
    }
    let invalid = parse(&["--base-url", "http://x", "--model", "m", "--tokens", "66000"]);
    assert!(invalid.unwrap_err().contains("plan of 594000"));
}

#[test]
fn an_uncounted_first_attempt_keeps_its_two_bytes_per_token_reservation() {
    let model = FakeModel::start(vec![fake::error(false, 500, "server", "busy")]);
    let o = options(&model, &["--trials", "1", "--tokens", "190000"]);
    let (rows, failed) = run(&o, &mut |_| ());
    assert!(rows.is_empty());
    assert_eq!(model.model_requests().len(), 1);
    assert!(failed.unwrap().contains("would pass 600000"));
}
