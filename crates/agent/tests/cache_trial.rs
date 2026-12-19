//! The `cache_trial` example against the scripted server: three new sessions of a long invented
//! conversation, three requests each, read-only tools, and the counts and times it prints.

#[path = "../examples/cache_trial/trial.rs"]
mod trial;

use std::time::Duration;

use claude_switch_agent::fake::{self, Call, FakeModel, Reply, Tokens};
use serde_json::{Value, json};
use trial::{MAX_REQUESTS, Options, WANTED, run, summary};

const KEY: &str = "sk-trial-key-123456";

fn options(model: &FakeModel, more: &[&str]) -> Options {
    let mut args = vec!["--base-url", &model.url, "--model", "neon", "--key-env", "TRIAL_KEY", "--seed", "7"];
    args.extend(more);
    let variable = |name: &str| (name == "TRIAL_KEY").then(|| KEY.to_owned());
    Options::parse(args.into_iter().map(str::to_owned), variable).unwrap()
}

/// A trial's three answers as the gateway gives them for a Gemini model: zeros with the tool call,
/// the turn's sum with its end, then the next turn.
fn trial_script() -> Vec<Reply> {
    let read = [Call("r1", "Read", json!({"file_path": "release-code.txt"}))];
    let late = |r: Reply| match r {
        Reply::Sse(mut pieces) => {
            pieces[1].0 = Duration::from_millis(60);
            pieces.last_mut().unwrap().0 = Duration::from_millis(60);
            Reply::Sse(pieces)
        }
        other => other,
    };
    let sum = Tokens { input: 140_000, output: 40, cache_read: 69_000, cache_write: 0 };
    vec![
        late(fake::openai_turn(&[], &read, Some(Tokens::default()))),
        late(fake::openai_turn(&["harbour-1"], &[], Some(sum))),
        late(fake::openai_turn(&["About a harbour."], &[], Some(Tokens { input: 70_100, output: 9, ..sum }))),
    ]
}

#[test]
fn three_trials_of_three_requests_are_counted_and_timed() {
    let model = FakeModel::start((0..3).flat_map(|_| trial_script()).collect());
    let o = options(&model, &[]);
    let mut lines = Vec::new();
    let (rows, failed) = run(&o, &mut |l| lines.push(l.to_owned()));
    assert_eq!(failed, None, "{lines:#?}");
    let requests = model.model_requests();
    assert_eq!((rows.len(), requests.len()), (3 * MAX_REQUESTS, 3 * MAX_REQUESTS));

    for (i, r) in requests.iter().enumerate() {
        let body = r.json();
        let names: Vec<&str> =
            body["tools"].as_array().unwrap().iter().map(|t| t["function"]["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Read", "Grep", "Glob"]);
        // Four characters a token at the most generous: long enough for the size it is about.
        let text = body["messages"].to_string().len() as u64;
        assert!(text / 4 > WANTED, "{text} characters");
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
    assert!(out.contains("trial 1 request 1 (a turn's start): tokens not reported"), "{out}");
    assert!(
        out.contains("input 140000: cached 69000 (49.3%), uncached 71000; output 40 [the sum of 2 requests]"),
        "{out}"
    );
    assert!(
        out.contains("trial 3 request 3 (the next turn): input 70100: cached 69000 (98.4%), uncached 1100"),
        "{out}"
    );
    assert!(rows.iter().all(|r| r.total >= Duration::from_millis(60)), "{rows:?}");
    let end = summary(&rows);
    assert!(end.contains("request 2 (3): first token ") && end.contains("all requests (9)"), "{end}");
    assert!(end.contains("cached tokens reported: 414000 of 630300 input (65.7%)"), "{end}");
    assert!(end.contains("3 of 9 requests came without a count"), "{end}");
    assert!(!out.contains(KEY) && !end.contains(KEY));
    assert!(!trial::root(&o).exists(), "its folder is gone");
}

/// A model that calls no tool, or only tools, still makes no more than three requests a trial; a
/// refused request ends the run without another try and without the key.
#[test]
fn a_trial_never_makes_more_requests_than_it_may() {
    let says = || fake::openai_turn(&["No."], &[], None);
    let reads = || fake::openai_turn(&[], &[Call("r", "Glob", json!({"pattern": "*"}))], None);
    for reply in [&says as &dyn Fn() -> Reply, &reads] {
        let model = FakeModel::start((0..6).map(|_| reply()).collect());
        let o = options(&model, &["--trials", "1", "--tokens", "2000"]);
        let (rows, failed) = run(&o, &mut |_| ());
        assert_eq!((rows.len(), model.model_requests().len(), failed), (3, 3, None));
        assert!(summary(&rows).contains("cached tokens: never reported"));
    }
    let model = FakeModel::start(vec![fake::error(false, 401, "auth", &format!("bad key {KEY}"))]);
    let (rows, failed) = run(&options(&model, &["--tokens", "2000"]), &mut |_| ());
    let why = failed.unwrap();
    assert!(rows.is_empty() && !why.contains(KEY), "{why}");
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn the_command_line_names_the_variable_not_the_key() {
    let parse = |args: &[&str]| Options::parse(args.iter().map(|a| a.to_string()), |_| None).map(|_| ());
    assert_eq!(parse(&["--key-env", "NO_SUCH"]), Err("The variable NO_SUCH is not set.".into()));
    assert!(parse(&["--key", "sk"]).is_err());
    assert!(parse(&["--base-url", "http://x"]).is_err());
}
