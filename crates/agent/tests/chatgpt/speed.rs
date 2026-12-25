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
    config.subagent_models = e.models.iter().map(|m| m.id.clone()).collect();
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

/// The shape `GET https://api.openai.com/v1/models` answered a real sign-in with on 2026-12-25,
/// asked without a client version.
#[test]
fn the_list_as_openai_answers_it_names_the_versions() {
    let fast = |note: &str| json!({"id": "priority", "name": "Fast", "description": note});
    let entry = |slug: &str, older: serde_json::Value, tiers: serde_json::Value| {
        json!({"slug": slug, "visibility": "list", "additional_speed_tiers": older, "service_tiers": tiers,
            "default_service_tier": null})
    };
    let ultra = json!({"id": "ultrafast", "name": "Ultrafast",
        "description": "The fastest available responses for latency-sensitive work."});
    let model = FakeModel::start(vec![]);
    let config = config(&model, "gpt-6.2-sol");
    model.set_models(
        200,
        json!({"models": [
            entry("gpt-6.2-sol", json!(["fast", "ultrafast"]), json!([fast("2x speed, increased usage"), ultra])),
            entry("gpt-6.3-astra", json!(["fast"]), json!([fast("1.5x speed, increased usage")])),
            entry("gpt-6-luna", json!(["fast"]), json!([fast("1.5x speed")])),
        ]}),
    );
    let read = probe::models_named_checked(&config, &[]).unwrap();
    let ids: Vec<&str> = read.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["gpt-6.2-sol", "gpt-6.3-astra", "gpt-6-luna"]);
    let versions = endpoint(&ids, read.speed_tiers).versions();
    let named: Vec<_> = versions.iter().map(|v| (v.name.as_str(), v.note.as_deref().unwrap())).collect();
    assert_eq!(
        named,
        [
            ("gpt-6.2-sol-fast", "2x speed, increased usage"),
            ("gpt-6.2-sol-ultrafast", "The fastest available responses for latency-sensitive work."),
            ("gpt-6.3-astra-fast", "1.5x speed, increased usage"),
            ("gpt-6-luna-fast", "1.5x speed"),
        ]
    );
}

