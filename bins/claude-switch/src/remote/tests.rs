use std::net::Ipv4Addr;

use base64::{Engine, engine::general_purpose::STANDARD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};

use super::auth::{Access, unix_now};
use super::*;

const JWK_A: &[u8] = include_bytes!("fixtures/key-a.json");
const JWK_B: &[u8] = include_bytes!("fixtures/key-b.json");
const KEY_A: &str = include_str!("fixtures/key-a.test-private");
const KEY_B: &str = include_str!("fixtures/key-b.test-private");

fn settings(port: u16) -> Remote {
    Remote {
        port: port.to_string(),
        hostname: "switch.example.test".into(),
        team_domain: "team.cloudflareaccess.com".into(),
        audience: "switch-app".into(),
        emails: "Me@Example.test".into(),
        ..Remote::default()
    }
}

fn claims(endpoint: &Endpoint, exp: u64) -> Value {
    json!({
        "iss": endpoint.issuer, "aud": [endpoint.audience], "exp": exp, "nbf": unix_now() - 1,
        "email": "me@example.test",
    })
}

fn token(kid: &str, key: &str, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.into());
    let key = STANDARD.decode(key.trim()).unwrap();
    encode(&header, claims, &EncodingKey::from_rsa_der(&key)).unwrap()
}

#[test]
fn default_is_off_and_never_binds_and_errors_leave_the_port_available() {
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let mut service = Service::default();
    let mut settings = settings(port);
    assert!(!settings.enabled);
    assert_eq!(Remote::default().port, "47615");
    service.configure(&settings, true);
    assert!(service.server.is_none());
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    settings.enabled = true;
    service.configure(&settings, true);
    assert!(service.error.is_some());
    assert!(service.server.is_none());
    drop(probe);
    service.stop();
    service.configure(&settings, true);
    assert!(service.server.is_some());
    assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err());
    settings.enabled = false;
    service.configure(&settings, true);
    assert!(freed(port));

    settings.enabled = true;
    for port in ["0", "65536", "nope"] {
        settings.port = port.into();
        service.configure(&settings, true);
        assert!(service.error.is_some());
        assert!(service.server.is_none());
    }
}

#[test]
fn without_a_clear_list_of_readers_nothing_listens() {
    for emails in ["", " , ;", "me", "@example.test", "me@", "me@example", "a@b@example.test", "me@example.test, you"] {
        let mut settings = settings(47615);
        settings.emails = emails.into();
        assert!(Endpoint::read(&settings).unwrap_err().contains("email"), "{emails:?}");
        settings.enabled = true;
        let mut service = Service::default();
        service.configure(&settings, true);
        assert!(service.server.is_none() && service.error.is_some(), "{emails:?}");
    }
    let mut settings = settings(47615);
    settings.emails = " me@example.test,you@example.test;third@example.test ".into();
    assert_eq!(
        Endpoint::read(&settings).unwrap().readers,
        ["me@example.test", "you@example.test", "third@example.test"]
    );
}

/// The Access policy lets these people in, with a token Cloudflare signed for this application.
#[tokio::test]
async fn only_the_named_addresses_may_read() {
    let mut settings = settings(47615);
    settings.emails = "Me@Example.test, second@example.test".into();
    let endpoint = Endpoint::read(&settings).unwrap();
    let access = Access::fixture(&endpoint, &[JWK_A]);
    let exp = unix_now() + 120;
    let with = |email: Value| {
        let mut claims = claims(&endpoint, exp);
        claims["email"] = email;
        token("key-a", KEY_A, &claims)
    };
    for email in ["me@example.test", "ME@EXAMPLE.TEST", "second@example.test"] {
        assert_eq!(access.check(&with(json!(email))).await, Ok(exp), "{email}");
    }
    for email in [
        json!("other@example.test"),
        json!("me@example.test.evil.test"),
        json!("me@example.test, second@example.test"),
        json!(" me@example.test"),
        json!(""),
        Value::Null,
        json!(["me@example.test"]),
        json!({"email": "me@example.test"}),
    ] {
        assert!(access.check(&with(email.clone())).await == Err(auth::Denied::Refused), "{email}");
    }
    // A service token names a client instead of a person.
    let mut service = claims(&endpoint, exp);
    service.as_object_mut().unwrap().remove("email");
    service["common_name"] = json!("me@example.test");
    assert!(access.check(&token("key-a", KEY_A, &service)).await == Err(auth::Denied::Refused));
}

