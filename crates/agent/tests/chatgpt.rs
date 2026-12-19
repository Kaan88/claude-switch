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
use claude_switch_agent::{Config, Event, Format, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use serde_json::json;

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
    assert!(redirect.starts_with("http://127.0.0.1:"), "{redirect}");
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

    let model = FakeModel::start(vec![fake::responses_turn(&["Hi."], &[], Tokens::default())]);
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    let mut config = Config::new(Format::Responses, format!("{}/v1", model.url), Secret::new(""), "gpt-6");
    config.system_prompt = "Test.".into();
    config.claude_home = None;
    config.signed = Some(signed);
    let s = Session::open("s", config, Conversation::empty(), wake).unwrap();
    s.send("Hello");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    while !events.iter().any(|e| matches!(e, Event::Idle(_))) {
        assert!(Instant::now() < deadline, "{events:?}");
        let _ = rx.recv_timeout(Duration::from_millis(50));
        events.extend(s.drain());
    }
    assert_eq!(model.model_requests()[0].header("authorization"), Some("Bearer at-2"));
}
