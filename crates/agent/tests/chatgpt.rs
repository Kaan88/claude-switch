//! M4 A9: ChatGPT sign-in against a scripted sign-in server: the first sign-in registers Switch,
//! the browser's return is checked against the state, the code is exchanged with PKCE, the access
//! token is refreshed before it ends (the refresh token kept when none comes back), and a
//! Responses session sends the signed-in token.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use claude_switch_agent::chatgpt::{self, Endpoints, Grant, Signed};
use claude_switch_agent::fake::{self, FakeModel, Reply, Tokens};
use claude_switch_agent::{Config, End, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

/// The check the user runs against the real service, here against the scripted server.
#[allow(dead_code)]
#[path = "../examples/chatgpt_signin.rs"]
mod signin;

#[path = "chatgpt/speed.rs"]
mod speed;
#[path = "chatgpt/transport.rs"]
mod transport;

fn param(url: &str, key: &str) -> Option<String> {
    url::Url::parse(url).ok()?.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
}

/// What the browser does when OpenAI sends it back: a GET to the loopback address.
fn browser(target: &str) -> String {
    let url = url::Url::parse(target).unwrap();
    let mut s = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap())).unwrap();
    let path = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    write!(s, "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

fn jwt(claims: serde_json::Value) -> String {
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

fn tokens(access: &str, refresh: Option<&str>, nonce: &str, expires_in: i64) -> Reply {
    let mut body = json!({"access_token": access, "id_token": jwt(json!({"nonce": nonce, "email": "kaan@example.com"})),
                          "expires_in": expires_in, "scope": "openid offline_access chatgpt.tokens.use.direct"});
    if let Some(r) = refresh {
        body["refresh_token"] = json!(r);
    }
    Reply::status(200, body)
}

#[test]
fn a_long_encoded_hint_does_not_break_the_browser_address() {
    let endpoints = Endpoints {
        authorize: "https://auth.example/oauth/authorize".into(),
        token: "https://auth.example/token".into(),
        revoke: None,
    };
    let mut pending = chatgpt::begin(&endpoints, Some("app_returning"), &chatgpt::new_host_id()).unwrap();
    let before = pending.url().to_owned();
    pending.hint(&"/".repeat(800));
    assert!(pending.url() == before);
    pending.hint("short.id.token");
    assert_eq!(param(pending.url(), "id_token_hint").as_deref(), Some("short.id.token"));
}

#[test]
fn a_first_sign_in_registers_checks_the_state_and_exchanges_the_code() {
    let server = FakeModel::start(Vec::new());
    let endpoints = Endpoints {
        authorize: "https://auth.example/oauth/authorize".into(),
        token: format!("{}/oauth/token", server.url),
        revoke: None,
    };
    let pending = chatgpt::begin(&endpoints, None, "urn:uuid:11111111-2222-3333-4444-555555555555").unwrap();
    let url = pending.url().to_owned();
    assert_eq!(param(&url, "client_id").as_deref(), Some(chatgpt::DYNAMIC));
    assert_eq!(param(&url, "agent_name_hint").as_deref(), Some("Claude Switch"));
    assert_eq!(param(&url, "code_challenge_method").as_deref(), Some("S256"));
    assert_eq!(param(&url, "resource").as_deref(), Some(chatgpt::API));
    assert!(param(&url, "scope").unwrap().split(' ').any(|s| s == chatgpt::PLAN_SCOPE));
    let redirect = param(&url, "redirect_uri").unwrap();
    assert!(redirect.starts_with("http://127.0.0.1:") && redirect.ends_with("/auth/callback"), "{redirect}");
    let (state, nonce) = (param(&url, "state").unwrap(), param(&url, "nonce").unwrap());
    server.push(tokens("at-1", Some("rt-1"), &nonce, 3600));
    let browse = std::thread::spawn(move || {
        let wrong = browser(&format!("{redirect}?code=x&state=not-it&client_id=app_1"));
        let right = browser(&format!("{redirect}?code=the-code&state={state}&client_id=app_1"));
        (wrong, right)
    });
    let grant = pending.finish(Duration::from_secs(10)).unwrap();
    let (wrong, right) = browse.join().unwrap();
    assert!(wrong.contains("did not finish") && right.contains("Signed in"));
    assert_eq!((grant.client_id.as_str(), grant.access.as_str(), grant.refresh.as_str()), ("app_1", "at-1", "rt-1"));
    assert!(grant.uses_plan());
    assert_eq!(grant.email.as_deref(), Some("kaan@example.com"));
    let sent = String::from_utf8(server.model_requests()[0].body.clone()).unwrap();
    for part in ["grant_type=authorization_code", "client_id=app_1", "code=the-code", "code_verifier="] {
        assert!(sent.contains(part), "{part}: {sent}");
    }
}

#[test]
fn a_token_that_ends_soon_is_refreshed_once_and_a_responses_session_sends_it() {
    let server = FakeModel::start(vec![tokens("at-2", None, &uuid::Uuid::new_v4().to_string(), 3600)]);
    let old = Grant {
        client_id: "app_1".into(),
        access: "at-1".into(),
        refresh: "rt-1".into(),
        id_token: None,
        expires_at: 0,
        scope: "chatgpt.tokens.use.direct".into(),
        email: None,
    };
    let saved: Arc<Mutex<Vec<Grant>>> = Arc::default();
    let keep = saved.clone();
    let signed = Signed::new(old, format!("{}/oauth/token", server.url), move |g| keep.lock().unwrap().push(g.clone()));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    assert_eq!(rt.block_on(signed.access()).unwrap(), "at-2");
    assert_eq!(rt.block_on(signed.access()).unwrap(), "at-2", "no second refresh while it is fresh");
    let kept = saved.lock().unwrap().clone();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].refresh, "rt-1", "kept when none comes back");
    let sent = String::from_utf8(server.model_requests()[0].body.clone()).unwrap();
    assert!(sent.contains("grant_type=refresh_token") && sent.contains("refresh_token=rt-1"), "{sent}");

    let model = FakeModel::start(vec![
        fake::responses_turn(&["Hi."], &[], Tokens::default()),
        fake::responses_turn(&["Bye."], &[], Tokens::default()),
    ]);
    let system = "A stable prompt.\r\nTabs\tand Unicode K.";
    let (session, rx) = signed_session(&model, signed, system);
    send_turn(&session, &rx, "Hello");
    send_turn(&session, &rx, "Goodbye");

    let requests = model.model_requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.header("authorization"), Some("Bearer at-2"));
        let body = request.json();
        assert!(body.get("instructions").is_none());
        assert_eq!(
            body["input"][0],
            json!({
                "type": "message", "role": "developer", "content": [{"type": "input_text", "text": system}]
            })
        );
    }
    let first = requests[0].json();
    let second = requests[1].json();
    assert_eq!(first["input"][1], second["input"][1]);
    assert_eq!(second["input"][2]["content"][0]["text"], "Hi.");
    assert_eq!(second["input"][3]["content"][0]["text"], "Goodbye");
    // Hello, its note of the date and branch, the answer, Goodbye and its answer: one note, since
    // the day and the branch did not change.
    assert_eq!(session.conversation().messages().len(), 5);
    assert!(!session.conversation().messages().iter().any(|m| m.as_concat_text().contains(system)));
}