#[tokio::test]
async fn verifies_access_assertions_and_rotates_keys() {
    let endpoint = Endpoint::read(&settings(47615)).unwrap();
    let access = Access::fixture(&endpoint, &[JWK_A, JWK_B]);
    let now = unix_now();
    let good = claims(&endpoint, now + 120);
    assert_eq!(access.check(&token("key-a", KEY_A, &good)).await, Ok(now + 120));
    assert!(access.check(&token("key-a", KEY_B, &good)).await == Err(auth::Denied::Refused));
    for (field, value) in [
        ("iss", json!("https://other.cloudflareaccess.com")),
        ("iss", json!([endpoint.issuer])),
        ("aud", json!(["another-app"])),
        ("exp", json!(now - 20)),
        ("exp", json!(now)),
        ("nbf", json!(now + 120)),
        ("nbf", Value::Null),
    ] {
        let mut invalid = good.clone();
        invalid[field] = value;
        assert!(access.check(&token("key-a", KEY_A, &invalid)).await == Err(auth::Denied::Refused), "{field}");
    }
    // Signed in a moment ago, on a PC whose clock runs behind Cloudflare's.
    let mut early = good.clone();
    early["nbf"] = json!(now + 30);
    assert_eq!(access.check(&token("key-a", KEY_A, &early)).await, Ok(now + 120));
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let none = URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"key-a"}"#);
    let body = URL_SAFE_NO_PAD.encode(good.to_string());
    assert!(access.check(&format!("{none}.{body}.")).await == Err(auth::Denied::Refused));
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("key-a".into());
    let hs256 = encode(&header, &good, &EncodingKey::from_secret(b"synthetic test-only HS256 key").unwrap()).unwrap();
    assert!(access.check(&hs256).await == Err(auth::Denied::Refused));
    access.allow_refresh();
    assert_eq!(access.check(&token("key-b", KEY_B, &good)).await, Ok(now + 120));
    assert!(access.check(&token("key-a", KEY_A, &good)).await == Err(auth::Denied::Refused));
}

/// Nobody can say whose token it is while Cloudflare's keys cannot be fetched. The page would
/// take a refusal for an ended sign-in and clear the chat.
#[tokio::test]
async fn missing_keys_are_a_passing_fault_and_still_let_nobody_in() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = Endpoint::read(&settings(addr.port())).unwrap();
    let (stop, shutdown) = oneshot::channel();
    let input = Arc::new(ArrayQueue::new(1));
    let access = Access::fixture(&endpoint, &[]);
    let task = tokio::spawn(http::serve(
        listener,
        endpoint.host.clone(),
        access,
        "test-server".into(),
        input,
        Arc::default(),
        shutdown,
    ));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |bearer: String| {
        client
            .get(format!("http://{addr}/tabs"))
            .header("Host", &endpoint.host)
            .header("Cf-Access-Jwt-Assertion", bearer)
            .send()
    };
    let bearer = token("key-a", KEY_A, &claims(&endpoint, unix_now() + 60));
    // The second request comes before the keys are asked for again.
    for _ in 0..2 {
        let response = get(bearer.clone()).await.unwrap();
        assert_eq!(response.status(), 503);
        assert!(response.bytes().await.unwrap().is_empty());
    }
    assert_eq!(get("nonsense".into()).await.unwrap().status(), 403);
    drop(stop);
    task.await.unwrap().unwrap();
}

