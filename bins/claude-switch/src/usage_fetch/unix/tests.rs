use super::*;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

const TOKEN: &str = "synthetic-loopback-token";

struct Fixture(PathBuf);

impl Fixture {
    fn new(expires: u64) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "claude-switch-usage-test-{}-{}-{}",
            std::process::id(),
            now_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join(".credentials.json"),
            format!(r#"{{"claudeAiOauth":{{"accessToken":"{TOKEN}","expiresAt":{expires}}}}}"#),
        )
        .unwrap();
        Self(dir)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn listener() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

fn base(listener: &TcpListener) -> String {
    format!("http://{}/api/oauth/usage", listener.local_addr().unwrap())
}

fn loopback_with<T>(
    dir: &Path,
    url: &str,
    timeout: Duration,
    decode: impl FnOnce(&Token, &[u8]) -> Result<T, Error>,
) -> Result<T, Error> {
    request(dir, Endpoint { url, secure: false }, timeout, || true, decode, None, now_ms)
}

fn loopback(dir: &Path, url: &str, timeout: Duration) -> Result<Reading, Error> {
    loopback_with(dir, url, timeout, reading)
}

fn accept(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let sock = loop {
        match listener.accept() {
            Ok((sock, _)) => break sock,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("test server accept: {e}"),
        }
    };
    sock.set_nonblocking(false).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    sock
}

fn server(listener: TcpListener, respond: impl FnOnce(TcpStream) + Send + 'static) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut reader = BufReader::new(accept(&listener));
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        respond(reader.into_inner());
        headers
    })
}

fn response(sock: &mut TcpStream, status: &str, extra: &str, body: &str) {
    write!(sock, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len())
        .unwrap();
}