/// The sign-in's own client keeps the rule of every other: a token server that answers a refresh
/// with a redirect to another address does not have the refresh token delivered there. One
/// inside its own address is followed.
#[test]
fn a_token_server_cannot_redirect_a_refresh_to_another_address() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let old = || Grant {
        client_id: "app_1".into(),
        access: "at-1".into(),
        refresh: "rt-1".into(),
        id_token: None,
        expires_at: 0,
        scope: "chatgpt.tokens.use.direct".into(),
        email: None,
    };
    for status in [307, 308] {
        let other = FakeModel::start(vec![]);
        let to = format!("{}/oauth/token", other.url);
        let server = FakeModel::start(vec![Reply::status_with(status, &[("location", &to)], json!({}))]);
        let signed = Signed::new(old(), format!("{}/oauth/token", server.url), |_| {});
        assert!(rt.block_on(signed.access()).is_err(), "{status} is no token");
        assert_eq!(server.model_requests().len(), 1, "{status}: asked once");
        assert!(other.requests().is_empty(), "{status}: the refresh token reached another address");
    }
    let server = FakeModel::start(vec![
        Reply::status_with(307, &[("location", "/oauth/token/renewed")], json!({})),
        tokens("at-2", None, &uuid::Uuid::new_v4().to_string(), 3600),
    ]);
    let signed = Signed::new(old(), format!("{}/oauth/token", server.url), |_| {});
    assert_eq!(rt.block_on(signed.access()).unwrap(), "at-2", "inside its own address: followed");
    let paths: Vec<_> = server.model_requests().iter().map(|r| r.path.clone()).collect();
    assert_eq!(paths, ["/oauth/token", "/oauth/token/renewed"]);
}