/// While Cloudflare is slow, a phone whose key is here reads on, and nobody else gets in.
#[tokio::test]
async fn keys_that_are_here_are_used_while_others_are_fetched() {
    let endpoint = Endpoint::read(&settings(47615)).unwrap();
    let access = Arc::new(Access::fixture(&endpoint, &[JWK_A, JWK_B]));
    let good = claims(&endpoint, unix_now() + 120);
    let (a, b) = (token("key-a", KEY_A, &good), token("key-b", KEY_B, &good));
    let forged = token("key-a", KEY_B, &good);
    let check = |bearer: &str| {
        let (access, bearer) = (Arc::clone(&access), bearer.to_owned());
        tokio::spawn(async move { access.check(&bearer).await })
    };
    let moment = Duration::from_millis(50);
    assert!(access.check(&a).await.is_ok());

    let slow = access.hold_fetches().await;
    access.allow_refresh();
    let (closed, waiting) = (check(&b), check(&b));
    tokio::time::sleep(moment).await;
    assert_eq!(access.fetches(), 2);
    assert!(tokio::time::timeout(moment, access.check(&a)).await.expect("it does not wait").is_ok());
    assert_eq!(access.check(&forged).await, Err(auth::Denied::Refused));
    // The connection that asked for them closes: the other one still gets them.
    closed.abort();
    tokio::time::sleep(moment).await;
    assert!(!waiting.is_finished());
    drop(slow);
    assert!(waiting.await.unwrap().is_ok());
    assert_eq!(access.fetches(), 2, "one fetch for both");

    // As old as a key may get, it lets nobody in, neither during the fetch nor after a failed one.
    let slow = access.hold_fetches().await;
    access.expire_keys();
    let late = check(&b);
    tokio::time::sleep(moment).await;
    assert!(!late.is_finished());
    drop(slow);
    assert_eq!(late.await.unwrap(), Err(auth::Denied::NoKeys));
}

/// Programs on this PC that only connect cannot keep the phone out.
#[tokio::test]
async fn silent_connections_make_room_and_end_soon() {
    use tokio::io::AsyncReadExt;
    use tokio::time::timeout;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = Endpoint::read(&settings(addr.port())).unwrap();
    let (stop, shutdown) = oneshot::channel();
    let access = Access::fixture(&endpoint, &[JWK_A]);
    let input = Arc::new(ArrayQueue::new(1));
    let task = tokio::spawn(http::serve(
        listener,
        endpoint.host.clone(),
        access,
        "run".into(),
        input,
        Arc::default(),
        shutdown,
    ));
    let expires = unix_now() + 60;
    let get = |path: &str, expires: u64| {
        // A new connection each time.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let bearer = token("key-a", KEY_A, &claims(&endpoint, expires));
        let request = client.get(format!("http://{addr}{path}")).header("Host", &endpoint.host);
        timeout(Duration::from_secs(1), request.header("Cf-Access-Jwt-Assertion", bearer).send())
    };
    let silent = async |count: usize| {
        let mut all = Vec::new();
        for _ in 0..count {
            all.push(tokio::net::TcpStream::connect(addr).await.unwrap());
        }
        all
    };
    let first = silent(40).await;
    let mut events = get("/events", expires).await.expect("in time").unwrap();
    assert!(events.chunk().await.unwrap().is_some());

    let mut second = silent(80).await;
    let began = Instant::now();
    let tabs = get("/tabs", expires).await.expect("in time").unwrap();
    // The page clears itself at this time, so a new sign-in is not "nothing new".
    let tag = tabs.headers()["etag"].clone();
    assert_eq!(tabs.json::<Value>().await.unwrap()["expires"], expires);
    assert_eq!(get("/tabs", expires).await.unwrap().unwrap().headers()["etag"], tag);
    assert_ne!(get("/tabs", expires + 1).await.unwrap().unwrap().headers()["etag"], tag);

    let ended = timeout(Duration::from_secs(5), second.last_mut().unwrap().read(&mut [0; 1])).await;
    assert_eq!(ended.expect("a silent connection ends").unwrap_or(0), 0);
    assert!(began.elapsed() >= Duration::from_secs(1), "it had time for a request");
    assert!(timeout(Duration::from_millis(100), events.chunk()).await.is_err(), "the phone's stream goes on");
    drop((first, second, stop));
    task.await.unwrap().unwrap();
}

