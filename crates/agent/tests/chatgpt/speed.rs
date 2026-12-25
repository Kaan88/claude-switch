//! The faster versions a sign-in's model list names: read from the list, asked for with the real
//! model and the list's tier, offered to Task by name, and never put in the place of anything.

use super::transport::{Scratch, account, ok};
use super::*;
use claude_switch_agent::probe;
use claude_switch_agent::subagents::ChildState;
use claude_switch_core::config::{Endpoint, NativeFormat, NativeModel, SpeedTiers};

const FAST: &str = "gpt-6.2-sol?service_tier=priority";
const ULTRA: &str = "gpt-6.2-sol?service_tier=ultrafast";

/// The list as Codex's cached copy of it has it (client 0.180.0), cut to the fields read here.
fn list() -> serde_json::Value {
    let fast = json!({"id": "priority", "name": "Fast", "description": "1.5x speed, increased usage"});
    json!({"models": [
        {"slug": "gpt-6.2-sol", "visibility": "list", "context_window": 272_000,
         "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}],
         "additional_speed_tiers": ["fast", "ultrafast"],
         "service_tiers": [
            {"id": "priority", "name": "Fast", "description": "2x speed, increased usage"},
            {"id": "ultrafast", "name": "Ultrafast", "description": "The fastest available responses."}]},
        {"slug": "gpt-6-luna", "visibility": "list", "additional_speed_tiers": "fast", "service_tiers": fast},
        {"slug": "gpt-6-plain", "visibility": "list", "additional_speed_tiers": ["fast"]},
        {"slug": "gpt-6-hidden", "visibility": "hide", "service_tiers": [fast]}
    ]})
}

fn endpoint(models: &[&str], tiers: SpeedTiers) -> Endpoint {
    Endpoint {
        name: "ChatGPT".into(),
        format: NativeFormat::Responses,
        chatgpt: true,
        models: models.iter().map(|id| NativeModel { id: (*id).into(), ..Default::default() }).collect(),
        speed_tiers: Some(tiers),
        ..Default::default()
    }
}

/// A chat on `chosen`, set up from the list as the window does it.
fn config(model: &FakeModel, chosen: &str) -> Config {
    model.set_models(200, list());
    let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new(""), chosen);
    config.signed = Some(account(model));
    config.claude_home = None;
    config.system_prompt = "Fixture prompt.".into();
    let read = probe::models_named_checked(&config, &[]).unwrap();
    let ids: Vec<&str> = read.models.iter().map(|m| m.id.as_str()).collect();
    let e = endpoint(&ids, read.speed_tiers);
    config.subagent_models = e
        .models
        .iter()
        .flat_map(|m| [vec![m.id.clone()], e.versions_of(&m.id).into_iter().map(|v| v.id).collect()].concat())
        .collect();
    config.subagent_efforts = [("gpt-6.2-sol".to_owned(), vec!["low".to_owned(), "high".to_owned()])].into();
    config.versions = claude_switch_agent::config::Versions::new(e.versions());
    config
}

fn open(config: Config) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

fn finish(session: &Session, rx: &mpsc::Receiver<()>, prompt: &str) -> Vec<Event> {
    session.send(prompt);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    while !events.iter().any(|e| matches!(e, Event::Idle(_))) || session.is_running() {
        assert!(Instant::now() < deadline, "{events:?}");
        let _ = rx.recv_timeout(Duration::from_millis(50));
        events.extend(session.drain());
    }
    events
}

fn bodies(model: &FakeModel) -> Vec<serde_json::Value> {
    model.model_requests().iter().map(|r| r.json()).collect()
}

fn task(id: &str, input: serde_json::Value) -> Reply {
    fake::responses_turn(&[], &[fake::Call(id, "Task", input)], Tokens::default())
}

