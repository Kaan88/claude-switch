use super::*;
use claude_switch_agent::Prompt;

const TURN: &str = "x-codex-turn-state";
const HEADERS: [&str; 3] = ["session-id", "thread-id", "x-client-request-id"];

pub(super) fn account(model: &FakeModel) -> Arc<Signed> {
    account_named(model, "fixture")
}

fn account_named(model: &FakeModel, registration: &str) -> Arc<Signed> {
    Signed::new(
        Grant {
            client_id: registration.into(),
            access: "fixture-access".into(),
            refresh: "fixture-refresh".into(),
            id_token: None,
            expires_at: i64::MAX,
            scope: PLAN.into(),
            email: None,
        },
        format!("{}/oauth/token", model.url),
        |_| {},
    )
}

pub(super) fn ok() -> Reply {
    fake::responses_turn(&["Done."], &[], Tokens::default())
}

fn reply(reply: Reply, tag: &str, turn: &str, reasoning: bool) -> Reply {
    let Reply::Sse(chunks) = reply else { unreachable!() };
    let mut body = String::new();
    for (_, chunk) in chunks {
        if reasoning && chunk.contains("response.created") {
            body.push_str(&chunk.replace("\"model\":\"fake\"", "\"model\":\"gpt-6\""));
            body.push_str("data: ");
            body.push_str(&json!({"type":"response.output_item.done", "sequence_number":2, "output_index":0,
                "item":{"type":"reasoning","id":"rs_fixture","summary":[{"type":"summary_text","text":"fixture-summary"}],"encrypted_content":"opaque-reasoning-fixture"}}).to_string());
            body.push_str("\n\n");
        } else {
            body.push_str(&chunk.replace("msg_1", tag).replace("\"model\":\"fake\"", "\"model\":\"gpt-6\""));
        }
    }
    Reply::Status { status: 200, headers: vec![(TURN.into(), turn.into())], body }
}

pub(super) struct Scratch(pub(super) std::path::PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("switch-responses-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn signed_prefix_and_routing_survive_tools_two_turns_and_a_restart() {
    let first_token = uuid::Uuid::new_v4().to_string();
    let read =
        |id, name| fake::responses_turn(&[], &[fake::Call(id, "Read", json!({"file_path":name}))], Tokens::default());
    let model = FakeModel::start(vec![
        reply(read("call_first", "first.txt"), "msg_first", &first_token, true),
        reply(read("call_second", "second.txt"), "msg_second", "different-header", false),
        reply(ok(), "msg_third", "ignored-header", false),
        reply(ok(), "msg_fourth", "fresh-turn-header", false),
        reply(ok(), "msg_fifth", "reopened-turn-header", false),
        ok(),
        ok(),
        ok(),
    ]);
    let dir = Scratch::new();
    for file in ["first.txt", "second.txt"] {
        std::fs::write(dir.0.join(file), "Fixture contents.").unwrap();
    }
    let file = dir.0.join("private-project.jsonl");
    let id = "fixture-project-local-identity";
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new(""), "gpt-6");
    config.cwd = dir.0.clone();
    config.claude_home = None;
    config.system_prompt = "Stable fixture prompt.\r\nSecond line.".into();
    config.tools_only = Some(vec!["Read".into()]);
    config.signed = Some(account(&model));

    let session = Session::open_file(id, config.clone(), &file, wake.clone()).unwrap();
    let picture = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a4tcAAAAASUVORK5CYII=";
    send_turn(
        &session,
        &rx,
        Prompt { text: "Read the fixture.".into(), pictures: vec![("image/png".into(), picture.into())] },
    );
    send_turn(&session, &rx, "Second turn.");
    drop(session);
    // A fresh provider and auth handle simulate application restart with the same native record.
    config.signed = Some(account(&model));
    let session = Session::open_file(id, config.clone(), &file, wake.clone()).unwrap();
    send_turn(&session, &rx, "Third turn.");

    let mut different = config.clone();
    different.model = "gpt-6.2-sol".into();
    let session = session.reopen_file(different, wake.clone(), None).unwrap();
    send_turn(&session, &rx, "Another model.");
    let session = session.reopen_file(config.clone(), wake, None).unwrap();
    session.compact("The fixture files were read.", session.version()).unwrap();
    send_turn(&session, &rx, "After compaction.");
    let (side, rx) = signed_session(&model, config.signed.unwrap(), "Independent session.");
    send_turn(&side, &rx, "Side question.");

    let history = std::fs::read_to_string(file).unwrap();
    assert!(!history.contains(&first_token), "turn state reached the history");
    let requests = model.model_requests();
    let bodies: Vec<_> = requests.iter().map(|r| r.json()).collect();
    let key = bodies[0]["prompt_cache_key"].as_str().unwrap();
    assert!(!key.contains(id) && !key.contains("project") && key.len() >= 32);
    // Only the sixth request uses a different model. Task advertises
    // that model by name. Every other byte of the tool list must match.
    let tools = bodies[0]["tools"].to_string();
    let switched = tools.replace("gpt-6", "gpt-6.2-sol");
    assert_ne!(tools, switched);
    for (i, (request, body)) in requests.iter().zip(&bodies).take(7).enumerate() {
        for header in HEADERS {
            assert_eq!(request.header(header), Some(key));
        }
        assert_eq!(body["prompt_cache_key"], key);
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["input"][0], bodies[0]["input"][0]);
        assert_eq!(&body["tools"].to_string(), if i == 5 { &switched } else { &tools });
        assert!(request.header("originator").is_none());
    }
    assert_ne!(bodies[7]["prompt_cache_key"], key);
    for (i, request) in requests.iter().enumerate() {
        let expected = if i == 1 || i == 2 { Some(first_token.as_str()) } else { None };
        assert!(request.header(TURN) == expected, "incorrect routing lifetime on request {i}");
    }
    for pair in bodies[..5].windows(2) {
        let prior = pair[0]["input"].as_array().unwrap();
        let next = pair[1]["input"].as_array().unwrap();
        assert!(next.len() > prior.len());
        assert_eq!(serde_json::to_vec(prior).unwrap(), serde_json::to_vec(&next[..prior.len()]).unwrap());
    }
    let first = bodies[0]["input"].as_array().unwrap();
    assert!(first[1]["content"].as_array().unwrap().iter().any(|block| block["type"] == "input_image"));
    let last = bodies[4]["input"].as_array().unwrap();
    for kind in ["reasoning", "function_call", "function_call_output"] {
        assert!(last.iter().any(|item| item["type"] == kind), "missing {kind}");
    }
}

