use std::ffi::OsStr;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use super::http::{HttpMethod, encode_request};
use super::service::{
    BaseUrl, Compatibility, MAX_REGISTRATION_BYTES, RegistrationError, Secret, check_compatibility,
    parse_registration_bytes, read_registration_retrying, read_registration_with, registration_path_from,
};
use super::sse::{ParsedFrame, SseParser};
use super::{CancelHandle, LinkConfig, ProbeOutcome, SseError, SseStream, probe_server};
use crate::opencode_chat::fake_server::{FakeServer, Fixture, ResponseAction, SseScript, TEST_TIMEOUT};
use crate::opencode_chat::types::{Decision, ModelRef, Request, RequestError};
use crate::testing::Scratch;

fn fast_config(reg_path: PathBuf) -> LinkConfig {
    LinkConfig {
        registration_path: Some(reg_path),
        connect_timeout: TEST_TIMEOUT,
        request_timeout: TEST_TIMEOUT,
        sse_connect_timeout: TEST_TIMEOUT,
        sse_silence_timeout: TEST_TIMEOUT,
        max_registration_bytes: MAX_REGISTRATION_BYTES,
        max_response_bytes: 16 * 1024 * 1024,
        max_sse_frame_bytes: 2 * 1024 * 1024,
        registration_retry_attempts: 4,
        registration_retry_delay: Duration::from_millis(15),
        start_server: Arc::new(|| Err("disabled in test".into())),
    }
}

#[test]
fn registration_path_uses_xdg_state_home_or_home_fallback() {
    let from_xdg = registration_path_from(Some(OsStr::new("/xdg/state")), Some(OsStr::new("/home/u"))).unwrap();
    assert_eq!(from_xdg, PathBuf::from("/xdg/state").join("opencode").join("service.json"));

    let empty_xdg = registration_path_from(Some(OsStr::new("")), Some(OsStr::new("/home/u"))).unwrap();
    assert_eq!(empty_xdg, PathBuf::from("/home/u").join(".local").join("state").join("opencode").join("service.json"));

    let no_xdg = registration_path_from(None, Some(OsStr::new("/home/u"))).unwrap();
    assert_eq!(no_xdg, PathBuf::from("/home/u").join(".local").join("state").join("opencode").join("service.json"));

    assert_eq!(registration_path_from(None, None), None);
    assert_eq!(registration_path_from(Some(OsStr::new("")), Some(OsStr::new(""))), None);
}

#[test]
fn base_url_accepts_only_http_loopback_with_explicit_port() {
    assert!(BaseUrl::parse("http://127.0.0.1:4096").is_ok());
    assert!(BaseUrl::parse("http://127.0.0.2:4096").is_ok());
    assert!(BaseUrl::parse("http://[::1]:4096").is_ok());
    assert!(BaseUrl::parse("http://localhost:4096").is_ok());
    assert!(BaseUrl::parse("http://LOCALHOST:4096").is_ok());

    let refused = [
        "https://127.0.0.1:4096",
        "ws://127.0.0.1:4096",
        "http://user:pass@127.0.0.1:4096",
        "http://opencode@127.0.0.1:4096",
        "http://example.com:4096",
        "http://192.168.1.10:4096",
        "http://0.0.0.0:4096",
        "http://[::]:4096",
        "http://[2001:db8::1]:4096",
        "http://127.0.0.1",
        "http://[::1]",
        "http://localhost",
        "http://127.0.0.1:0",
        "http://127.0.0.1:080",
        "http://127.0.0.1:99999",
        "http://127.0.0.1:4096/",
        "http://127.0.0.1:4096/api",
        "http://127.0.0.1:4096?x=1",
        "http://127.0.0.1:4096#frag",
        "http://127.0.0.1:4096\\path",
        "http://127.0.0.1:4096\n",
        "http://localhost.evil.com:4096",
    ];
    for url in refused {
        assert!(BaseUrl::parse(url).is_err(), "expected URL to be refused: {url}");
    }
}