#[test]
fn a_version_sends_the_real_model_and_the_lists_tier_and_nothing_else_changes() {
    let sent = |chosen: &str| {
        let model = FakeModel::start(vec![ok()]);
        let (session, rx) = open(config(&model, chosen));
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

/// Whether `body` is a chat's own request: its subagents have no Task, and a title has no tools.
fn is_chat(body: &serde_json::Value) -> bool {
    body["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "Task"))
}

type Chat = Arc<Mutex<std::collections::VecDeque<Reply>>>;

/// The chat answers from the replies in order, to which more can be added; everybody else says ok.
fn scripted(replies: Vec<Reply>) -> (FakeModel, Chat) {
    let chat = Chat::new(Mutex::new(replies.into()));
    let theirs = chat.clone();
    let model = FakeModel::start_dynamic(move |request| {
        if is_chat(&request.json()) { theirs.lock().unwrap().pop_front().unwrap_or_else(ok) } else { ok() }
    });
    (model, chat)
}

/// The requests of the subagents and workflow agents.
fn others(model: &FakeModel) -> Vec<serde_json::Value> {
    let theirs = |body: &serde_json::Value| {
        let text = body["input"].to_string();
        text.contains("You are a subagent") || text.contains("one step of a larger job")
    };
    bodies(model).into_iter().filter(theirs).collect()
}

fn tier(body: &serde_json::Value) -> Option<&str> {
    assert_eq!(body["model"], "gpt-6.2-sol", "never another model, nor the made-up name");
    body.get("service_tier").and_then(|tier| tier.as_str())
}

fn workflow(id: &str, input: serde_json::Value) -> Reply {
    fake::responses_turn(&[], &[fake::Call(id, "Workflow", input)], Tokens::default())
}

/// The speed is the chat's alone: a subagent is fast only where its Task call or its agent file
/// names the version.
#[test]
fn a_fast_chats_subagents_run_at_normal_speed_unless_a_version_is_named() {
    let dir = Scratch::new();
    let agents = dir.0.join(".claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    for (name, model) in [
        ("plain", ""),
        ("same", "model: inherit\n"),
        ("lost", "model: nobody\n"),
        ("quick", "model: gpt-6.2-sol-ultrafast\n"),
    ] {
        let text = format!("---\nname: {name}\ndescription: Fixture\n{model}---\nWork.\n");
        std::fs::write(agents.join(format!("{name}.md")), text).unwrap();
    }
    let ask = |kind: &str| json!({"description": kind, "prompt": "Find it", "subagent_type": kind});
    let (model, _) = scripted(vec![
        task("t0", json!({"description": "none", "prompt": "Find it"})),
        task("t1", ask("plain")),
        task("t2", ask("same")),
        task("t3", ask("lost")),
        task("t4", ask("quick")),
        task("t5", json!({"description": "named", "prompt": "Find it", "model": "gpt-6.2-sol-fast"})),
        ok(),
    ]);
    let mut config = config(&model, FAST);
    config.cwd = dir.0.clone();
    config.effort = Some(claude_switch_agent::Effort::Low);
    config.context_window = Some(200_000);
    config.subagent_windows = [("gpt-6.2-sol".to_owned(), 272_000)].into();
    let (session, rx) = open(config);
    finish(&session, &rx, "Go");
    let sent = others(&model);
    let tiers: Vec<_> = sent.iter().map(tier).collect();
    assert_eq!(tiers, [None, None, None, None, Some("ultrafast"), Some("priority")]);
    assert!(sent.iter().all(|body| body["reasoning"]["effort"] == "low"), "the chat's effort");
    let own: Vec<_> = bodies(&model).into_iter().filter(is_chat).collect();
    assert!(own.iter().all(|body| tier(body) == Some("priority")), "the chat keeps its speed");
    let tool = own[0]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "Task").unwrap();
    assert_eq!(tool.to_string().matches("model defaults to gpt-6.2-sol unless").count(), 2, "{tool}");

    // They are the chat's model, so they have its window, also when that changes later.
    let children = session.children();
    let first = session.child(&children[0].id).unwrap();
    assert_eq!((children[0].model.as_str(), first.effective_window()), ("gpt-6.2-sol", Some(200_000)));
    session.set_subagent_windows(Some(90_000), [("gpt-6.2-sol".to_owned(), 272_000)].into());
    for child in &children {
        assert_eq!(session.child(&child.id).unwrap().effective_window(), Some(90_000), "{}", child.title);
    }
}

#[test]
fn a_resumed_subagent_keeps_its_version_or_is_refused() {
    let named = json!({"description": "Look", "prompt": "Find it", "model": "gpt-6.2-sol-ultrafast"});
    let (model, chat) = scripted(vec![task("t0", named), ok()]);
    let config = config(&model, FAST);
    let left: Vec<_> = config.versions.list().into_iter().filter(|v| v.id != ULTRA).collect();
    let (session, rx) = open(config);
    finish(&session, &rx, "Go");
    let id = session.children()[0].id.clone();
    let go_on = |call: &str, asked: Option<&str>| {
        let mut input = json!({"description": "Again", "prompt": "More", "resume": id});
        if let Some(asked) = asked {
            input["model"] = json!(asked);
        }
        chat.lock().unwrap().extend([task(call, input), ok()]);
        let events = finish(&session, &rx, "Go on");
        let result = events.iter().find_map(|e| match e {
            Event::ToolResult { output, is_error, .. } => Some((output.clone(), *is_error)),
            _ => None,
        });
        result.expect("the Task call was answered")
    };
    assert!(!go_on("t1", None).1);
    assert!(!go_on("t2", Some("gpt-6.2-sol-ultrafast")).1);
    let tiers: Vec<_> = others(&model).iter().map(|body| tier(body).map(str::to_owned)).collect();
    assert_eq!(tiers, vec![Some("ultrafast".to_owned()); 3]);

    for (call, other) in [("t3", "gpt-6.2-sol"), ("t4", "gpt-6-luna"), ("t7", "gpt-6.2-sol-fast")] {
        let (why, refused) = go_on(call, Some(other));
        assert!(refused && why.contains("runs on gpt-6.2-sol-ultrafast"), "{why}");
    }
    // The chat's own version stays, so that the chat goes on.
    session.set_versions(left);
    for (call, asked) in [("t5", None), ("t6", Some("gpt-6.2-sol-ultrafast"))] {
        let (why, refused) = go_on(call, asked);
        assert!(refused && why.contains("does not list gpt-6.2-sol-ultrafast now"), "{why}");
        assert!(why.contains("Start a new subagent") && !why.contains("Choose another model"), "{why}");
    }
    assert_eq!(others(&model).len(), 3, "a refused one sends nothing");
    assert_eq!(session.children()[0].state, ChildState::Done, "and stays as it ended");
}

/// The list drops the version between two requests of a subagent: it ends there, and what it says
/// is meant for the chat's model, which can only start another.
#[test]
fn a_version_that_goes_while_a_subagent_works_ends_it() {
    let versions = Arc::new(std::sync::OnceLock::<claude_switch_agent::config::Versions>::new());
    let theirs = versions.clone();
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        let calls = body["input"].to_string().contains("function_call_output");
        if is_chat(&body) && !calls {
            task("t0", json!({"description": "Look", "prompt": "Find it", "model": "gpt-6.2-sol-fast"}))
        } else if body["input"].to_string().contains("You are a subagent") {
            theirs.get().unwrap().set(Vec::new());
            fake::responses_turn(
                &[],
                &[fake::Call("r", "Read", json!({"file_path": "missing.txt"}))],
                Tokens::default(),
            )
        } else {
            ok()
        }
    });
    let config = config(&model, "gpt-6.2-sol");
    versions.set(config.versions.clone()).unwrap();
    let (session, rx) = open(config);
    let said = format!("{:?}", finish(&session, &rx, "Go"));
    assert_eq!(others(&model).len(), 1);
    assert!(said.contains("Start a new subagent") && !said.contains("Choose another model"), "{said}");
}