/// Whether the port can be taken again. Something else in this test run can hold it for a moment, such
/// as a program that is just being started; a server that kept it would hold it for good.
fn freed(port: u16) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
#[tokio::test]
async fn protects_http_routes_and_tears_down_the_stream_and_listener() {
    use std::time::Duration;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
    let endpoint = Endpoint::read(&settings(addr.port())).unwrap();
    let access = Access::fixture(&endpoint, &[JWK_A]);
    let (stop, shutdown) = oneshot::channel();
    let task = tokio::spawn(http::serve(
        listener,
        endpoint.host.clone(),
        access,
        "test-server".into(),
        Arc::new(ArrayQueue::new(1)),
        Arc::default(),
        shutdown,
    ));
    let bearer = token("key-a", KEY_A, &claims(&endpoint, unix_now() + 60));
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(8)).build().unwrap();
    for path in ["/", "/style.css", "/app.js", "/tabs", "/tabs/1", "/events", "/unknown"] {
        let response = client.get(format!("http://{addr}{path}")).header("Host", &endpoint.host).send().await.unwrap();
        assert_eq!(response.status(), 403, "{path}");
        assert_eq!(response.headers()["cross-origin-resource-policy"], "same-origin", "{path}");
        assert!(response.text().await.unwrap().starts_with("This sign-in cannot read this page."));
    }
    let response =
        client.get(format!("http://{addr}/")).header("Cf-Access-Jwt-Assertion", &bearer).send().await.unwrap();
    assert_eq!(response.status(), 403);
    let response = client
        .post(format!("http://{addr}/tabs"))
        .header("Host", &endpoint.host)
        .header("Cf-Access-Jwt-Assertion", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 405);
    assert_eq!(response.headers()["allow"], "GET");
    let response = client
        .get(format!("http://{addr}/"))
        .header("Host", &endpoint.host)
        .header("Cf-Access-Jwt-Assertion", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cross-origin-resource-policy"], "same-origin");
    assert!(response.headers()["content-security-policy"].to_str().unwrap().contains("default-src 'none'"));
    assert!(response.text().await.unwrap().contains("Claude Switch"));

    let expires = unix_now() + 3;
    let bearer = token("key-a", KEY_A, &claims(&endpoint, expires));
    let mut stream = client
        .get(format!("http://{addr}/events"))
        .header("Host", &endpoint.host)
        .header("Cf-Access-Jwt-Assertion", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), 200);
    assert!(stream.chunk().await.unwrap().is_some());
    assert!(stream.chunk().await.unwrap().is_none());
    assert!(unix_now() >= expires);
    drop(stop);
    task.await.unwrap().unwrap();
    assert!(freed(addr.port()));
}

/// An agent that copies a large file for its undo holds up the server's thread, which looks at the
/// chats. The window must not wait with it when a setting changes, nor find the port still taken.
#[tokio::test]
async fn the_window_never_waits_for_a_server_that_is_held_up() {
    use claude_switch_agent::{Config, Format, Secret, Session};

    let scratch = crate::testing::Scratch::created("remote-held");
    let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("key-of-a-test"), "model");
    config.claude_home = None;
    config.cwd = scratch.to_path_buf();
    let session = Arc::new(Session::open("remote-held", config, Default::default(), Arc::new(|| {})).unwrap());
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    // What the server on the port says to a stranger, or nothing for a while.
    let asked = async |most: Duration| {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = client.get(format!("http://127.0.0.1:{port}/tabs")).send();
        let answer = tokio::time::timeout(most, request).await.ok()?.ok()?;
        Some(answer.status().as_u16())
    };
    let (answered, silent) = (Duration::from_secs(5), Duration::from_millis(500));
    let mut service = Service::default();
    let mut settings = Remote { enabled: true, ..settings(port) };
    service.configure(&settings, true);
    let _ = service.server.as_ref().unwrap().input.force_push(vec![snapshot::Tab::of(1, &session)]);
    assert_eq!(asked(answered).await, Some(403));
    assert_eq!(asked(answered).await, Some(403), "nor does it wait for a connection");

    let (release, released) = std::sync::mpsc::channel::<()>();
    let (hold, held) = std::sync::mpsc::channel();
    let holder = thread::spawn({
        let session = Arc::clone(&session);
        move || {
            let undo = session.hold_undo();
            hold.send(()).unwrap();
            // The time is for a window that waits: the test fails then instead of hanging.
            let _ = released.recv_timeout(Duration::from_secs(20));
            drop(undo);
        }
    });
    held.recv().unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while asked(silent).await.is_some() {
        assert!(Instant::now() < until, "the server's thread is not held up");
    }

    let began = Instant::now();
    settings.emails = "second@example.test".into();
    service.configure(&settings, true);
    assert!(began.elapsed() < Duration::from_secs(5), "the window waited for {:?}", began.elapsed());
    assert_eq!(service.error, None);
    assert_eq!(asked(answered).await, Some(403), "the next server answers on the same port");

    let _ = service.server.as_ref().unwrap().input.force_push(vec![snapshot::Tab::of(1, &session)]);
    while asked(silent).await.is_some() {
        assert!(Instant::now() < until + Duration::from_secs(10), "the server's thread is not held up");
    }
    let began = Instant::now();
    service.stop();
    assert!(began.elapsed() < Duration::from_secs(5), "the window waited for {:?}", began.elapsed());
    release.send(()).unwrap();
    holder.join().unwrap();
    assert!(freed(port));
}