#[test]
fn registration_cases_missing_oversized_invalid_and_half_written_retry() {
    let dir = Scratch::created("oc-reg-cases");
    let path = dir.join("service.json");

    // Missing file.
    assert_eq!(
        read_registration_with(&path, MAX_REGISTRATION_BYTES, 2, Duration::from_millis(5)),
        Err(RegistrationError::NotFound)
    );

    // Oversized (> 64 KiB).
    std::fs::write(&path, vec![b'a'; MAX_REGISTRATION_BYTES + 1]).unwrap();
    assert_eq!(
        read_registration_with(&path, MAX_REGISTRATION_BYTES, 2, Duration::from_millis(5)),
        Err(RegistrationError::TooLarge)
    );

    // Invalid fields (missing password, refused URL).
    assert!(matches!(
        parse_registration_bytes(br#"{"url":"http://127.0.0.1:4096","password":""}"#),
        Err(RegistrationError::InvalidField(_))
    ));
    assert!(matches!(
        parse_registration_bytes(br#"{"url":"http://example.com:4096","password":"secret"}"#),
        Err(RegistrationError::InvalidField(_))
    ));

    // Optional fields parsed when present and omitted cleanly when absent.
    let minimal = parse_registration_bytes(br#"{"url":"http://127.0.0.1:4096","password":"pw"}"#).unwrap();
    assert_eq!(minimal.pid, None);
    assert_eq!(minimal.version, None);

    let full = parse_registration_bytes(
        br#"{"url":"http://127.0.0.1:4096","password":"pw","pid":4242,"version":"2.5.1","id":"srv_1"}"#,
    )
    .unwrap();
    assert_eq!(full.pid, Some(4242));
    assert_eq!(full.version.as_deref(), Some("2.5.1"));
    assert_eq!(full.id.as_deref(), Some("srv_1"));

    // Complete the file only after the reader encounters the invalid JSON.
    std::fs::write(&path, r#"{"url":"http://127.0.0.1:4096","pass"#).unwrap();
    let reg = read_registration_retrying(&path, MAX_REGISTRATION_BYTES, 2, || {
        std::fs::write(&path, r#"{"url":"http://127.0.0.1:4096","password":"pw-ok","pid":7}"#).unwrap();
    })
    .unwrap();
    assert_eq!(reg.url.port(), 4096);
    assert_eq!(reg.pid, Some(7));
}

#[test]
fn all_request_encodings_match_recorded_contract_including_windows_paths() {
    let win_dir = PathBuf::from(r"C:\work\my repo & tests");
    let expected_dir_q = "location%5Bdirectory%5D=C%3A%5Cwork%5Cmy%20repo%20%26%20tests";

    let sessions = encode_request(&Request::Sessions { folder: win_dir.clone(), cursor: None }).unwrap();
    assert_eq!(sessions.method, HttpMethod::Get);
    assert_eq!(sessions.path_and_query, format!("/api/session?{expected_dir_q}&limit=100"));
    let next = encode_request(&Request::Sessions { folder: win_dir.clone(), cursor: Some("cur+1/2=".into()) }).unwrap();
    assert_eq!(next.path_and_query, "/api/session?cursor=cur%2B1%2F2%3D&limit=100");

    let agents = encode_request(&Request::Agents { folder: win_dir.clone() }).unwrap();
    assert_eq!(agents.method, HttpMethod::Get);
    assert_eq!(agents.path_and_query, format!("/api/agent?{expected_dir_q}"));

    let models = encode_request(&Request::Models { folder: win_dir.clone() }).unwrap();
    assert_eq!(models.method, HttpMethod::Get);
    assert_eq!(models.path_and_query, format!("/api/model?{expected_dir_q}"));

    let create = encode_request(&Request::CreateSession {
        id: "ses_001".into(),
        folder: win_dir,
        agent: Some("plan".into()),
        model: Some(ModelRef { provider: "stub".into(), id: "stub-beta".into(), variant: Some("high".into()) }),
    })
    .unwrap();
    assert_eq!(create.method, HttpMethod::Post);
    assert_eq!(create.path_and_query, "/api/session");
    assert_eq!(
        create.body.unwrap(),
        json!({
            "id": "ses_001",
            "location": { "directory": r"C:\work\my repo & tests" },
            "agent": "plan",
            "model": { "providerID": "stub", "id": "stub-beta", "variant": "high" }
        })
    );

    let msgs_first = encode_request(&Request::Messages { session: "ses_001".into(), cursor: None }).unwrap();
    assert_eq!(msgs_first.path_and_query, "/api/session/ses_001/message?order=desc&limit=100");

    let msgs_next =
        encode_request(&Request::Messages { session: "ses_001".into(), cursor: Some("cur+1/2=".into()) }).unwrap();
    assert_eq!(msgs_next.path_and_query, "/api/session/ses_001/message?cursor=cur%2B1%2F2%3D&limit=100");

    let jobs = encode_request(&Request::Jobs { session: "ses_0 1".into() }).unwrap();
    assert_eq!((jobs.method, jobs.body), (HttpMethod::Get, None));
    assert_eq!(jobs.path_and_query, "/api/experimental/job?sessionID=ses_0%201&status=running");

    let prompt =
        encode_request(&Request::Prompt { session: "ses_001".into(), id: "msg_001".into(), text: "hello".into() })
            .unwrap();
    assert_eq!(prompt.method, HttpMethod::Post);
    assert_eq!(prompt.path_and_query, "/api/session/ses_001/prompt");
    assert_eq!(prompt.body.unwrap(), json!({ "id": "msg_001", "text": "hello" }));

    let interrupt = encode_request(&Request::Interrupt { session: "ses_001".into() }).unwrap();
    assert_eq!(interrupt.method, HttpMethod::Post);
    assert_eq!(interrupt.path_and_query, "/api/session/ses_001/interrupt?resume=false");
    assert!(interrupt.body.is_none());

    let cancel_inbox =
        encode_request(&Request::CancelInbox { session: "ses_001".into(), id: "msg_003".into() }).unwrap();
    assert_eq!(cancel_inbox.method, HttpMethod::Delete);
    assert_eq!(cancel_inbox.path_and_query, "/api/session/ses_001/inbox/msg_003");

    let set_model = encode_request(&Request::SetModel {
        session: "ses_001".into(),
        model: ModelRef { provider: "stub".into(), id: "stub-beta".into(), variant: None },
    })
    .unwrap();
    assert_eq!(set_model.body.unwrap(), json!({ "model": { "providerID": "stub", "id": "stub-beta" } }));

    let perm = encode_request(&Request::PermissionReply {
        session: "ses_002".into(),
        id: "per_001".into(),
        decision: Decision::Always,
        message: None,
    })
    .unwrap();
    assert_eq!(perm.path_and_query, "/api/session/ses_002/permission/per_001/reply");
    assert_eq!(perm.body.unwrap(), json!({ "decision": "always" }));

    let perm_reason = encode_request(&Request::PermissionReply {
        session: "ses_002".into(),
        id: "per_002".into(),
        decision: Decision::Reject,
        message: Some("Use cargo check instead".into()),
    })
    .unwrap();
    assert_eq!(perm_reason.body.unwrap(), json!({ "decision": "reject", "message": "Use cargo check instead" }));

    let mut answer = Map::new();
    answer.insert("q0".into(), json!("Blue"));
    answer.insert("ok".into(), json!(true));
    let form = encode_request(&Request::FormReply { session: "ses_001".into(), id: "frm_001".into(), answer }).unwrap();
    assert_eq!(form.path_and_query, "/api/session/ses_001/form/frm_001/reply");
    assert_eq!(form.body.unwrap(), json!({ "answer": { "q0": "Blue", "ok": true } }));

    let form_cancel = encode_request(&Request::FormCancel { session: "ses_001".into(), id: "frm_003".into() }).unwrap();
    assert_eq!(form_cancel.method, HttpMethod::Delete);
    assert_eq!(form_cancel.path_and_query, "/api/session/ses_001/form/frm_003");

    let children = encode_request(&Request::Children { parent: "ses_001".into() }).unwrap();
    assert_eq!(children.path_and_query, "/api/session?parentID=ses_001&limit=64");
    let next = encode_request(&Request::ChildrenPage { parent: "ses_001".into(), cursor: "a+/=".into() }).unwrap();
    assert_eq!(next.path_and_query, "/api/session?parentID=ses_001&limit=64&cursor=a%2B%2F%3D");

    // Path traversal / empty ids are refused before sending.
    assert!(matches!(encode_request(&Request::Session { session: "..".into() }), Err(RequestError::Unreadable(_))));
}

#[test]
fn version_compatibility_rules_live_in_one_place() {
    let valid_active = json!({ "data": {} });
    let bad_active = json!({ "sessions": [] });
    let info = |ver: &str| {
        json!({
            "version": ver,
            "pid": 10001,
            "urls": ["http://127.0.0.1:4096"],
            "paths": { "tmp": "/tmp" }
        })
    };

    // Known 2.5.x
    assert!(
        matches!(check_compatibility(&info("2.5.1"), None), Compatibility::Supported { version, .. } if version == "2.5.1")
    );
    assert!(
        matches!(check_compatibility(&info("2.5.12"), None), Compatibility::Supported { version, .. } if version == "2.5.12")
    );

    // Known 0.0.0-dev-<n> needs valid shape
    assert!(matches!(
        check_compatibility(&info("0.0.0-dev-1441"), Some(&valid_active)),
        Compatibility::Supported { version, .. } if version == "0.0.0-dev-1441"
    ));
    assert!(matches!(
        check_compatibility(&info("0.0.0-dev-1441"), Some(&bad_active)),
        Compatibility::Unsupported { .. }
    ));

    // Other major version 2: allowed only with expected shapes
    assert!(matches!(
        check_compatibility(&info("2.6.0"), Some(&valid_active)),
        Compatibility::Supported { version, .. } if version == "2.6.0"
    ));
    assert!(matches!(check_compatibility(&info("2.6.0"), Some(&bad_active)), Compatibility::Unsupported { .. }));
    assert!(matches!(
        check_compatibility(&json!({ "version": "2.6.0" }), Some(&valid_active)),
        Compatibility::Unsupported { .. }
    ));

    // Non-2 major or bare dev -> Unsupported
    for bad in ["1.9.0", "3.0.0", "0.0.0-dev", "0.1.0", "unknown"] {
        assert!(
            matches!(check_compatibility(&info(bad), Some(&valid_active)), Compatibility::Unsupported { .. }),
            "expected Unsupported for {bad}"
        );
    }
}

#[test]
fn revert_writes_recheck_the_boundary_at_the_server_before_transmitting() {
    let dir = Scratch::created("oc-boundary-preflight");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("local-secret", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/session/ses_1", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_1", "revert": {"messageID": "msg_new", "files": []}}}),
    });
    let cfg = fast_config(reg_path);
    let client = cfg.client(cfg.read_registration().unwrap());
    let expected =
        crate::opencode_chat::session::actions::parse_revert(&json!({"messageID": "msg_old", "files": []})).unwrap();
    let cancel = CancelHandle::new();
    for (request, tag) in [
        (
            Request::CommitRevertPrompt {
                session: "ses_1".into(),
                id: "msg_prompt".into(),
                text: "draft".into(),
                expected: expected.clone(),
            },
            "RevertChanged",
        ),
        (Request::RevertClear { session: "ses_1".into(), expected }, "RevertChanged"),
        (Request::Prompt { session: "ses_1".into(), id: "msg_normal".into(), text: "draft".into() }, "RevertStaged"),
        (Request::RunCommand { session: "ses_1".into(), name: "review".into(), text: "src".into() }, "RevertStaged"),
        (Request::Compact { session: "ses_1".into() }, "RevertStaged"),
    ] {
        assert!(
            matches!(client.call(&request, &cancel), Err(RequestError::Refused { status: 409, tag: actual, .. }) if actual == tag)
        );
    }
    assert_eq!(server.requests().len(), 5, "only the five session reads may reach OpenCode");
    assert!(server.requests().iter().all(|req| req.method == "GET"));
}

#[test]
fn history_stops_retrying_when_a_smaller_page_fits() {
    let dir = Scratch::created("oc-history-page");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw", "2.5.1");
    server.write_registration(&reg_path);
    let mut cfg = fast_config(reg_path);
    cfg.max_response_bytes = 512;
    let client = cfg.client(cfg.read_registration().unwrap());
    let path = "/api/session/ses_1/message";
    server.on_next("GET", path, ResponseAction::Oversized { status: 200, size: 2048 });
    let body = json!({"data":[{"id":"msg_1","type":"user","text":"small","files":[{"mime":"image/png","data":"AQID"}]}],"cursor":{"next":"earlier"}});
    server.on_next("GET", path, ResponseAction::Json { status: 200, body: body.clone() });
    let result =
        client.call(&Request::Messages { session: "ses_1".into(), cursor: None }, &CancelHandle::new()).unwrap();
    assert_eq!(result, body);
    assert_eq!(server.requests()[1].query, "order=desc&limit=50");
}

#[test]
fn history_halves_pages_then_keeps_the_caption_and_cursor_of_an_oversized_message() {
    let dir = Scratch::created("oc-history-size");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw", "2.5.1");
    server.write_registration(&reg_path);
    let mut cfg = fast_config(reg_path);
    cfg.max_response_bytes = 512;
    let client = cfg.client(cfg.read_registration().unwrap());
    let path = "/api/session/ses_1/message";
    let request = Request::Messages { session: "ses_1".into(), cursor: Some("old+page".into()) };
    let large = json!({"data":[{"id":"msg_1","type":"user","text":"keep me","files":[{"mime":"image/png","data":"AAAA".repeat(1024)}]}],"cursor":{"next":"earlier"}});
    server.on("GET", path, move |_| ResponseAction::Json { status: 200, body: large.clone() });
    let result = client.call(&request, &CancelHandle::new()).unwrap();
    let text = result["data"][0]["text"].as_str().unwrap();
    assert_eq!(text, "keep me");
    assert_eq!(result["data"][0]["picturesUnavailable"], true);
    assert_eq!(result["cursor"]["next"], "earlier");
    let queries: Vec<_> = server.requests().into_iter().map(|r| r.query).collect();
    assert_eq!(queries, [100, 50, 25, 12, 6, 3, 1].map(|n| format!("cursor=old%2Bpage&limit={n}")));
}

#[test]
fn http_401_redirect_oversized_empty_204_and_cut_bodies() {
    let dir = Scratch::created("oc-http-errors");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("correct-secret-42", "2.5.1");
    server.write_registration(&reg_path);

    let mut cfg = fast_config(reg_path.clone());
    cfg.max_response_bytes = 1024;
    let reg = cfg.read_registration().unwrap();
    let client = cfg.client(reg.clone());
    let cancel = CancelHandle::new();

    // 204 No Content -> Value::Null
    server.on_next("POST", "/api/session/ses_1/agent", ResponseAction::Empty { status: 204 });
    let res = client.call(&Request::SetAgent { session: "ses_1".into(), agent: "plan".into() }, &cancel).unwrap();
    assert_eq!(res, Value::Null);

    // 302 redirect is refused, never followed.
    server.on_next(
        "GET",
        "/api/session/ses_1",
        ResponseAction::Redirect { status: 302, location: "http://127.0.0.1:1/evil".into() },
    );
    let err = client.call(&Request::Session { session: "ses_1".into() }, &cancel).unwrap_err();
    assert!(matches!(err, RequestError::Unreadable(ref s) if s.contains("302")));

    // Oversized response -> Unreadable.
    server.on_next("GET", "/api/session/ses_1", ResponseAction::Oversized { status: 200, size: 4096 });
    let err = client.call(&Request::Session { session: "ses_1".into() }, &cancel).unwrap_err();
    assert!(matches!(err, RequestError::Unreadable(_)));

    // Cut mid-body -> Lost.
    server.on_next(
        "GET",
        "/api/session/ses_1",
        ResponseAction::CutMidBody { status: 200, declared_len: 500, partial: b"{\"data\":".to_vec() },
    );
    let err = client.call(&Request::Session { session: "ses_1".into() }, &cancel).unwrap_err();
    assert_eq!(err, RequestError::Lost);

    // Wrong password -> 401 Refused with OpenCode's _tag and message.
    server.set_password("rotated-password");
    let err = client.call(&Request::Active, &cancel).unwrap_err();
    assert_eq!(
        err,
        RequestError::Refused {
            status: 401,
            tag: "UnauthorizedError".into(),
            message: "Authentication required".into(),
        }
    );
}

#[test]
fn not_sent_vs_lost_is_strict_and_effectful_requests_are_never_retried() {
    let dir = Scratch::created("oc-notsent-lost");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/session/ses_1", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": {"id": "ses_1"}}),
    });
    let cfg = fast_config(reg_path);
    let client = cfg.client(cfg.read_registration().unwrap());

    // 1. Cancellation before any connection -> NotSent.
    let cancelled = CancelHandle::new();
    cancelled.cancel();
    let err = client
        .call(&Request::Prompt { session: "ses_1".into(), id: "msg_1".into(), text: "hi".into() }, &cancelled)
        .unwrap_err();
    assert_eq!(err, RequestError::NotSent);
    assert!(server.requests().is_empty());

    // 2. A lost preflight reply could not have admitted the prompt. Block the write.
    let cancel = CancelHandle::new();
    server.cut_next_connections_before_read(1);
    let err = client
        .call(&Request::Prompt { session: "ses_1".into(), id: "msg_2".into(), text: "hi".into() }, &cancel)
        .unwrap_err();
    assert!(matches!(err, RequestError::Refused { tag, .. } if tag == "SessionNotVerified"));
    assert!(server.requests().iter().all(|r| r.method != "POST"));

    // 3. Server reads the request and cuts BEFORE responding -> Lost, and NEVER retried!
    server.on_next("POST", "/api/session/ses_1/prompt", ResponseAction::CutAfterRead);
    let err = client
        .call(&Request::Prompt { session: "ses_1".into(), id: "msg_3".into(), text: "once".into() }, &cancel)
        .unwrap_err();
    assert_eq!(err, RequestError::Lost);
    let prompt_hits =
        server.requests().into_iter().filter(|r| r.method == "POST" && r.path == "/api/session/ses_1/prompt").count();
    assert_eq!(prompt_hits, 1, "effectful prompt must never be retried automatically");
}