#[test]
fn only_what_the_list_names_is_read_and_only_with_a_sign_in() {
    let model = FakeModel::start(vec![]);
    let mut config = config(&model, "gpt-6.2-sol");
    let read = probe::models_named_checked(&config, &[]).unwrap();
    let ids: Vec<&str> = read.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["gpt-6.2-sol", "gpt-6-luna", "gpt-6-plain"], "no version is listed as a model");
    let names: Vec<_> = endpoint(&ids, read.speed_tiers).versions().into_iter().map(|v| (v.name, v.note)).collect();
    let note = |text: &str| Some(text.to_owned());
    assert_eq!(
        names,
        [
            ("gpt-6.2-sol-fast".to_owned(), note("2x speed, increased usage")),
            ("gpt-6.2-sol-ultrafast".to_owned(), note("The fastest available responses.")),
            ("gpt-6-luna-fast".to_owned(), note("1.5x speed, increased usage")),
        ]
    );
    config.signed = None;
    config.api_key = Secret::new("fixture-key");
    let read = probe::models_named_checked(&config, &[]).unwrap();
    assert!(read.speed_tiers.is_empty(), "an endpoint with a key is read as before");
    assert_eq!(read.models.len(), 3);
}

#[test]
fn a_version_sends_the_real_model_and_the_lists_tier_and_nothing_else_changes() {
    let sent = |chosen: &str| {
        let model = FakeModel::start(vec![ok()]);
        let mut config = config(&model, chosen);
        config.child = true; // Without Task, whose text names the chat's model.
        let (session, rx) = open(config);
        finish(&session, &rx, "Hello");
        let mut body = bodies(&model).remove(0);
        body.as_object_mut().unwrap().remove("prompt_cache_key");
        body
    };
    let plain = sent("gpt-6.2-sol");
    assert_eq!(plain["model"], "gpt-6.2-sol");
    assert!(plain.get("service_tier").is_none(), "{plain}");
    for (id, tier) in [(FAST, "priority"), (ULTRA, "ultrafast")] {
        let mut fast = sent(id);
        assert!(!fast.to_string().contains("?service_tier"), "{fast}");
        assert_eq!(fast.as_object_mut().unwrap().remove("service_tier"), Some(json!(tier)));
        assert_eq!(fast, plain, "only the tier is added");
    }
}

#[test]
fn an_endpoint_with_a_key_is_asked_for_the_id_as_it_stands() {
    let model = FakeModel::start(vec![ok()]);
    let config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new("fixture-key"), FAST);
    let (session, rx) = open(config);
    finish(&session, &rx, "Hello");
    let body = &bodies(&model)[0];
    assert_eq!(body["model"], FAST);
    assert!(body.get("service_tier").is_none());
}

#[test]
fn a_version_has_its_models_pictures_effort_and_window() {
    let model = FakeModel::start(vec![]);
    let mut config = config(&model, FAST);
    config.model_images = [("gpt-6.2-sol".to_owned(), false)].into();
    config.default_efforts = [("gpt-6.2-sol".to_owned(), claude_switch_agent::Effort::High)].into();
    assert_eq!(config.base_model(), "gpt-6.2-sol");
    assert!(!config.supports_pictures());
    assert_eq!(config.default_effort(), Some(claude_switch_agent::Effort::High));

    let mut e =
        endpoint(&["gpt-6.2-sol", "gpt-6-luna"], probe::models_named_checked(&config, &[]).unwrap().speed_tiers);
    e.models[0].window.typed = Some(123_000);
    let windows = |id| claude_switch_agent::providers::model_window(None, &e, id);
    assert_eq!(windows(FAST), Some(123_000));
    let others = claude_switch_agent::providers::other_model_windows(None, &e, "gpt-6-luna");
    assert_eq!((others.get(FAST), others.get("gpt-6.2-sol")), (Some(&123_000), Some(&123_000)));
}