/// A server's thread that waits in `accept` answers nothing: not the connection it just took either.
#[test]
fn a_servers_handle_to_the_socket_never_waits_for_a_connection() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    // Whether `accept` waits. A connection ends the wait.
    let waits = |listener: TcpListener| {
        let (done, end) = std::sync::mpsc::channel();
        let accept = thread::spawn(move || done.send(listener.accept().map(drop).map_err(|e| e.kind())).unwrap());
        let first = end.recv_timeout(Duration::from_secs(1));
        if first.is_err() {
            drop(std::net::TcpStream::connect(addr).unwrap());
        }
        accept.join().unwrap();
        first.map_or(true, |result| {
            assert_eq!(result, Err(io::ErrorKind::WouldBlock));
            false
        })
    };
    assert!(!waits(same_socket(&listener).unwrap()));
    // The reason for `same_socket`: only elsewhere the handles share this.
    assert_eq!(waits(listener.try_clone().unwrap()), cfg!(windows));
}

/// Its thread may still have a request then, and a phone's stream.
#[tokio::test]
async fn a_server_that_is_over_answers_nothing_more() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = Endpoint::read(&settings(addr.port())).unwrap();
    let (stop, shutdown) = oneshot::channel();
    let access = Access::fixture(&endpoint, &[JWK_A]);
    let input = Arc::new(ArrayQueue::new(1));
    let over = Arc::new(AtomicBool::new(false));
    let ended = Arc::clone(&over);
    let task = tokio::spawn(http::serve(listener, endpoint.host.clone(), access, "run".into(), input, ended, shutdown));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let bearer = token("key-a", KEY_A, &claims(&endpoint, unix_now() + 60));
    let get = |path: &str| {
        let request = client.get(format!("http://{addr}{path}")).header("Host", &endpoint.host);
        request.header("Cf-Access-Jwt-Assertion", &bearer).send()
    };
    assert_eq!(get("/tabs").await.unwrap().status(), 200);
    over.store(true, Ordering::Release);
    // The next server says who may read. A refusal would tell the phone that its sign-in ended.
    let response = get("/tabs").await.unwrap();
    assert_eq!(response.status(), 503);
    assert!(response.bytes().await.unwrap().is_empty());
    drop(stop);
    task.await.unwrap().unwrap();
}

#[test]
fn slow_and_restarted_readers_resync_replayable_readers_catch_up() {
    let mut events = events::Events::new("new".into());
    for _ in 0..32 {
        events.changed();
    }
    let stale = events.cursor("new:1");
    let (number, event) = events.next(stale).unwrap();
    assert_eq!(number, 32);
    assert!(event.contains("event: snapshot"));
    assert!(events.next(events.cursor("old:32")).unwrap().1.contains("event: snapshot"));
    assert!(events.next(Some(99)).unwrap().1.contains("event: snapshot"));
    assert!(events.next(Some(32)).is_none());
    let (number, event) = events.next(Some(30)).unwrap();
    assert_eq!(number, 31);
    assert!(event.contains("event: update"));
}