#[test]
fn password_never_appears_in_debug_or_error_text() {
    let secret_str = "super-secret-opencode-pw-987654";
    let b64 = base64::engine::general_purpose::STANDARD.encode(format!("opencode:{secret_str}"));

    let secret = Secret::new(secret_str.into());
    let debug_secret = format!("{secret:?}");
    assert!(!debug_secret.contains(secret_str));
    assert!(!debug_secret.contains(&b64));

    let dir = Scratch::created("oc-redact");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start(secret_str, "2.5.1");
    server.write_registration(&reg_path);

    let cfg = fast_config(reg_path);
    let reg = cfg.read_registration().unwrap();
    let client = cfg.client(reg.clone());

    let reg_dbg = format!("{reg:?}");
    let client_dbg = format!("{client:?}");
    assert!(!reg_dbg.contains(secret_str));
    assert!(!reg_dbg.contains(&b64));
    assert!(!client_dbg.contains(secret_str));
    assert!(!client_dbg.contains(&b64));

    // Check errors from 401, redirect, cut, and closed port.
    let cancel = CancelHandle::new();
    server.set_password("other-pw");
    let e401 = format!("{:?}", client.call(&Request::Active, &cancel).unwrap_err());
    server.set_password(secret_str);
    server.on_next(
        "GET",
        "/api/session/active",
        ResponseAction::Redirect { status: 302, location: "/elsewhere".into() },
    );
    let e302 = format!("{:?}", client.call(&Request::Active, &cancel).unwrap_err());
    server.on_next("GET", "/api/session/active", ResponseAction::CutAfterRead);
    let ecut = format!("{:?}", client.call(&Request::Active, &cancel).unwrap_err());

    for text in [e401, e302, ecut] {
        assert!(!text.contains(secret_str), "password leaked into error: {text}");
        assert!(!text.contains(&b64), "base64 credential leaked into error: {text}");
    }
}