fn untouched(listener: &TcpListener) {
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn the_agent_has_no_proxy_no_redirects_and_https_only_in_production() {
    let prod = production_endpoint();
    assert_eq!((prod.url, prod.secure), ("https://api.anthropic.com/api/oauth/usage", true));
    let agent = agent(prod.secure, TIMEOUT, Abandoned::default());
    let config = agent.config();
    assert!(config.proxy().is_none());
    assert_eq!(config.max_redirects(), 0);
    assert!(!config.max_redirects_will_error());
    assert!(config.https_only());
    assert!(!config.http_status_as_error());
    assert!(!config.tls_config().disable_verification());
    assert!(matches!(config.tls_config().root_certs(), RootCerts::PlatformVerifier));
    assert_eq!(config.timeouts().global, Some(TIMEOUT));
}

#[test]
fn expiry_is_rechecked_inside_the_final_settings_permit_before_any_connection() {
    use std::cell::Cell;
    let fixture = Fixture::new(100);
    let roots = Roots { home: fixture.0.clone(), appdata: fixture.0.clone() };
    let dir = roots.primary_cli_dir();
    fs::create_dir(&dir).unwrap();
    fs::rename(fixture.0.join(".credentials.json"), dir.join(".credentials.json")).unwrap();
    claude_switch_core::config::save(&roots, &claude_switch_core::config::load(&roots)).unwrap();
    let socket = listener();
    let url = base(&socket);
    let count = Cell::new(0);
    let clock = || {
        count.set(count.get() + 1);
        if count.get() == 3 {
            assert!(claude_switch_core::config::usage_permit(&roots, &dir).is_none(), "final permit must be held");
            100
        } else {
            99
        }
    };
    let endpoint = Endpoint { url: &url, secure: false };
    assert_eq!(request(&dir, endpoint, TIMEOUT, || true, reading, Some(&roots), clock), Err(Error::Expired));
    assert_eq!(count.get(), 3);
    untouched(&socket);
}

#[test]
fn request_headers_and_usage_are_verified_without_logging_the_token() {
    let dir = Fixture::new(now_ms() + 60_000);
    let sock = listener();
    let url = base(&sock);
    let thread = server(sock, |mut stream| {
        response(
            &mut stream,
            "200 OK",
            "",
            &format!(r#"{{"five_hour":{{"utilization":42}},"{TOKEN}":{{"utilization":100}}}}"#),
        );
    });
    let result = loopback(&dir.0, &url, TIMEOUT).unwrap();
    let headers = thread.join().unwrap();
    assert!(headers.starts_with("GET /api/oauth/usage HTTP/1.1\r\n"));
    let has = |line: &str| headers.lines().any(|s| s.eq_ignore_ascii_case(line));
    assert!(has(&format!("User-Agent: {AGENT}")));
    assert!(has("anthropic-beta: oauth-2025-04-20"));
    assert!(has("Accept: application/json"));
    assert!(
        headers
            .lines()
            .filter_map(|s| s.split_once(": "))
            .any(|(k, v)| k.eq_ignore_ascii_case("Authorization") && v == format!("Bearer {TOKEN}"))
    );
    let names: Vec<String> =
        headers.lines().skip(1).filter_map(|s| s.split_once(':')).map(|(k, _)| k.to_ascii_lowercase()).collect();
    for name in &names {
        assert!(["host", "user-agent", "accept", "anthropic-beta", "authorization"].contains(&name.as_str()), "{name}");
    }
    assert_eq!(result.limits.len(), 1);
    assert_eq!(result.limits[0].used, 42.0);
    assert!(!format!("{result:?}").contains(TOKEN));
}

#[test]
fn one_shot_stdout_contains_only_the_nested_shape_from_loopback() {
    let dir = Fixture::new(now_ms() + 60_000);
    let sock = listener();
    let extra = sock.try_clone().unwrap();
    let url = base(&sock);
    let job = server(sock, |mut stream| {
        response(
            &mut stream,
            "200 OK",
            "X-Test-Secret: test-secret-header\r\n",
            r#"{"limits":[{"model":"sk-ant-secret-body","pct":87.12345,"enabled":true},null,["Bearer not-for-stdout"],[]],
             "synthetic-loopback-token":{"other":"synthetic-loopback-token"}}"#,
        )
    });
    let mut cfg = crate::demo::config();
    cfg.accounts[0].cli_dir = dir.0.clone();
    let mut out = Vec::new();
    crate::usage_shape::probe(&cfg, Some("main"), &mut out, |dir| {
        loopback_with(dir, &url, TIMEOUT, |token, body| token.shape(body, false))
    })
    .unwrap();
    job.join().unwrap();
    untouched(&extra);
    let stdout = String::from_utf8(out).unwrap();
    for secret in [TOKEN, "sk-ant-secret-body", "87.12345", "true", "Bearer", "not-for-stdout", "test-secret-header"] {
        assert!(!stdout.contains(secret));
    }
    let actual: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        actual,
        serde_json::json!({
            "type": "object",
            "members": [
                {"name": "limits", "shape": {"type": "array", "length": 4, "items": [
                    {"type": "object", "members": [
                        {"name": "enabled", "shape": {"type": "bool"}},
                        {"name": "model", "shape": {"type": "string"}},
                        {"name": "pct", "shape": {"type": "number"}}
                    ]},
                    {"type": "null"},
                    {"type": "array", "length": 1, "items": [{"type": "string"}]},
                    {"type": "array", "length": 0, "items": []}
                ]}},
                {"name": "<redacted>", "shape": {"type": "object", "members": [
                    {"name": "other", "shape": {"type": "string"}}
                ]}}
            ]
        })
    );
}

#[test]
fn expired_or_disabled_credential_never_reaches_the_socket() {
    let dir = Fixture::new(now_ms() - 1);
    let sock = listener();
    let url = base(&sock);
    assert_eq!(loopback(&dir.0, &url, TIMEOUT), Err(Error::Expired));
    let roots = Roots { home: dir.0.clone(), appdata: dir.0.clone() };
    assert_eq!(production(&roots, &dir.0, || false, reading), Err(Error::Network));
    untouched(&sock);
}

#[test]
fn redirects_do_not_reach_another_listener_and_http_errors_have_no_body() {
    let dir = Fixture::new(now_ms() + 60_000);
    let redirect = listener();
    let target = base(&redirect);
    for (status, code) in [("302 Found", 302), ("307 Temporary Redirect", 307), ("429 Too Many Requests", 429)] {
        let sock = listener();
        let url = base(&sock);
        let extra = format!("Location: {target}\r\n");
        let job = server(sock, move |mut stream| response(&mut stream, status, &extra, TOKEN));
        let err = loopback(&dir.0, &url, TIMEOUT).unwrap_err();
        assert_eq!(err, Error::Http(code));
        assert!(!format!("{err} {err:?}").contains(TOKEN));
        job.join().unwrap();
        untouched(&redirect);
    }
}