#[test]
fn closing_the_other_tabs_takes_their_chats_off_the_phone() {
    use crate::{tabs::NewTab, term::Term};

    let mut app = AppState::new(Source::Demo, Some(false), Default::default());
    let mut open = |session: &str| {
        let tab = NewTab { label: "native".into(), color: [0; 3], session: None, account: None };
        let id = app.tabs.open(tab, Term::empty((8, 4)));
        app.tabs.get_mut(id).unwrap().native = Some(crate::native_chat_tab::NativeTab {
            scheduled: None,
            session: session.into(),
            endpoint: "Gateway".into(),
            model: "model".into(),
            mode: crate::native_chat_tab::NativeMode::Ask,
            effort: None,
            network: false,
        });
        id
    };
    let (keep, other) = (open("ses_keep"), open("ses_other"));
    let input = Arc::new(ArrayQueue::new(1));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let thread = thread::spawn(|| Ok(()));
    let server =
        Server { input: Arc::clone(&input), listener, thread, _over: Over::default(), _shutdown: oneshot::channel().0 };
    app.remote.server = Some(server);
    let sent = || input.pop().map(|tabs| tabs.iter().map(|tab| tab.id).collect::<Vec<_>>());
    app.publish_remote();
    assert_eq!(sent(), Some(vec![keep, other]));
    app.drain_opencode_chats(Instant::now());
    assert_eq!(sent(), None, "nothing changed");

    // While a chat streams its copies keep a pace, and the last change still goes out.
    let now = Instant::now();
    app.publish_remote_soon(now);
    assert!(sent().is_some());
    app.publish_remote_soon(now + PUBLISH / 4);
    app.publish_remote_soon(now + PUBLISH / 2);
    assert_eq!((sent(), app.remote.deadline()), (None, Some(now + PUBLISH)));
    app.remote_tick(now + PUBLISH);
    assert!(sent().is_some() && app.remote.publish.is_none());

    app.close_other_tabs(keep);
    assert_eq!(sent(), Some(vec![keep]));
}

/// A window on a settings file of its own, where Remote is on.
fn one_window(name: &str) -> (AppState, u16, crate::testing::Scratch) {
    use claude_switch_core::{Roots, config};

    let scratch = crate::testing::Scratch::new(name);
    let folder = scratch.to_path_buf();
    let roots = Roots { home: folder.clone(), appdata: folder };
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    let mut config = config::load(&roots);
    config.remote = Remote { enabled: true, ..settings(port) };
    config::save(&roots, &config).unwrap();
    let mut app = AppState::new(Source::Real(roots), None, Default::default());
    app.configure_remote();
    assert!(app.remote.server.is_some(), "{:?}", app.remote.error);
    (app, port, scratch)
}