#[test]
fn sse_parser_handles_split_reads_multiline_data_heartbeats_and_size_limit() {
    let mut parser = SseParser::new(128);
    let stream = b"\xEF\xBB\xBF: heartbeat\r\n\r\ndata: {\"a\":\r\ndata: 1}\n\n";
    // Feed 1 byte at a time to exercise every split boundary including CRLF splits.
    for byte in stream {
        parser.push(std::slice::from_ref(byte)).unwrap();
    }
    assert_eq!(parser.next_frame(), Some(ParsedFrame::Comment));
    assert_eq!(parser.next_frame(), Some(ParsedFrame::Data(b"{\"a\":\n1}".to_vec())));
    assert_eq!(parser.next_frame(), None);

    // Oversized frame rejected immediately.
    let mut small = SseParser::new(16);
    assert_eq!(small.push(b"data: 0123456789abcdef0123456789\n\n"), Err(SseError::FrameTooLarge));
}

#[test]
fn sse_stream_split_frames_heartbeats_silence_and_redirect() {
    let dir = Scratch::created("oc-sse-live");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-sse", "2.5.1");
    server.write_registration(&reg_path);
    let cfg = fast_config(reg_path);
    let reg = cfg.read_registration().unwrap();

    // 1. Redirect refused.
    server.script_sse(SseScript::Redirect(302, "http://127.0.0.1:1/other".into()));
    let err = SseStream::connect(&reg, cfg.sse_connect_timeout, Duration::from_millis(200), 1024, CancelHandle::new())
        .err()
        .expect("redirect must fail");
    assert_eq!(err, SseError::Redirect(302));

    // 2. Split chunks + multiline data, with comment heartbeats interleaved.
    server.script_sse(SseScript::RawChunks(vec![
        (Duration::ZERO, b"data: {\"type\":\"server.con".to_vec()),
        (Duration::ZERO, b"nected\",\"data\":{\"stream\":\"s1\"}}\r\n\r\n".to_vec()),
        (Duration::ZERO, b": heartbeat\n\n".to_vec()),
        (Duration::ZERO, b"data: {\"type\":\"demo\",\ndata: \"val\":42}\n\n".to_vec()),
    ]));
    let cancel = CancelHandle::new();
    let mut stream = SseStream::connect(&reg, cfg.sse_connect_timeout, TEST_TIMEOUT, 1024, cancel.clone()).unwrap();
    let conn = stream.wait_connected().unwrap();
    assert_eq!(conn["type"], "server.connected");
    let ev = stream.next_event().unwrap();
    assert_eq!(ev["type"], "demo");
    assert_eq!(ev["val"], 42);

    // 3. Exercise the silence timeout separately from receiving valid frames under load.
    drop(stream);
    server.script_sse(SseScript::SilentBeforeConnected);
    let mut silent =
        SseStream::connect(&reg, cfg.sse_connect_timeout, Duration::from_millis(250), 1024, cancel).unwrap();
    let err = silent.wait_connected().unwrap_err();
    assert_eq!(err, SseError::Silence);
}