fn signed_session(model: &FakeModel, signed: Arc<Signed>, system: &str) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new(""), "gpt-6");
    config.system_prompt = system.into();
    config.claude_home = None;
    config.signed = Some(signed);
    (Session::open("s", config, Conversation::empty(), wake).unwrap(), rx)
}

fn send_turn(session: &Session, rx: &mpsc::Receiver<()>, prompt: impl Into<claude_switch_agent::Prompt>) {
    session.send(prompt);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    while !events.iter().any(|e| matches!(e, Event::Idle(_))) {
        assert!(Instant::now() < deadline, "{events:?}");
        let _ = rx.recv_timeout(Duration::from_millis(50));
        events.extend(session.drain());
    }
    assert!(events.iter().any(|e| matches!(e, Event::Idle(End::Done))), "{events:?}");
}

#[test]
fn a_developer_role_rejection_falls_back_once_for_this_session() {
    let reply = || fake::responses_turn(&["OK"], &[], Tokens::default());
    let model = FakeModel::start(vec![
        Reply::status(
            400,
            json!({"error": {
                "param": "input[0].role", "message": "Unsupported value: developer"
            }}),
        ),
        reply(),
        reply(),
        reply(),
    ]);
    let signed = Signed::new(
        Grant {
            client_id: "app_1".into(),
            access: "at-1".into(),
            refresh: "rt-1".into(),
            id_token: None,
            expires_at: i64::MAX,
            scope: PLAN.into(),
            email: None,
        },
        format!("{}/oauth/token", model.url),
        |_| {},
    );
    let system = "The same prompt in both forms.\n";
    let (session, rx) = signed_session(&model, signed.clone(), system);
    send_turn(&session, &rx, "First");
    send_turn(&session, &rx, "Second");
    let (another, rx) = signed_session(&model, signed, system);
    send_turn(&another, &rx, "Fresh session");

    let requests: Vec<_> = model.model_requests().iter().map(|r| r.json()).collect();
    assert_eq!(requests.len(), 4);
    for i in [0, 3] {
        assert_eq!(requests[i]["input"][0]["role"], "developer");
        assert_eq!(requests[i]["input"][0]["content"][0]["text"], system);
        assert!(requests[i].get("instructions").is_none());
    }
    for i in [1, 2] {
        assert_eq!(requests[i]["instructions"], system);
        assert_eq!(requests[i]["input"][0]["role"], "user");
    }
    assert_eq!(requests[0]["input"][1], requests[1]["input"][0]);
    assert_eq!(requests[2]["input"][2]["content"][0]["text"], "Second");
}