/// Its thread is not asked before a check, and one that runs is not waited for.
#[test]
fn a_server_that_ended_by_itself_frees_its_port_says_why_and_is_started_again() {
    let (mut app, port, _scratch) = one_window("cs-remote-ended");
    let mut now = Instant::now();
    let mut check = |app: &mut AppState| {
        now += 2 * CHECK;
        app.remote_tick(now)
    };
    check(&mut app);
    assert!(app.remote.server.is_some() && app.remote.error.is_none(), "it runs");
    type End = fn() -> io::Result<()>;
    let ends: [(End, &str); 2] = [
        (|| Err(io::Error::other("no such socket")), "Phone view stopped: no such socket. Trying again."),
        (|| panic!("the server's thread"), "an internal error"),
    ];
    for (end, why) in ends {
        app.remote.server.as_mut().unwrap().thread = thread::spawn(end);
        while !app.remote.server.as_ref().unwrap().thread.is_finished() {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(check(&mut app), "the row is drawn again");
        assert!(app.remote.error.as_ref().unwrap().contains(why), "{:?}", app.remote.error);
        assert!(app.remote.server.is_none() && freed(port));
        assert!(check(&mut app));
        assert!(app.remote.server.is_some() && app.remote.error.is_none(), "{:?}", app.remote.error);
    }
}

/// The real thread, with a handle that the system does not take as a socket.
#[cfg(target_os = "linux")]
#[test]
fn a_socket_that_cannot_be_registered_ends_the_server_with_the_reason() {
    let scratch = crate::testing::Scratch::created("remote-no-socket");
    let file = std::fs::File::create(scratch.join("file")).unwrap();
    let listener = TcpListener::from(std::os::fd::OwnedFd::from(file));
    let server = Server::on(listener, Endpoint::read(&settings(47615)).unwrap()).unwrap();
    let mut service = Service { server: Some(server), ..Service::default() };
    let until = Instant::now() + Duration::from_secs(10);
    let why = loop {
        if let Some(why) = service.ended() {
            break why;
        }
        assert!(Instant::now() < until, "the thread goes on");
        thread::sleep(Duration::from_millis(5));
    };
    assert!(why.contains("os error"), "{why}");
    assert!(service.server.is_none());
}

/// Whoever another window removed is out as soon as that is read, and the new address is in. The
/// other texts may still be typed there: they wait for the next read.
#[test]
fn an_address_another_window_removed_reads_no_longer() {
    let (mut app, port, _scratch) = one_window("cs-remote-removed");
    let mut other = AppState::new(app.source.clone(), None, Default::default());
    let mut now = Instant::now();
    let mut check = |app: &mut AppState| {
        now += CHECK;
        app.remote_tick(now)
    };
    let over = |app: &AppState| Arc::clone(&app.remote.server.as_ref().unwrap()._over.0);
    let used = |app: &AppState| {
        let used = app.remote.requested.as_ref().unwrap();
        (used.emails.clone(), used.hostname.clone(), used.port.clone())
    };
    let (_, host, own) = used(&app);
    other.save_remote_emails("other@example.test".into());
    let asked = over(&app);
    assert!(check(&mut app));
    assert!(asked.load(Ordering::Acquire), "stopped at once");
    assert!(app.remote.server.is_some());
    assert_eq!(app.remote.readers(), ["other@example.test"]);

    // Another field alone leaves the server on until it is confirmed.
    other.config.remote.hostname = "half".into();
    other.save_config();
    let asked = over(&app);
    assert!(check(&mut app));
    assert!(!asked.load(Ordering::Acquire));

    // The same when a save of something else here brings it in, and with a port that is none.
    other.config.remote.port = "x".into();
    other.save_remote_emails("third@example.test".into());
    app.config.show_usage = !app.config.show_usage;
    app.save_config();
    app.drain_config();
    assert!(asked.load(Ordering::Acquire));
    assert!(app.remote.server.is_some());
    assert_eq!(used(&app), ("third@example.test".into(), host.clone(), own.clone()));
    // Those are used once they are confirmed.
    other.config.remote.port = own.clone();
    other.config.remote.hostname = "whole.example.test".into();
    other.save_config();
    check(&mut app);
    assert_eq!(used(&app), ("third@example.test".into(), host, own.clone()));
    check(&mut app);
    assert_eq!(used(&app), ("third@example.test".into(), "whole.example.test".into(), own));

    // No address at all: nobody reads, also while another field waits.
    let asked = over(&app);
    other.config.remote.hostname = "half".into();
    other.save_remote_emails(String::new());
    check(&mut app);
    assert!(asked.load(Ordering::Acquire) && app.remote.server.is_none());
    assert!(freed(port));
}

/// The phone goes on showing the tabs of the window that served it, whichever window looks first.
#[test]
fn a_changed_address_leaves_the_phone_view_in_its_window() {
    let (mut first, _, _scratch) = one_window("cs-remote-stays");
    let mut second = AppState::new(first.source.clone(), None, Default::default());
    second.configure_remote();
    let mut now = Instant::now();
    let mut check = |app: &mut AppState| {
        now += CHECK;
        app.remote_tick(now);
    };
    for n in 0..6 {
        let address = format!("reader{n}@example.test");
        // Changed in either window.
        let changed = if n % 3 == 2 { &mut first } else { &mut second };
        changed.save_remote_emails(address.clone());
        for turn in 0..4 {
            let (one, two) = if n % 2 == 0 { (&mut first, &mut second) } else { (&mut second, &mut first) };
            check(one);
            check(two);
            assert!(second.remote.server.is_none(), "{n} {turn}: the other window took the port");
            assert!(first.remote.server.is_some(), "{n} {turn}: {:?}", first.remote.error);
            assert_eq!(first.remote.readers(), [address.as_str()]);
        }
    }
    first.remote.stop();
}

#[test]
fn off_in_one_window_is_off_in_all_and_a_freed_port_is_taken() {
    use claude_switch_core::{Roots, config};

    let scratch = crate::testing::Scratch::new("cs-remote-windows");
    let folder = scratch.to_path_buf();
    let roots = Roots { home: folder.clone(), appdata: folder };
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    let mut config = config::load(&roots);
    config.remote = Remote { enabled: true, ..settings(port) };
    config::save(&roots, &config).unwrap();
    let window = || {
        let mut app = AppState::new(Source::Real(roots.clone()), None, Default::default());
        app.configure_remote();
        app
    };
    let mut now = Instant::now();
    let mut after = |wait: Duration| {
        now += wait;
        now
    };
    let (mut first, mut second) = (window(), window());
    assert!(first.remote.server.is_some() && first.remote.error.is_none());
    assert!(second.remote.error.as_ref().unwrap().contains("in use"));
    second.remote_tick(after(2 * CHECK));
    assert!(second.remote.server.is_none(), "still in use");

    // The first window closes: the second serves the phone.
    first.remote.stop();
    assert!(freed(port));
    assert!(second.remote_tick(after(2 * CHECK)));
    assert!(second.remote.server.is_some() && second.remote.error.is_none());

    // Off in a window that does not serve ends it in the one that does.
    let mut third = window();
    third.config.remote.enabled = false;
    third.save_config();
    assert!(second.remote_tick(after(2 * CHECK)));
    assert!(second.remote.server.is_none() && !second.config.remote.enabled);
    assert!(freed(port));

    // On again elsewhere: a window that had it off notices, and serves when nobody else does.
    third.config.remote.enabled = true;
    third.save_config();
    assert!(!second.remote_tick(after(CHECK)), "looked for less often while it is off");
    assert!(second.remote_tick(after(CHECK_OFF)));
    assert!(second.remote.server.is_some() && second.config.remote.enabled);

    // Half of a name typed in the other window is never used here.
    let host = |app: &AppState| app.remote.requested.as_ref().unwrap().hostname.clone();
    let before = host(&second);
    for typed in ["n", "new.exam", "new.example.test"] {
        third.config.remote.hostname = typed.into();
        third.save_config();
        second.remote_tick(after(CHECK));
        assert_eq!((second.config.remote.hostname.as_str(), host(&second)), (typed, before.clone()));
    }
    second.remote_tick(after(CHECK));
    assert_eq!(host(&second), "new.example.test");
    // The server starts again on its own port, which may be held for a moment (see [`freed`]).
    if second.remote.server.is_none() {
        assert!(freed(port));
        second.remote_tick(after(CHECK));
    }
    assert!(second.remote.server.is_some());

    // Nor when a save of something else here brings it in.
    third.config.remote.hostname = "half".into();
    third.save_config();
    second.config.show_usage = !second.config.show_usage;
    second.save_config();
    second.drain_config();
    assert_eq!((second.config.remote.hostname.as_str(), host(&second).as_str()), ("half", "new.example.test"));

    // Nor when Remote is turned on before the texts are filled in.
    third.config.remote.enabled = false;
    third.save_config();
    second.remote_tick(after(CHECK));
    assert!(second.remote.server.is_none() && !second.config.remote.enabled);
    third.config.remote.enabled = true;
    third.config.remote.hostname = "whole.exam".into();
    third.save_config();
    second.remote_tick(after(CHECK_OFF));
    assert!(second.remote.server.is_none() && second.config.remote.enabled);
    third.config.remote.hostname = "whole.example.test".into();
    third.save_config();
    second.remote_tick(after(CHECK));
    assert!(second.remote.server.is_none(), "it changed since the last read");
    assert!(freed(port));
    second.remote_tick(after(CHECK));
    assert_eq!(host(&second), "whole.example.test");
    assert!(second.remote.server.is_some());
    second.remote.stop();
    assert!(freed(port));

    // A change made here while the file was read is not undone by it.
    third.config.remote.enabled = true;
    third.save_config();
    third.configure_remote();
    let read = crate::save_queue::submit(|| {}, move || Some(settings(port)));
    third.remote.saved = Some((third.config.remote.clone(), read));
    third.config.remote.emails = "second@example.test".into();
    third.save_config();
    assert!(!third.take_saved_remote(Instant::now()));
    assert!(third.config.remote.enabled);
    assert_eq!(third.config.remote.emails, "second@example.test");
}

/// They need Node. GitHub's machines have it; elsewhere a missing Node is said and is no failure.
#[test]
fn the_phone_page_passes_its_own_tests() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/src/remote/web/app.test.mjs");
    match std::process::Command::new("node").args(["--test", file]).output() {
        Ok(run) => assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stdout)),
        Err(error) if error.kind() == io::ErrorKind::NotFound && std::env::var_os("CI").is_none() => {
            eprintln!("Node is not installed: the phone page was NOT tested.");
        }
        Err(error) => panic!("node: {error}"),
    }
}