#[test]
fn fixture_playback_works_against_link_client() {
    let dir = Scratch::created("oc-fixture");
    let reg_path = dir.join("service.json");
    // Match the normalized pid (10001) recorded in `01-info-and-auth.jsonl`.
    let server = FakeServer::with_pid("pw-fix", "2.5.1", 10001);
    server.write_registration(&reg_path);

    let fixture = Fixture::load("2.5.1", "01-info-and-auth.jsonl");
    let ws = Path::new(r"C:\work\proj");
    let encoded_ws = super::http::percent_encode(ws.to_str().unwrap());
    fixture.install_http(&server, Some(&encoded_ws));

    let cfg = fast_config(reg_path);
    let reg = cfg.read_registration().unwrap();
    let cancel = CancelHandle::new();

    let ProbeOutcome::Ready { client, version } = probe_server(&cfg, reg, &cancel) else {
        panic!("expected Ready from 2.5.1 fixture");
    };
    assert_eq!(version, "2.5.1");

    let agents = client.call(&Request::Agents { folder: ws.to_path_buf() }, &cancel).unwrap();
    assert!(agents["data"].as_array().is_some_and(|a| a.iter().any(|x| x["id"] == "build")));

    let models = client.call(&Request::Models { folder: ws.to_path_buf() }, &cancel).unwrap();
    assert!(models["data"].as_array().is_some_and(|m| m.iter().any(|x| x["id"] == "stub-alpha")));
}