/// The list is read again while the chat is open: the next request says so and nothing is sent,
/// neither at another speed nor on another model. Once the list names it again, it goes on.
#[test]
fn a_version_that_left_the_list_is_refused_and_not_replaced() {
    let model = FakeModel::start(vec![ok(), ok()]);
    let config = config(&model, FAST);
    let versions = config.versions.list();
    let (session, rx) = open(config);
    finish(&session, &rx, "First");
    session.set_versions(Vec::new());
    let events = finish(&session, &rx, "Second");
    assert_eq!(bodies(&model).len(), 1, "nothing was sent");
    let said = format!("{events:?}");
    assert!(said.contains("does not list gpt-6.2-sol-fast now"), "{said}");
    assert!(!events.iter().any(|e| matches!(e, Event::Idle(End::Done))), "{said}");
    session.set_versions(versions);
    finish(&session, &rx, "Third");
    let sent = bodies(&model);
    assert_eq!(
        (sent.len(), &sent[1]["model"], &sent[1]["service_tier"]),
        (2, &json!("gpt-6.2-sol"), &json!("priority"))
    );
}

#[test]
fn task_offers_the_versions_by_name_and_runs_the_one_it_is_asked_for() {
    let ask = |model: &str| json!({"description": "Look", "prompt": "Find it", "model": model, "effort": "high"});
    let model = FakeModel::start(vec![task("t1", ask("gpt-6.2-sol-fast")), ok(), ok()]);
    let (session, rx) = open(config(&model, "gpt-6.2-sol"));
    finish(&session, &rx, "Go");
    let sent = bodies(&model);
    let tool = sent[0]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Task").unwrap().clone();
    assert_eq!(
        tool["parameters"]["properties"]["model"]["enum"],
        json!([
            "gpt-6.2-sol",
            "gpt-6.2-sol-fast",
            "gpt-6.2-sol-ultrafast",
            "gpt-6-luna",
            "gpt-6-luna-fast",
            "gpt-6-plain"
        ])
    );
    let text = tool["description"].as_str().unwrap();
    assert!(text.contains("gpt-6.2-sol-fast (2x speed, increased usage)"), "{text}");
    assert!(text.contains("only when the user or an agent file asks"), "{text}");
    assert!(text.contains("model defaults to gpt-6.2-sol unless"), "{text}");
    assert!(!tool.to_string().contains("?service_tier"), "{tool}");

    let child = &sent[1];
    assert_eq!((&child["model"], &child["service_tier"]), (&json!("gpt-6.2-sol"), &json!("priority")));
    assert_eq!(child["reasoning"]["effort"], "high", "its model's levels are its own");
    for own in [&sent[0], &sent[2]] {
        assert!(own.get("service_tier").is_none(), "the chat keeps its own speed");
    }
    // The record keeps which speed it ran at.
    assert_eq!((session.children()[0].model.as_str(), session.children()[0].state), (FAST, ChildState::Done));
}

#[test]
fn task_without_versions_reads_as_before() {
    let model = FakeModel::start(vec![ok()]);
    let mut config = config(&model, "gpt-6.2-sol");
    config.versions = Default::default();
    config.subagent_models = vec!["gpt-6.2-sol".into(), "gpt-6-luna".into()];
    let (session, rx) = open(config);
    finish(&session, &rx, "Go");
    assert!(!bodies(&model)[0]["tools"].to_string().contains("faster versions"));
}