#[test]
fn a_body_over_the_cap_is_not_understood() {
    let dir = Fixture::new(now_ms() + 60_000);
    let sock = listener();
    let url = base(&sock);
    let job = server(sock, |mut stream| {
        let body = format!("{{\"pad\":\"{}\"}}", "x".repeat(MAX_BODY));
        response(&mut stream, "200 OK", "", &body);
    });
    assert_eq!(loopback(&dir.0, &url, TIMEOUT), Err(Error::NotUnderstood));
    job.join().unwrap();
}

#[test]
fn production_refuses_plain_http_before_connecting() {
    let dir = Fixture::new(now_ms() + 60_000);
    let sock = listener();
    let url = base(&sock);
    let endpoint = Endpoint { url: &url, secure: true };
    assert_eq!(request(&dir.0, endpoint, TIMEOUT, || true, reading, None, now_ms), Err(Error::Network));
    untouched(&sock);
}

#[test]
fn tls_is_verified_and_the_handshake_never_carries_the_bearer() {
    let dir = Fixture::new(now_ms() + 60_000);
    let sock = listener();
    let url = format!("https://{}/api/oauth/usage", sock.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut stream = accept(&sock);
        let mut header = [0; 5];
        stream.read_exact(&mut header).unwrap();
        assert_eq!(header[..2], [22, 3]); // A TLS handshake record, not an HTTP GET.
        let mut hello = vec![0; usize::from(u16::from_be_bytes([header[3], header[4]]))];
        stream.read_exact(&mut hello).unwrap();
        assert!(!hello.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
        // A plain reply is no handshake; the client may already have gone.
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
    });
    let endpoint = Endpoint { url: &url, secure: true };
    assert_eq!(request(&dir.0, endpoint, Duration::from_secs(4), || true, reading, None, now_ms), Err(Error::Network));
    server.join().unwrap();
}

#[test]
fn a_stalled_response_is_cancelled_at_the_absolute_deadline() {
    let dir = Fixture::new(now_ms() + 60_000);
    let sock = listener();
    let url = base(&sock);
    let job = server(sock, |mut stream| {
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\n\r\n{").unwrap();
        thread::sleep(Duration::from_millis(1200));
    });
    let started = Instant::now();
    assert_eq!(loopback(&dir.0, &url, Duration::from_millis(400)), Err(Error::Network));
    assert!((Duration::from_millis(400)..Duration::from_millis(1050)).contains(&started.elapsed()));
    job.join().unwrap();
}

#[test]
fn turning_usage_off_abandons_a_pending_request() {
    let dir = Fixture::new(now_ms() + 60_000);
    let sock = listener();
    let url = base(&sock);
    let on = Arc::new(AtomicBool::new(true));
    let flag = on.clone();
    let job = server(sock, move |_stream| {
        flag.store(false, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(1500));
    });
    let started = Instant::now();
    let endpoint = Endpoint { url: &url, secure: false };
    let enabled = || on.load(Ordering::SeqCst);
    assert_eq!(request(&dir.0, endpoint, TIMEOUT, enabled, reading, None, now_ms), Err(Error::Network));
    assert!(started.elapsed() < Duration::from_millis(1000));
    job.join().unwrap();
}

#[test]
fn an_abandoned_request_writes_nothing_after_it_connects() {
    let sock = listener();
    let url = base(&sock);
    let job = thread::spawn(move || {
        let mut stream = accept(&sock);
        let mut seen = Vec::new();
        let _ = stream.read_to_end(&mut seen);
        seen
    });
    let abandoned = Abandoned::default();
    drop(Abandon(abandoned.clone()));
    let mut header = HeaderValue::from_static("Bearer synthetic-loopback-token");
    header.set_sensitive(true);
    assert_eq!(send(agent(false, TIMEOUT, abandoned), &url, header), Err(Error::Network));
    assert!(job.join().unwrap().is_empty());
}

#[test]
fn a_request_given_up_on_raises_the_flag_for_its_worker() {
    let abandoned = Abandoned::default();
    {
        let _abandon = Abandon(abandoned.clone());
        assert!(!abandoned.is_set());
    }
    assert!(abandoned.is_set());
}