#[test]
fn a_responses_endpoint_with_an_api_key_still_uses_instructions() {
    let model = FakeModel::start(vec![fake::responses_turn(&["OK"], &[], Tokens::default())]);
    let config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new("test-key"), "gpt-6");
    claude_switch_agent::probe::complete(&config, "Test.", "Hello").unwrap();
    let body = model.model_requests()[0].json();
    assert_eq!(body["instructions"], "Test.");
    assert_eq!(body["input"][0]["role"], "user");
}

#[test]
fn signing_in_again_keeps_the_client_id_and_refuses_another() {
    let endpoints =
        Endpoints { authorize: "https://a.example/x".into(), token: "https://a.invalid".into(), revoke: None };
    let back = chatgpt::Return { port: 0, localhost: true };
    let pending = chatgpt::begin_at(&endpoints, Some("app_1"), &chatgpt::new_host_id(), back).unwrap();
    let url = pending.url().to_owned();
    assert_eq!(param(&url, "client_id").as_deref(), Some("app_1"));
    assert_eq!(param(&url, "agent_name_hint"), None);
    let redirect = param(&url, "redirect_uri").unwrap();
    assert!(redirect.starts_with("http://localhost:"), "{redirect}");
    let (redirect, state) = (redirect.replace("localhost", "127.0.0.1"), param(&url, "state").unwrap());
    let browse = std::thread::spawn(move || browser(&format!("{redirect}?code=c&state={state}&client_id=app_2")));
    let why = pending.finish(Duration::from_secs(10)).unwrap_err();
    browse.join().unwrap();
    assert!(why.contains("another registration"), "{why}");
}

/// Runs the check against a scripted server; `replies` answer the requests after the code's exchange.
fn check(scope: &'static str, cache_only: bool, max_input: u64, replies: Vec<Reply>) -> (usize, String, Vec<String>) {
    check_until(scope, cache_only, max_input, replies, |_| false)
}

fn check_until(
    scope: &'static str,
    cache_only: bool,
    max_input: u64,
    replies: Vec<Reply>,
    interrupted: impl Fn(&FakeModel) -> bool,
) -> (usize, String, Vec<String>) {
    let server = Arc::new(FakeModel::start(Vec::new()));
    let at = |path: &str| format!("{}{path}", server.url);
    server.set_page(
        "/.well-known/openid-configuration",
        json!({"authorization_endpoint": at("/authorize"), "token_endpoint": at("/oauth/token"),
               "revocation_endpoint": at("/oauth/revoke")}),
    );
    server.set_models(
        200,
        json!({"models": [{"slug": "hidden-one", "visibility": "hide"}, {"slug": "gpt-6.2-sol", "visibility": "list"}]}),
    );
    let replies = Mutex::new(replies);
    let behind = server.clone();
    let open = move |url: &str| {
        let (state, nonce) = (param(url, "state").unwrap(), param(url, "nonce").unwrap());
        let mut first = tokens("at-secret-1", Some("rt-secret-1"), &nonce, 3600);
        if let Reply::Status { body, .. } = &mut first {
            *body = body.replace("openid offline_access chatgpt.tokens.use.direct", scope);
        }
        behind.push(first);
        for r in replies.lock().unwrap().drain(..) {
            behind.push(r);
        }
        let back = format!("{}?code=the-code&state={state}&client_id=app_1", param(url, "redirect_uri").unwrap());
        std::thread::spawn(move || browser(&back));
        Ok(())
    };
    let options = signin::Options {
        issuer: server.url.clone(),
        api: at("/v1"),
        model: None,
        back: chatgpt::Return::default(),
        pause: Duration::ZERO,
        max_input,
        cache_only,
        open: Box::new(open),
    };
    let mut out = Vec::new();
    let failed = signin::run_until(&options, &mut out, || interrupted(&server));
    let out = String::from_utf8(out).unwrap();
    for secret in ["at-secret", "rt-secret", "the-code", "kaan@example.com", "e30.", "code_challenge=", "server-echo"] {
        assert!(!out.contains(secret), "the check exposed a value that belongs only on the wire");
    }
    let sent = server.model_requests();
    let paths = sent.iter().map(|r| format!("{} {}", r.path, r.header("authorization").unwrap_or("-"))).collect();
    let revoked = sent.iter().find(|r| r.path == "/oauth/revoke").unwrap();
    let newest =
        if sent.iter().take_while(|r| r.path != "/oauth/revoke").filter(|r| r.path == "/oauth/token").count() > 1 {
            "rt-secret-2"
        } else {
            "rt-secret-1"
        };
    assert!(url::form_urlencoded::parse(&revoked.body).any(|(k, v)| k == "token" && v == newest));
    if !interrupted(&server) {
        let dead = String::from_utf8(sent.last().unwrap().body.clone()).unwrap();
        assert!(dead.contains("grant_type=refresh_token"), "the final request did not verify revocation");
    }
    for r in sent.iter().filter(|r| r.path == "/v1/responses") {
        let body = r.json();
        if let Some(tools) = body["tools"].as_array() {
            assert!(tools.iter().all(|t| t["name"] == "Read"), "the check advertised more than Read");
        }
        assert_eq!((&body["store"], &body["stream"]), (&json!(false), &json!(true)));
        assert!(body["input"].is_array());
        // OpenAI's "Preview limitations" lists these as refused with a ChatGPT plan.
        for no in
            ["max_output_tokens", "metadata", "temperature", "top_p", "truncation", "user", "previous_response_id"]
        {
            assert!(body.get(no).is_none(), "{no}: {}", body[no]);
        }
    }
    (failed, out, paths)
}