/// Named by the model or by an agent file, a version that is gone starts nothing. An alias finds a
/// model, never a version.
#[test]
fn a_missing_version_starts_no_subagent_and_an_alias_never_picks_one() {
    let dir = Scratch::new();
    let agents = dir.0.join(".claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    for (name, model) in [("quick", "gpt-6.2-sol-fast"), ("prior", "priority"), ("luna", "luna")] {
        let text = format!("---\nname: {name}\ndescription: Fixture\nmodel: {model}\n---\nWork.\n");
        std::fs::write(agents.join(format!("{name}.md")), text).unwrap();
    }
    let ask = |kind: &str| json!({"description": kind, "prompt": "Find it", "subagent_type": kind});
    let named = json!({"description": "named", "prompt": "Find it", "model": "gpt-6.2-sol-fast"});
    let model = FakeModel::start(vec![
        task("t0", ask("quick")),
        ok(),
        ok(),
        task("t1", ask("quick")),
        ok(),
        task("t2", named),
        ok(),
        task("t3", ask("prior")),
        ok(),
        ok(),
        task("t4", ask("luna")),
        ok(),
        ok(),
    ]);
    let mut config = config(&model, "gpt-6.2-sol");
    config.cwd = dir.0.clone();
    let (session, rx) = open(config);
    finish(&session, &rx, "Quick");
    assert_eq!(bodies(&model)[1]["service_tier"], "priority", "an agent file may name a version");
    session.set_versions(Vec::new());
    finish(&session, &rx, "Quick again");
    finish(&session, &rx, "Named");
    let sent = bodies(&model);
    assert_eq!(sent.len(), 7, "no child was started");
    for body in [&sent[4], &sent[6]] {
        assert!(body["input"].to_string().contains("does not list gpt-6.2-sol-fast now"), "{body}");
    }
    finish(&session, &rx, "By alias");
    finish(&session, &rx, "Another");
    let sent = bodies(&model);
    assert_eq!((&sent[8]["model"], &sent[11]["model"]), (&json!("gpt-6.2-sol"), &json!("gpt-6-luna")));
    assert!(sent[7..].iter().all(|body| body.get("service_tier").is_none()));
}

/// A summary, a review and a next-prompt suggestion are Switch's own requests: on the chat's
/// model, not at its speed, and also after the version left the list.
#[test]
fn requests_switch_makes_by_itself_are_never_fast() {
    let model = FakeModel::start(vec![ok(), ok(), ok(), ok()]);
    let config = config(&model, FAST);
    let (session, rx) = open(config.clone());
    finish(&session, &rx, "Hello");
    session.set_versions(Vec::new());
    probe::summarize(&config, "Summarize.", "Text").unwrap();
    probe::complete(&session.reviewer(), "Review.", "Text").unwrap();
    session.suggest_next_prompt();
    let deadline = Instant::now() + Duration::from_secs(20);
    while bodies(&model).len() < 4 {
        assert!(Instant::now() < deadline, "no suggestion was asked for");
        let _ = rx.recv_timeout(Duration::from_millis(50));
        session.drain();
    }
    let sent = bodies(&model);
    assert_eq!(sent[0]["service_tier"], "priority");
    for body in &sent[1..] {
        assert_eq!(body["model"], "gpt-6.2-sol");
        assert!(body.get("service_tier").is_none(), "{body}");
    }
}

/// The history names the version, so a chat goes on at its speed after a restart, and a fork and
/// a handover, which take the chat's saved choice, do too.
#[test]
fn a_reopened_chat_keeps_its_version() {
    let model = FakeModel::start(vec![ok(), ok()]);
    let dir = Scratch::new();
    let file = dir.0.join("chat.jsonl");
    let mut config = config(&model, FAST);
    config.cwd = dir.0.clone();
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: claude_switch_agent::Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let session = Session::open_file("s", config.clone(), &file, wake.clone()).unwrap();
    finish(&session, &rx, "Hello");
    drop(session);
    let read = claude_switch_core::native_history::read(std::fs::File::open(&file).unwrap(), || false).unwrap();
    let saved = read.latest_endpoint.model.expect("the history names the model");
    assert_eq!(saved, FAST);
    config.model = saved;
    config.signed = Some(account(&model));
    let session = Session::open_file("s", config, &file, wake).unwrap();
    finish(&session, &rx, "Again");
    let sent = bodies(&model);
    assert_eq!((&sent[1]["model"], &sent[1]["service_tier"]), (&json!("gpt-6.2-sol"), &json!("priority")));
}

/// The record of a subagent names its version, so its card still says how it ran after a restart.
#[test]
fn a_reopened_chat_still_says_which_speed_a_subagent_ran_at() {
    let ask = json!({"description": "Look", "prompt": "Find it", "model": "gpt-6.2-sol-ultrafast"});
    let model = FakeModel::start(vec![task("t1", ask), ok(), ok(), ok()]);
    let dir = Scratch::new();
    let file = dir.0.join("chat.jsonl");
    let mut config = config(&model, "gpt-6.2-sol");
    config.cwd = dir.0.clone();
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: claude_switch_agent::Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let session = Session::open_file("s", config.clone(), &file, wake.clone()).unwrap();
    finish(&session, &rx, "Go");
    drop(session);
    let session = Session::open_file("s", config, &file, wake).unwrap();
    let children = session.children();
    assert_eq!((children.len(), children[0].model.as_str(), children[0].state), (1, ULTRA, ChildState::Done));
}