#[test]
fn routing_refusal_is_retried_once_and_remembered_per_endpoint() {
    for param in ["headers.thread-id", "prompt_cache_key", "include", "tool_choice"] {
        let first = FakeModel::start(vec![
            Reply::status(400, json!({"error":{"param":param,"code":"unsupported_parameter"}})),
            ok(),
            ok(),
            ok(),
        ]);
        let signed = account(&first);
        let (session, rx) = signed_session(&first, signed.clone(), "Same system.");
        send_turn(&session, &rx, "First.");
        send_turn(&session, &rx, "Second.");
        let (next, rx) = signed_session(&first, signed.clone(), "Another session.");
        send_turn(&next, &rx, "Third.");
        let other = FakeModel::start(vec![ok()]);
        let (other_session, rx) = signed_session(&other, signed, "Other endpoint.");
        send_turn(&other_session, &rx, "Try routing here.");

        let requests = first.model_requests();
        assert_eq!(requests.len(), 4);
        assert!(requests[0].header("thread-id").is_some());
        assert_eq!(requests[0].json()["input"], requests[1].json()["input"]);
        for request in &requests[1..] {
            for header in HEADERS.into_iter().chain([TURN]) {
                assert!(request.header(header).is_none());
            }
            let body = request.json();
            for field in ["include", "tool_choice", "prompt_cache_key"] {
                assert!(body.get(field).is_none());
            }
        }
        assert!(other.model_requests()[0].header("thread-id").is_some());
    }
}

#[test]
fn a_routing_token_echo_is_removed_from_http_errors() {
    let token = uuid::Uuid::new_v4().to_string();
    let model = FakeModel::start(vec![Reply::status_with(
        400,
        &[(TURN, &token)],
        json!({"error":{"param":"other","message":format!("Invalid request: {token}")}}),
    )]);
    let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new(""), "gpt-6");
    config.signed = Some(account(&model));
    let why = claude_switch_agent::probe::complete(&config, "Test.", "Hello.").unwrap_err();
    assert!(!why.contains(&token), "an error exposed the routing token");
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn standalone_requests_do_not_share_a_conversation_cache_id() {
    let model = FakeModel::start(vec![ok(), ok()]);
    let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new(""), "gpt-6");
    config.signed = Some(account(&model));
    for ask in ["First side question.", "Second side question."] {
        claude_switch_agent::probe::complete(&config, "Test.", ask).unwrap();
    }
    let wire = model.model_requests();
    let first = wire[0].json();
    let second = wire[1].json();
    assert!(first["prompt_cache_key"].is_string() && second["prompt_cache_key"].is_string());
    assert_ne!(first["prompt_cache_key"], second["prompt_cache_key"]);
}