const PLAN: &str = "openid offline_access resource.invoke chatgpt.tokens.use.direct";

fn refused() -> Reply {
    Reply::status(400, json!({"error": "invalid_grant"}))
}

#[test]
fn the_check_against_openai_ends_the_sign_in_also_after_a_failed_turn() {
    // The scripted model cannot know the random word, so the first turn fails after the tool ran.
    let read = fake::Call("call_1", "Read", json!({"file_path": "note.txt"}));
    let used = Tokens { input: 2000, output: 5, cache_read: 1500, ..Tokens::default() };
    let replies = vec![
        fake::responses_turn(&[], &[read], used),
        fake::responses_turn(&["No idea."], &[], used),
        tokens("at-secret-2", Some("rt-secret-2"), &uuid::Uuid::new_v4().to_string(), 3600),
        fake::responses_turn(&["OK"], &[], Tokens::default()),
        Reply::status(200, json!({})),
        refused(),
    ];
    let (failed, out, sent) = check(PLAN, false, 40_000, replies);
    assert_eq!(failed, 1, "{out}");
    assert!(out.contains("1 listed"), "{out}");
    assert!(out.contains("the file was read but its word is not in the answer"), "{out}");
    assert!(out.contains("3000 cached + 1000 uncached"), "{out}");
    assert!(out.contains("ok      refresh after the sign-out"), "{out}");
    let expected = [
        "/oauth/token -",
        "/v1/responses Bearer at-secret-1",
        "/v1/responses Bearer at-secret-1",
        "/oauth/token -",
        "/v1/responses Bearer at-secret-2",
        "/oauth/revoke -",
        "/oauth/token -",
    ];
    assert_eq!(sent, expected);
}

#[test]
fn the_check_ends_a_sign_in_without_the_plan() {
    let (failed, out, sent) = check("openid", false, 0, vec![Reply::status(200, json!({})), refused()]);
    assert_eq!(failed, 1, "{out}");
    assert!(out.contains("failed  plan scope"), "{out}");
    assert_eq!(sent, ["/oauth/token -", "/oauth/revoke -", "/oauth/token -"]);
}