/// A step without a model is not fast in a fast chat, also when its run goes on later; one that
/// names a version is.
#[test]
fn a_fast_chats_workflow_agents_run_at_normal_speed_unless_a_step_names_a_version() {
    let plan = json!({"steps": [
        {"id": "named", "agent": {"prompt": "Check named", "model": "gpt-6.2-sol-fast"}},
        {"id": "plain", "agent": {"prompt": "Check plain"}}
    ]});
    let chat = Mutex::new(std::collections::VecDeque::from(vec![
        workflow("w0", json!({"help": true})),
        workflow("w1", json!({"plan": plan, "dry_run": true})),
        workflow("w2", json!({"plan": plan})),
    ]));
    let refused = Mutex::new(false);
    let model = FakeModel::start_dynamic(move |request| {
        let body = request.json();
        if is_chat(&body) {
            return chat.lock().unwrap().pop_front().unwrap_or_else(ok);
        }
        if body["input"].to_string().contains("Check plain") && !std::mem::replace(&mut *refused.lock().unwrap(), true)
        {
            let error = json!({"error": {"type": "invalid_request_error", "message": "not now"}});
            return Reply::status_with(400, &[("x-should-retry", "false")], error);
        }
        ok()
    });
    let (session, rx) = open(config(&model, FAST));
    let events = finish(&session, &rx, "Go");
    let results: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::ToolResult { output, .. } => Some(output.as_str()),
            _ => None,
        })
        .collect();
    let help = results[0];
    assert!(help.contains("Left out: this chat's model at normal speed."), "{help}");
    assert!(help.contains("Leave model and effort out for this chat's model at normal speed"), "{help}");
    assert!(help.contains("gpt-6.2-sol-fast (2x speed, increased usage)"), "{help}");
    assert!(help.contains("only when the user or an agent file asks for that speed"), "{help}");
    assert!(results[1].contains("Step plain: 1 agent on this chat's model at normal speed, about"), "{}", results[1]);
    let flow = session.workflows().remove(0);
    session.resume_workflow(&flow.id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while others(&model).len() < 3 || session.workflows()[0].state != claude_switch_agent::workflows::FlowState::Done {
        assert!(Instant::now() < deadline, "{:?}", session.workflows());
        let _ = rx.recv_timeout(Duration::from_millis(50));
        session.drain();
    }
    let sent = others(&model);
    let tiers: Vec<_> = sent.iter().map(tier).collect();
    assert_eq!(tiers, [Some("priority"), None, None], "the last is the one asked again");
}

/// The chat was opened before the list was first read with its versions: once it is, they can be
/// asked for by name there too.
#[test]
fn a_version_read_after_the_chat_opened_can_be_named() {
    let ask = json!({"description": "Look", "prompt": "Find it", "model": "gpt-6.2-sol-fast"});
    let plan = json!({"steps": [{"id": "one", "agent": {"prompt": "Check", "model": "gpt-6.2-sol-ultrafast"}}]});
    let (model, _) = scripted(vec![task("t0", ask), workflow("w0", json!({"plan": plan})), ok()]);
    let mut config = config(&model, "gpt-6.2-sol");
    let versions = config.versions.list();
    config.versions = Default::default();
    config.subagent_models = vec!["gpt-6.2-sol".into(), "gpt-6-luna".into()];
    let (session, rx) = open(config);
    session.set_versions(versions);
    let said = format!("{:?}", finish(&session, &rx, "Go"));
    let sent = others(&model);
    assert_eq!(sent.iter().map(tier).collect::<Vec<_>>(), [Some("priority"), Some("ultrafast")], "{said}");
}

/// What a fast answer cost is not known, so the total read back from the file is not complete.
#[test]
fn a_reopened_chats_cost_is_incomplete_after_a_fast_answer() {
    let spent = || fake::responses_turn(&["Done."], &[], Tokens { input: 1_000, output: 100, ..Tokens::default() });
    let model = FakeModel::start_dynamic(move |_| spent());
    let dir = Scratch::new();
    let file = dir.0.join("chat.jsonl");
    let mut config = config(&model, "gpt-5");
    config.cwd = dir.0.clone();
    config.subagent_models = vec!["gpt-5".into()];
    let fast = "gpt-5?service_tier=priority";
    config.versions = claude_switch_agent::config::Versions::new(vec![claude_switch_core::config::ModelVersion {
        id: fast.into(),
        name: "gpt-5-fast".into(),
        note: None,
    }]);
    let run = |chosen: &str, prompt: Option<&str>| {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let wake: claude_switch_agent::Wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let mut config = config.clone();
        config.model = chosen.into();
        let session = Session::open_file("s", config, &file, wake).unwrap();
        if let Some(prompt) = prompt {
            finish(&session, &rx, prompt);
        }
        session.recorded_cost()
    };
    let (priced, known) = run("gpt-5", Some("One"));
    assert!(priced > 0 && known == Some(true), "{priced} {known:?}");
    assert_eq!(run(fast, Some("Two")), (priced, Some(false)), "while it is open");
    assert_eq!(run("gpt-5", None), (priced, Some(false)), "after a restart");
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