/// Whatever the tier was called, the name Switch made for it never goes out as a model.
#[test]
fn the_name_of_a_version_that_is_gone_is_never_sent() {
    let turbo = "gpt-6-luna?service_tier=turbo";
    let ask = |model: &str| json!({"description": "Look", "prompt": "Find it", "model": model});
    let mut replies = Vec::new();
    for (i, name) in ["gpt-6-luna-turbo", turbo, "gpt-6-luna (fast)"].into_iter().enumerate() {
        replies.extend([task(&format!("t{i}"), ask(name)), ok()]);
    }
    let model = FakeModel::start(replies);
    let mut config = config(&model, "gpt-6.2-sol");
    config.subagent_models.push(turbo.into());
    config.versions = claude_switch_agent::config::Versions::new(vec![claude_switch_core::config::ModelVersion {
        id: turbo.into(),
        name: "gpt-6-luna-turbo".into(),
        note: None,
    }]);
    let (session, rx) = open(config);
    session.set_versions(Vec::new());
    for _ in 0..3 {
        finish(&session, &rx, "Go");
    }
    let sent = bodies(&model);
    assert_eq!(sent.len(), 6, "no child was started");
    assert!(sent.iter().all(|body| body["model"] == "gpt-6.2-sol"));
    assert!(session.children().iter().all(|child| child.state == ChildState::Failed));
}

#[test]
fn a_version_has_no_cost_estimate() {
    let usage = claude_switch_agent::Usage { input: 1_000_000, output: 100_000, ..Default::default() };
    assert_eq!(probe::estimate_cost("openai", "gpt-5?service_tier=priority", &usage), None);
}

/// A summary in the middle of a turn goes through the chat's own client, with its cache: at the
/// usual speed all the same, while the turn's own requests keep theirs.
#[test]
fn a_summary_through_the_chats_own_client_is_not_fast_either() {
    let summary = |body: &serde_json::Value| body["input"].to_string().contains("Write a checkpoint");
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        let calls = body["input"].to_string().contains("function_call_output");
        if summary(&body) {
            fake::responses_turn(&[r#"{"findings":"exact prefix"}"#], &[], Tokens::default())
        } else if body["tools"].is_array() && !calls {
            let read = fake::Call("read", "Read", json!({"file_path": "missing.txt"}));
            fake::responses_turn(&[], &[read], Tokens { input: 17_000, ..Tokens::default() })
        } else {
            ok()
        }
    });
    let dir = Scratch::new();
    let mut config = config(&model, FAST);
    config.cwd = dir.0.clone();
    config.context_window = Some(32_000);
    config.compaction = Some(claude_switch_agent::compaction::Policy::local(Default::default()));
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake: claude_switch_agent::Wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let session = Session::open_file("s", config, &dir.0.join("chat.jsonl"), wake).unwrap();
    finish(&session, &rx, "Read the file");
    // The chat's title is asked for beside the turn, without tools.
    let (sent, titles): (Vec<_>, Vec<_>) = bodies(&model).into_iter().partition(|body| body["tools"].is_array());
    let at = sent.iter().position(summary).expect("a summary was written");
    for (i, body) in sent.iter().enumerate() {
        assert_eq!(body["model"], "gpt-6.2-sol");
        let tier = body.get("service_tier").and_then(|tier| tier.as_str());
        assert_eq!(tier, (i != at).then_some("priority"), "request {i}");
    }
    assert_eq!((at, sent.len()), (1, 3));
    assert_eq!(sent[1]["prompt_cache_key"], sent[0]["prompt_cache_key"], "it reads the chat's cache");
    assert!(titles.iter().all(|body| body.get("service_tier").is_none()));
}