#[test]
fn probe_detects_pid_mismatch_and_checks_shape_for_dev_and_2x() {
    let dir = Scratch::created("oc-probe-shape");
    let reg_path = dir.join("service.json");
    let server = FakeServer::with_pid("pw-dev", "0.0.0-dev-1441", 5001);
    server.write_registration(&reg_path);
    let cfg = fast_config(reg_path.clone());
    let cancel = CancelHandle::new();

    // Valid dev server with expected /api/session/active shape -> Ready.
    let reg = cfg.read_registration().unwrap();
    assert!(
        matches!(probe_server(&cfg, reg.clone(), &cancel), ProbeOutcome::Ready { version, .. } if version == "0.0.0-dev-1441")
    );

    // Unexpected /api/session/active shape on dev build -> Unsupported.
    server.set_active_body(Some(json!({ "unexpected": true })));
    assert!(matches!(probe_server(&cfg, reg.clone(), &cancel), ProbeOutcome::Unsupported { .. }));
    server.set_active_body(None);

    // PID mismatch between service.json and /api/info -> StaleRegistration.
    let mut stale = reg;
    stale.pid = Some(9999);
    assert!(matches!(probe_server(&cfg, stale, &cancel), ProbeOutcome::StaleRegistration));
}

#[test]
fn start_service_command_uses_sanitized_env_without_pwd() {
    let cmd = super::service::start_service_command(Path::new("fake-opencode"));
    let envs: Vec<(String, Option<String>)> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
        .collect();
    assert!(envs.contains(&("PWD".into(), None)), "PWD must be removed as in opencode_tab::launch");
    assert!(envs.contains(&("ANTHROPIC_API_KEY".into(), None)), "Claude env vars must be removed");
}

#[test]
fn cancel_handle_releases_sockets_after_requests_and_peer_sees_close() {
    use std::sync::Mutex;

    let dir = Scratch::created("oc-cancel-release");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-rel", "2.5.1");
    server.write_registration(&reg_path);
    let mut cfg = fast_config(reg_path);
    cfg.request_timeout = Duration::from_secs(30);
    let reg = cfg.read_registration().unwrap();
    let client = cfg.client(reg);
    let cancel = CancelHandle::new();

    // Run many mixed requests (success, 204, refused 404/401, cut-after-read, cut-mid-body) on one CancelHandle.
    for i in 0..20 {
        match i % 5 {
            0 => {
                assert!(client.call(&Request::Active, &cancel).is_ok());
            }
            1 => {
                server.on_next("POST", "/api/session/ses_1/agent", ResponseAction::Empty { status: 204 });
                assert_eq!(
                    client.call(&Request::SetAgent { session: "ses_1".into(), agent: "plan".into() }, &cancel).unwrap(),
                    Value::Null
                );
            }
            2 => {
                let err = client.call(&Request::Session { session: "missing".into() }, &cancel).unwrap_err();
                assert!(matches!(err, RequestError::Refused { status: 404, .. }));
            }
            3 => {
                server.on_next("GET", "/api/session/ses_1", ResponseAction::CutAfterRead);
                assert_eq!(
                    client.call(&Request::Session { session: "ses_1".into() }, &cancel),
                    Err(RequestError::Lost)
                );
            }
            _ => {
                server.on_next(
                    "GET",
                    "/api/session/ses_1",
                    ResponseAction::CutMidBody { status: 200, declared_len: 200, partial: b"{\"a\":".to_vec() },
                );
                assert_eq!(
                    client.call(&Request::Session { session: "ses_1".into() }, &cancel),
                    Err(RequestError::Lost)
                );
            }
        }
        assert_eq!(cancel.active_streams(), 0, "socket entry leaked after request {i}");
    }

    // While CancelHandle is STILL alive, the fake server must see the peer close right after a request ends.
    let (closed_tx, closed_rx) = mpsc::channel();
    server.on_next(
        "GET",
        "/api/session/active",
        ResponseAction::WaitForPeerClose {
            timeout: TEST_TIMEOUT,
            closed: closed_tx,
            inner: Box::new(ResponseAction::Json { status: 200, body: json!({ "data": {} }) }),
        },
    );
    assert!(client.call(&Request::Active, &cancel).is_ok());
    assert_eq!(cancel.active_streams(), 0);
    assert!(
        closed_rx.recv_timeout(TEST_TIMEOUT).expect("server reported close status"),
        "server did not observe peer close while CancelHandle stayed alive"
    );

    // A failed `try_clone` must refuse registration (leaving 0 entries and closing the stream).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stream = std::net::TcpStream::connect(addr).unwrap();
    let err = cancel.register_with(&stream, |_| Err(std::io::Error::other("simulated clone failure"))).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
    assert_eq!(cancel.active_streams(), 0);

    // Cancel still unblocks a blocked HTTP request immediately.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    server.on_next(
        "GET",
        "/api/session/ses_block",
        ResponseAction::Gate {
            entered: entered_tx,
            release: Arc::new(Mutex::new(release_rx)),
            inner: Box::new(ResponseAction::Json { status: 200, body: json!({ "data": {} }) }),
        },
    );
    let req_cancel = CancelHandle::new();
    let req_cancel_worker = req_cancel.clone();
    let client_worker = client.clone();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = client_worker.call(&Request::Session { session: "ses_block".into() }, &req_cancel_worker);
        let _ = done_tx.send(result);
    });
    entered_rx.recv_timeout(TEST_TIMEOUT).expect("blocked request reached gate");
    assert_eq!(req_cancel.active_streams(), 1);
    req_cancel.cancel();
    let result = done_rx.recv_timeout(TEST_TIMEOUT).expect("cancel must unblock the HTTP request");
    assert_eq!(result, Err(RequestError::Lost));
    assert_eq!(req_cancel.active_streams(), 0);
    let _ = release_tx.send(());
}