#[test]
fn reasoning_stays_with_its_endpoint_and_registration() {
    let a = FakeModel::start(vec![
        reply(ok(), "msg_original", "", true),
        reply(ok(), "msg_other_account", "", false),
        reply(ok(), "msg_return", "", false),
    ]);
    let b = FakeModel::start(vec![reply(ok(), "msg_other_endpoint", "", false)]);
    let dir = Scratch::new();
    let file = dir.0.join("reasoning.jsonl");
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Responses, format!("{}/v1", a.url), Secret::new(""), "gpt-6");
    config.cwd = dir.0.clone();
    config.system_prompt = "Fixture prompt.".into();
    config.signed = Some(account(&a));
    let session = Session::open_file("reasoning-test", config.clone(), &file, wake.clone()).unwrap();
    send_turn(&session, &rx, "Begin.");
    let mut other = config.clone();
    other.base_url = format!("{}/v1", b.url);
    other.signed = None;
    other.api_key = Secret::new("fixture-key");
    let session = session.reopen_file(other, wake.clone(), None).unwrap();
    send_turn(&session, &rx, "Other endpoint.");
    let mut other = config.clone();
    other.signed = Some(account_named(&a, "different-registration"));
    let session = session.reopen_file(other, wake.clone(), None).unwrap();
    send_turn(&session, &rx, "Other registration.");
    config.signed = Some(account(&a));
    let session = session.reopen_file(config, wake, None).unwrap();
    send_turn(&session, &rx, "Back on the original registration.");
    let sent = a.model_requests();
    let other = b.model_requests();
    for request in [&other[0], &sent[1]] {
        let wire = request.json()["input"].to_string();
        assert!(!wire.contains("opaque-reasoning-fixture") && !wire.contains("fixture-summary"));
        assert!(wire.contains("Done."));
    }
    assert!(sent[2].json()["input"].to_string().contains("opaque-reasoning-fixture"));
}

#[test]
fn a_replaced_api_key_keeps_the_identity_and_strips_reasoning_after_one_refusal() {
    for refusal in [
        Reply::status(400, json!({"error":{"code":"invalid_encrypted_content"}})),
        Reply::status(422, json!({"error":{"message":"The encrypted content could not be verified."}})),
        Reply::Status {
            status: 200,
            headers: vec![("x-request-id".into(), "req_fixture".into())],
            body: "data: {\"type\":\"error\",\"error\":{\"code\":\"invalid_encrypted_content\"}}\n\n".into(),
        },
    ] {
        let model = FakeModel::start(vec![
            reply(ok(), "msg_before_rotation", "", true),
            refusal,
            reply(ok(), "msg_retried", "", false),
            reply(ok(), "msg_later", "", false),
        ]);
        let dir = Scratch::new();
        let file = dir.0.join("rotation.jsonl");
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let wake = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let old = uuid::Uuid::new_v4().to_string();
        let new = uuid::Uuid::new_v4().to_string();
        let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new(&old), "gpt-6");
        config.cwd = dir.0.clone();
        config.system_prompt = "Fixture prompt.".into();
        let before = claude_switch_agent::provider::build(&config).unwrap().provider.get_name().to_owned();
        let session = Session::open_file("rotation", config.clone(), &file, wake.clone()).unwrap();
        send_turn(&session, &rx, "Begin.");
        config.api_key = Secret::new(&new);
        let after = claude_switch_agent::provider::build(&config).unwrap().provider.get_name().to_owned();
        assert_eq!(before, after);
        let session = session.reopen_file(config.clone(), wake.clone(), None).unwrap();
        send_turn(&session, &rx, "After rotation.");
        let session = session.reopen_file(config, wake, None).unwrap();
        send_turn(&session, &rx, "Later turn.");
        let requests = model.model_requests();
        assert_eq!(requests.len(), 4);
        assert!(requests[1].json()["input"].to_string().contains("opaque-reasoning-fixture"));
        for request in &requests[2..] {
            let input = request.json()["input"].to_string();
            assert!(!input.contains("opaque-reasoning-fixture") && !input.contains("fixture-summary"));
            assert!(input.contains("Done."));
        }
        let saved = std::fs::read_to_string(file).unwrap();
        assert!(saved.contains(&before));
        assert!(!saved.contains(&old) && !saved.contains(&new), "a credential reached the transcript");
    }
}