#[test]
fn cache_only_reports_real_native_calls_in_three_turns() {
    let used = Tokens { input: 14_000, cache_read: 13_000, ..Tokens::default() };
    let mut replies: Vec<_> = ["note.txt", "shelf.txt", "tray.txt"]
        .into_iter()
        .enumerate()
        .map(|(i, file)| {
            let id = format!("call_{i}");
            fake::responses_turn(&[], &[fake::Call(&id, "Read", json!({"file_path":file}))], used)
        })
        .collect();
    if let Reply::Sse(chunks) = &mut replies[0] {
        for (_, text) in chunks {
            *text = text.replace("\"cached_tokens\":13000", "\"cached_tokens\":null");
        }
    }
    replies.extend((0..3).map(|_| fake::responses_turn(&["OK"], &[], used)));
    replies.extend([Reply::status(200, json!({})), refused()]);
    let (failed, out, sent) = check(PLAN, true, 150_000, replies);
    assert_eq!(failed, 0, "{out}");
    assert_eq!(sent.len(), 1 + 6 + 2);
    assert!(out.contains("turn 1, model call 1: input 14000, cached missing"), "{out}");
    for call in 2..=4 {
        assert!(out.contains(&format!("turn 1, model call {call}: input 14000, cached 13000")), "{out}");
    }
    for turn in 2..=3 {
        assert!(out.contains(&format!("turn {turn}, model call 1: input 14000, cached 13000")), "{out}");
    }
    assert!(out.contains("84000 input tokens charged"), "{out}");
}

#[test]
fn the_native_cache_check_rechecks_the_budget_after_each_request() {
    let reply = fake::responses_turn(
        &[],
        &[fake::Call("call_budget", "Read", json!({"file_path":"note.txt"}))],
        Tokens { input: 40_000, ..Tokens::default() },
    );
    let (failed, out, sent) = check(PLAN, true, 40_000, vec![reply, Reply::status(200, json!({})), refused()]);
    assert_eq!(failed, 1, "{out}");
    assert!(out.contains("40000 input tokens charged"), "{out}");
    assert_eq!(sent.len(), 1 + 1 + 2);
}

#[test]
fn the_native_check_stops_when_input_usage_is_missing() {
    let mut reply = fake::responses_turn(
        &[],
        &[fake::Call("call_read", "Read", json!({"file_path":"note.txt"}))],
        Tokens::default(),
    );
    if let Reply::Sse(chunks) = &mut reply {
        for (_, line) in chunks {
            if line.contains("response.completed") {
                let mut event: serde_json::Value =
                    serde_json::from_str(line.trim().strip_prefix("data: ").unwrap()).unwrap();
                event["response"].as_object_mut().unwrap().remove("usage");
                *line = format!("data: {event}\n\n");
            }
        }
    }
    let (failed, out, sent) = check(PLAN, true, 150_000, vec![reply, Reply::status(200, json!({})), refused()]);
    assert_eq!(failed, 1, "{out}");
    assert!(out.contains("did not report input tokens"), "{out}");
    assert_eq!(sent.len(), 4);
}
#[test]
fn interrupt_stops_the_comparison_and_revokes_without_another_refresh() {
    let replies = vec![fake::responses_turn(&["OK"], &[], Tokens::default()), Reply::status(200, json!({}))];
    let (failed, out, sent) = check_until(PLAN, true, 150_000, replies, |server| {
        server.model_requests().iter().any(|r| r.path == "/v1/responses")
    });
    assert_ne!(failed, 0);
    assert!(out.contains("Interrupted.") && out.contains("ok      sign-out (revoke)"), "{out}");
    assert_eq!(sent.len(), 3);
    assert_eq!(sent.last().unwrap(), "/oauth/revoke -");
}