#[test]
fn cancel_handle_unblocks_blocked_sse_stream_and_releases_on_drop() {
    let dir = Scratch::created("oc-cancel-sse");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("pw-sse-cancel", "2.5.1");
    server.write_registration(&reg_path);
    let cfg = fast_config(reg_path);
    let reg = cfg.read_registration().unwrap();

    // 1. Dropping an SSE stream normally removes its entry even while CancelHandle stays alive.
    let reusable = CancelHandle::new();
    {
        let mut stream =
            SseStream::connect(&reg, cfg.sse_connect_timeout, Duration::from_secs(5), 1024, reusable.clone()).unwrap();
        let _ = stream.wait_connected().unwrap();
        assert!(server.wait_for_active_sse(1, TEST_TIMEOUT));
        assert_eq!(reusable.active_streams(), 1);
    }
    assert_eq!(reusable.active_streams(), 0);
    assert!(server.wait_for_active_sse(0, TEST_TIMEOUT));

    // 2. Cancelling unblocks a blocked SSE `next_event()` promptly.
    server.script_sse(SseScript::SilentAfterConnected);
    let sse_cancel = CancelHandle::new();
    let mut stream =
        SseStream::connect(&reg, cfg.sse_connect_timeout, Duration::from_secs(30), 1024, sse_cancel.clone()).unwrap();
    let _ = stream.wait_connected().unwrap();
    assert!(server.wait_for_active_sse(1, TEST_TIMEOUT));
    assert_eq!(sse_cancel.active_streams(), 1);

    let (reading_tx, reading_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = reading_tx.send(());
        let result = stream.next_event();
        let _ = done_tx.send((result, stream));
    });
    reading_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    sse_cancel.cancel();
    let (result, stream) = done_rx.recv_timeout(TEST_TIMEOUT).expect("cancel must unblock the SSE reader");
    assert_eq!(result.unwrap_err(), SseError::Cancelled);
    drop(stream);
    assert_eq!(sse_cancel.active_streams(), 0);
    assert!(server.wait_for_active_sse(0, TEST_TIMEOUT), "the peer must observe the cancelled reader's drop");
}

#[test]
fn http_error_body_echoing_password_or_authorization_never_leaks_into_request_error() {
    use base64::Engine as _;

    let secret_pw = "super-secret-pw-9911";
    let basic_b64 = base64::engine::general_purpose::STANDARD.encode(format!("opencode:{secret_pw}"));

    let dir = Scratch::created("oc-link-secret-err");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start(secret_pw, "2.5.1");
    server.write_registration(&reg_path);
    let cfg = fast_config(reg_path);
    let reg = cfg.read_registration().unwrap();
    let client = super::http::HttpClient::new(reg, cfg.connect_timeout, cfg.request_timeout, cfg.max_response_bytes);
    let cancel = CancelHandle::new();

    // 1. Server echoes raw password in `message` and `_tag`.
    server.on_next(
        "GET",
        "/api/session/ses_pw",
        ResponseAction::Json {
            status: 400,
            body: json!({ "_tag": format!("Bad_{secret_pw}"), "message": format!("rejected {secret_pw}") }),
        },
    );
    let err = client.call(&Request::Session { session: "ses_pw".into() }, &cancel).unwrap_err();
    let dbg = format!("{err:?}");
    assert!(!dbg.contains(secret_pw), "raw password must never appear in RequestError: {dbg}");
    assert_eq!(err, RequestError::Refused { status: 400, tag: String::new(), message: String::new() });

    // 2. Server echoes the HTTP Basic Authorization header value (even beyond truncation boundary).
    server.on_next(
        "GET",
        "/api/session/ses_auth",
        ResponseAction::Json {
            status: 500,
            body: json!({
                "_tag": "AuthEchoError",
                "message": format!("{} Authorization: Basic {basic_b64}", "a".repeat(300))
            }),
        },
    );
    let err2 = client.call(&Request::Session { session: "ses_auth".into() }, &cancel).unwrap_err();
    let dbg2 = format!("{err2:?}");
    assert!(!dbg2.contains(&basic_b64), "Basic token must never appear in RequestError: {dbg2}");
    assert_eq!(err2, RequestError::Refused { status: 500, tag: String::new(), message: String::new() });

    // 3. Safe error without credentials still preserves status and clean `_tag`.
    server.on_next(
        "GET",
        "/api/session/ses_ok_err",
        ResponseAction::Json { status: 409, body: json!({ "_tag": "ConflictError", "message": "already exists" }) },
    );
    let err3 = client.call(&Request::Session { session: "ses_ok_err".into() }, &cancel).unwrap_err();
    assert_eq!(
        err3,
        RequestError::Refused { status: 409, tag: "ConflictError".into(), message: "already exists".into() }
    );
}

#[test]
fn session_moved_after_attach_blocks_the_last_prompt_preflight() {
    let dir = Scratch::created("oc-folder-preflight");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("private", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/session/ses_1", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data":{"id":"ses_1","projectID":"proj","location":{"directory":"C:/moved"}}}),
    });
    let config = fast_config(reg_path);
    let client = config.client(config.read_registration().unwrap());
    let prompt = Request::Prompt { session: "ses_1".into(), id: "msg_1".into(), text: "draft".into() };
    let result = client.call_in_location(&prompt, &CancelHandle::new(), Some((Path::new("C:/original"), Some("proj"))));
    assert!(matches!(result, Err(RequestError::Refused { status: 409, .. })));
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

#[test]
fn undo_with_files_rechecks_project_before_writing() {
    let dir = Scratch::created("oc-undo-preflight");
    let reg_path = dir.join("service.json");
    let server = FakeServer::start("private", "2.5.1");
    server.write_registration(&reg_path);
    server.on("GET", "/api/session/ses_1", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data":{"id":"ses_1","projectID":"other","location":{"directory":"C:/repo"}}}),
    });
    let config = fast_config(reg_path);
    let client = config.client(config.read_registration().unwrap());
    let undo = Request::RevertStage { session: "ses_1".into(), message_id: "msg_1".into(), files: true };
    let result = client.call_in_location(&undo, &CancelHandle::new(), Some((Path::new("C:/repo"), Some("proj"))));
    assert!(matches!(result, Err(RequestError::Refused { status: 409, .. })));
    assert_eq!(server.requests().len(), 1);
    assert_eq!(server.requests()[0].method, "GET");
}

#[test]
fn all_folders_pages_are_read_only_and_recheck_project_and_root() {
    let dir = Scratch::created("oc-list");
    let reg = dir.join("service.json");
    let server = FakeServer::start("local", "2.5.1");
    server.write_registration(&reg);
    let config = fast_config(reg);
    let row = json!({"id":"ses_one","title":"History","location":{"directory":dir.join("")},"projectID":"p","time":{"updated":8}});
    let mut child = row.clone();
    child["id"] = json!("ses_child");
    child["parentID"] = json!("ses_one");
    let mut archived = row.clone();
    archived["id"] = json!("ses_archived");
    archived["time"]["archived"] = json!(12);
    let respond = |path: &str, body: Value| server.on_next("GET", path, ResponseAction::Json { status: 200, body });
    let mut invalid_time = row.clone();
    invalid_time["id"] = json!("ses_bad_date");
    invalid_time["time"]["updated"] = json!(u64::MAX / 2);
    respond("/api/session?limit=100", json!({"data":[child,archived,invalid_time],"cursor":{"next":"page+2"}}));
    respond("/api/session?limit=100&cursor=page%2B2", json!({"data":[row]}));
    let rows = super::list_all(config.clone(), TEST_TIMEOUT).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0.id, "ses_one");
    for (key, value) in
        [("projectID", json!("other")), ("parentID", json!("ses_parent")), ("location", json!({"directory":"wrong"}))]
    {
        let mut moved = row.clone();
        moved[key] = value;
        respond("/api/session/ses_one", json!({"data":moved}));
        let target = crate::opencode_chat::types::SessionTarget { id: "ses_one".into(), project: Some("p".into()) };
        assert!(super::verify_listed(config.clone(), rows[0].1.clone(), target, TEST_TIMEOUT).is_err());
    }
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

#[test]
fn all_folders_stalled_page_has_one_deadline() {
    let dir = Scratch::created("oc-list-timeout");
    let reg = dir.join("service.json");
    let server = FakeServer::start("local", "2.5.1");
    server.write_registration(&reg);
    server.on_next(
        "GET",
        "/api/session",
        ResponseAction::Slow { delay: Duration::from_secs(5), inner: Box::new(ResponseAction::Empty { status: 204 }) },
    );
    let start = std::time::Instant::now();
    assert!(super::list_all(fast_config(reg), Duration::from_millis(250)).unwrap_err().contains("timed out"));
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn paste_card_payload_is_one_complete_text_with_byte_ranges() {
    use crate::opencode_chat::types::PromptText;
    let full = "Ç: a\nb\nc\nd 🐈".to_owned();
    let text = PromptText {
        handover: false,
        unavailable: false,
        pictures: Default::default(),
        full: full.clone(),
        pastes: std::iter::once(4..11).collect(),
    };
    let request = Request::Prompt { session: "ses_001".into(), id: "msg_001".into(), text: text.clone() };
    let body = encode_request(&request).unwrap().body.unwrap();
    assert_eq!(body["id"], "msg_001");
    assert_eq!(body["text"], full);
    assert_eq!(body["metadata"]["claudeSwitchPastes"], json!([[4, 11]]));
    assert!(body["metadata"]["claudeSwitchPasteHash"].is_string());
    assert_eq!(PromptText::read(&body), text);
}

#[test]
fn paste_card_metadata_is_all_or_nothing() {
    use crate::opencode_chat::types::{MAX_PROMPT_BYTES, PromptText};
    let text = PromptText {
        handover: false,
        unavailable: false,
        pictures: Default::default(),
        full: "a\nb\nc\ndÇe\nf\ng\nh".into(),
        pastes: vec![0..7, 9..16],
    };
    let mut body = text.payload("msg_001");
    assert_eq!(PromptText::read(&body), text);
    for bad in [
        json!([[0, 7], [6, 16]]),
        json!([[9, 16], [0, 7]]),
        json!([[0, 7], [9, 17]]),
        json!([[0, 7], [8, 16]]),
        json!([[0, 7], [9, 10]]),
        json!([[0, 7], [16, 9]]),
        json!([[0, 7], [9]]),
        json!([[0, 7], null]),
        json!([[0, 7], [-1, 16]]),
    ] {
        if let Ok(pairs) = serde_json::from_value::<Vec<[usize; 2]>>(bad.clone()) {
            let ranges: Vec<_> = pairs.into_iter().map(|[a, b]| a..b).collect();
            body["metadata"]["claudeSwitchPasteHash"] = json!(PromptText::paste_hash(&text.full, &ranges));
        }
        body["metadata"]["claudeSwitchPastes"] = bad;
        assert_eq!(PromptText::read(&body), PromptText::from(text.full.clone()));
    }
    let mut stale = text.payload("msg_001");
    stale["metadata"]["claudeSwitchPastes"] = json!([[0, 9], [9, 16]]);
    assert!(PromptText::read(&stale).pastes.is_empty());
    let mut stale = text.payload("msg_001");
    stale["text"] = json!(text.full.replace('e', "x"));
    assert_eq!(PromptText::read(&stale), PromptText::from(stale["text"].as_str().unwrap()));
    stale["text"] = json!(text.full);
    stale["metadata"]["claudeSwitchPasteHash"] = Value::Null;
    assert!(PromptText::read(&stale).pastes.is_empty());

    for (count, padding) in [(4096, 0), (2, MAX_PROMPT_BYTES)] {
        let full = "a\nb\nc\nd".repeat(count) + &" ".repeat(padding);
        let pairs: Vec<_> = (0..count).map(|i| [7 * i, 7 * i + 7]).collect();
        let ranges: Vec<_> = pairs.iter().map(|&[a, b]| a..b).collect();
        let body = json!({"text":full,"metadata":{"claudeSwitchPastes":pairs,
            "claudeSwitchPasteHash":PromptText::paste_hash(&full,&ranges)}});
        assert_eq!(PromptText::read(&body), PromptText::from(full));
    }
}