#[test]
fn interrupt_while_waiting_for_browser_approval_returns_without_exchanging() {
    let server = FakeModel::start(Vec::new());
    let endpoints = Endpoints {
        authorize: format!("{}/authorize", server.url),
        token: format!("{}/oauth/token", server.url),
        revoke: Some(format!("{}/oauth/revoke", server.url)),
    };
    let pending = chatgpt::begin(&endpoints, None, &chatgpt::new_host_id()).unwrap();
    let started = Instant::now();
    assert!(pending.finish_until(Duration::from_secs(10), || started.elapsed() >= Duration::from_millis(25)).is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(server.model_requests().is_empty());
}

#[test]
fn unrelated_bad_request_fails_the_check_even_when_revocation_succeeds() {
    for status in [400, 422] {
        let (failed, out, _) = check(
            PLAN,
            true,
            150_000,
            vec![
                Reply::status(status, json!({"error": {"param": "reasoning.effort", "message": "server-echo"}})),
                Reply::status(200, json!({})),
                refused(),
            ],
        );
        assert_eq!(failed, 1, "{out}");
        assert!(out.contains("failed  native cache check"), "{out}");
    }
}

#[test]
fn invalid_client_is_not_proof_of_revocation() {
    let (failed, out, _) = check(
        PLAN,
        true,
        0,
        vec![Reply::status(200, json!({})), Reply::status(400, json!({"error": "invalid_client"}))],
    );
    assert_eq!(failed, 1, "{out}");
    assert!(out.contains("failed  refresh after the sign-out"), "{out}");
}

#[test]
fn an_explicit_invalidation_message_is_proof_of_revocation() {
    let (_, out, _) = check(
        PLAN,
        true,
        0,
        vec![
            Reply::status(200, json!({})),
            Reply::status(
                401,
                json!({"error": {
                    "message": "Your refresh token has been invalidated. Please sign in again."
                }}),
            ),
        ],
    );
    assert!(out.contains("ok      refresh after the sign-out"), "{out}");
}

#[test]
fn zero_budget_blocks_native_turns_and_the_refresh_probe() {
    let (failed, out, sent) = check(PLAN, false, 0, vec![Reply::status(200, json!({})), refused()]);
    assert_eq!(failed, 1, "{out}");
    assert_eq!(sent, ["/oauth/token -", "/oauth/revoke -", "/oauth/token -"]);
}

#[test]
fn a_failed_provider_attempt_reserves_budget_before_its_retry() {
    let model = FakeModel::start(vec![Reply::status(500, json!({"error":{"message":"unavailable"}}))]);
    let signed = Signed::with_budget(
        Grant {
            client_id: "test".into(),
            access: "fake-access".into(),
            refresh: "fake-refresh".into(),
            id_token: None,
            expires_at: i64::MAX,
            scope: PLAN.into(),
            email: None,
        },
        format!("{}/oauth/token", model.url),
        |_| {},
        Some(Arc::new(chatgpt::InputBudget::new(700))),
    );
    let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new(""), "gpt-6");
    config.signed = Some(signed);
    let result = claude_switch_agent::probe::complete(&config, &"test ".repeat(125), "Hello");
    assert!(result.unwrap_err().contains("input budget"));
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn sign_out_retries_a_server_failure_but_does_not_claim_a_refusal_succeeded() {
    let grant = Grant {
        client_id: "app_selected".into(),
        access: "access".into(),
        refresh: "renewable".into(),
        id_token: None,
        expires_at: 0,
        scope: chatgpt::PLAN_SCOPE.into(),
        email: None,
    };
    let server = FakeModel::start(vec![
        Reply::status(503, json!({})),
        Reply::status(200, json!({})),
        Reply::status(400, json!({})),
    ]);
    let url = format!("{}/oauth/revoke", server.url);
    chatgpt::revoke(&url, &grant).unwrap();
    assert!(chatgpt::revoke(&url, &grant).is_err());
    let sent = server.requests();
    assert_eq!(sent.len(), 3);
    for request in sent {
        let body = std::str::from_utf8(&request.body).unwrap();
        for field in ["token=renewable", "token_type_hint=refresh_token", "client_id=app_selected"] {
            assert!(body.contains(field));
        }
    }
}
