//! Full-stack tests through `FakeServer` -> `Hub` -> `Chat` -> `OpenCodePane` -> `AppState` tab.
//!
//! Uses isolated temporary `service.json` files and in-process loopback sockets only; never runs
//! `opencode`, never touches `~/.local/state/opencode`, and never opens a desktop window.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::transcript::ItemKind;
use mdshared_text::Bitmap;
use mdshared_ui::gfx::{Gfx, Painter, Rect};
use mdshared_ui::host::{Button, KeyPress};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::DARK;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::opencode_chat::fake_server::{FakeServer, ResponseAction, TEST_TIMEOUT};
use crate::opencode_chat::hub::{Hub, HubConfig};
use crate::opencode_chat::link::LinkConfig;
use crate::opencode_chat::session::Chat;
use crate::opencode_chat::types::{Attach, LinkState, RunState, SendState, Unsent};
use crate::view::opencode::OpenCodePane;

fn fast_hub_config(service_path: PathBuf) -> HubConfig {
    let link = LinkConfig {
        registration_path: Some(service_path),
        registration_retry_attempts: 2,
        registration_retry_delay: Duration::from_millis(5),
        connect_timeout: TEST_TIMEOUT,
        request_timeout: TEST_TIMEOUT,
        sse_connect_timeout: TEST_TIMEOUT,
        sse_silence_timeout: Duration::from_secs(30),
        start_server: Arc::new(|| Err("start disabled in test".into())),
        ..LinkConfig::default()
    };
    HubConfig {
        link,
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(80),
        start_grace: Duration::from_millis(300),
        magic_context: crate::opencode_chat::magic_context::Storage::Disabled,
        ..HubConfig::default()
    }
}

fn key(name: KeyName) -> KeyPress {
    KeyPress { name: Some(name), mods: Mods::default(), text: None, repeat: false }
}

fn draw_pane_offscreen(pane: &mut OpenCodePane, now: Instant) -> Bitmap {
    let mut bmp = Bitmap::new(900, 720);
    let mut gfx = Gfx::new();
    let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
    pane.draw(&mut p, &DARK, Rect::new(0.0, 0.0, 900.0, 720.0), now, false, true);
    bmp
}

fn wait_until(timeout: Duration, mut step: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if step() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    step()
}

fn drain_tab_until(st: &mut AppState, tab_id: u64, timeout: Duration, mut pred: impl FnMut(&dyn ChatPane) -> bool) {
    let ok = wait_until(timeout, || {
        st.drain_opencode_chats(Instant::now());
        st.tabs.get(tab_id).and_then(|t| t.opencode_chat.as_deref()).is_some_and(&mut pred)
    });
    assert!(ok, "timed out waiting for tab condition");
}

fn drain_pane_until(pane: &mut OpenCodePane, timeout: Duration, mut pred: impl FnMut(&OpenCodePane) -> bool) {
    let ok = wait_until(timeout, || {
        pane.drain();
        pred(pane)
    });
    assert!(ok, "timed out waiting for pane condition");
}

fn wire_standard_routes(server: &FakeServer, folder: &std::path::Path, messages_json: Arc<Mutex<Vec<Value>>>) {
    let sessions: Arc<Mutex<std::collections::HashSet<String>>> =
        Arc::new(Mutex::new(["ses_1", "ses_saved"].into_iter().map(str::to_owned).collect()));
    let sessions_post = Arc::clone(&sessions);
    server.on("GET", "/api/agent", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": [{"id": "build", "name": "Build", "mode": "primary", "hidden": false}]}),
    });
    server.on("GET", "/api/model", |_| ResponseAction::Json {
        status: 200,
        body: json!({"data": [{"id": "stub-1", "providerID": "stub", "name": "Stub 1", "enabled": true, "variants": []}]}),
    });
    server.stub_chat_catalogs();
    server.on("POST", "/api/session", move |req| {
        let body = req.json().unwrap_or_default();
        let id = body["id"].as_str().unwrap_or("ses_created").to_owned();
        sessions_post.lock().unwrap().insert(id.clone());
        ResponseAction::Json {
            status: 200,
            body: json!({"data": {"id": id, "projectID": "proj_1", "title": "Native Chat"}}),
        }
    });
    let folder = folder.to_owned();
    server.on("GET", "/api/session*", move |req| {
        if req.path == "/api/session/active" {
            return ResponseAction::Json { status: 200, body: json!({"data": {}}) };
        }
        if req.path.ends_with("/message") {
            let data = messages_json.lock().unwrap().clone();
            return ResponseAction::Json { status: 200, body: json!({"data": data}) };
        }
        if req.path.ends_with("/inbox")
            || req.path.ends_with("/permission")
            || req.path.ends_with("/form")
            || req.path.ends_with("/diff")
            || req.query.contains("parentID=")
        {
            return ResponseAction::Json { status: 200, body: json!({"data": []}) };
        }
        if req.path.contains("/message/") {
            return ResponseAction::Json { status: 404, body: json!({"_tag": "MessageNotFoundError"}) };
        }
        let sid = req.path.trim_start_matches("/api/session/").split('/').next().unwrap_or("ses_1");
        if !sessions.lock().unwrap().contains(sid) {
            return ResponseAction::Json {
                status: 404,
                body: json!({"_tag": "SessionNotFoundError", "message": "not found"}),
            };
        }
        ResponseAction::Json {
            status: 200,
            body: json!({"data": {"id": sid, "location":{"directory":folder}, "projectID": "proj_1", "title": "Native Chat"}}),
        }
    });
    server.on("POST", "/api/session/*", |req| {
        if req.path.ends_with("/prompt") {
            let body = req.json().unwrap_or_default();
            let id = body["id"].as_str().unwrap_or("msg_1");
            return ResponseAction::Json { status: 202, body: json!({"data": {"id": id, "queued": true}}) };
        }
        if req.path.ends_with("/interrupt") {
            return ResponseAction::Json { status: 200, body: json!({"data": {"interrupted": true}}) };
        }
        if req.path.ends_with("/reply") {
            return ResponseAction::Empty { status: 204 };
        }
        ResponseAction::Json { status: 200, body: json!({"data": {}}) }
    });
}

#[test]
fn full_stack_tab_and_pane_lifecycle_through_fake_server() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let service_path = tmp.path().join("service.json");

    let server = FakeServer::start("test-secret-pw", "2.5.1");
    server.write_registration(&service_path);
    let stored_messages: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    wire_standard_routes(&server, &folder, Arc::clone(&stored_messages));

    let hub = Arc::new(Hub::with_config(fast_hub_config(service_path)));

    // 1. Open a real AppState tab wired to Hub + Chat + OpenCodePane.
    let mut st = demo();
    let hub_for_tab = Arc::clone(&hub);
    st.opencode_pane_factory = Some(Box::new(move |attach, draft, wake| {
        let pane_attach = attach.clone();
        let port = hub_for_tab.open(attach.clone(), Box::new(Chat::new(attach)), move || wake());
        Box::new(OpenCodePane::with_attach(port, pane_attach, draft.unwrap_or_default()))
    }));
    let tab_id = st.open_opencode_chat_tab(Attach { folder: folder.clone(), ..Default::default() }, None).unwrap();
    assert!(server.wait_for_sse_connections(1, TEST_TIMEOUT));

    // Wait for Agents/Models sync and LinkState::Ready via real AppState drain.
    assert!(server.wait_for_requests(TEST_TIMEOUT, |rs| {
        rs.iter().any(|r| r.path == "/api/agent") && rs.iter().any(|r| r.path == "/api/model")
    }));
    // The planned-session probe can finish after the catalog. Submit through the real pane
    // once it accepts Send and keep the staged outcome for the host checkpoint.
    let now = Instant::now();
    let pane = st.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap();
    let _ = pane.paste(now, "Hello OpenCode", None);
    let mut staged = None;
    assert!(
        wait_until(TEST_TIMEOUT, || {
            st.drain_opencode_chats(Instant::now());
            let pane = st.tabs.get_mut(tab_id).unwrap().opencode_chat.as_mut().unwrap();
            let out = pane.key(Instant::now(), &key(KeyName::Enter));
            if out.checkpoint_send {
                staged = Some(out);
            }
            staged.is_some()
        }),
        "first send stages id+planned_session for checkpoint before dispatch"
    );
    st.finish_opencode_input(tab_id, now, staged.unwrap());

    // Session created and prompt sent!
    assert!(server.wait_for_requests(TEST_TIMEOUT, |rs| {
        rs.iter().any(|r| r.method == "POST" && r.path == "/api/session")
            && rs.iter().any(|r| r.method == "POST" && r.path.ends_with("/prompt"))
    }));
    let prompt_req =
        server.requests().into_iter().find(|r| r.method == "POST" && r.path.ends_with("/prompt")).expect("prompt req");
    let session_id = prompt_req.path.trim_start_matches("/api/session/").trim_end_matches("/prompt").to_owned();
    let first_msg_id = prompt_req.json().unwrap()["id"].as_str().unwrap().to_owned();

    // Deliver the first message via SSE; tab learns the session id.
    server.push_event(&json!({
        "id": "ev_enq_1",
        "type": "session.inbox.enqueued",
        "data": {"sessionID": session_id, "inboxID": first_msg_id, "item": {"type": "user", "payload": {"text": "Hello OpenCode"}}}
    }));
    server.push_event(&json!({
        "id": "ev_del_1",
        "type": "session.inbox.delivered",
        "data": {"sessionID": session_id, "inboxID": first_msg_id}
    }));
    drain_tab_until(&mut st, tab_id, TEST_TIMEOUT, |p| p.attach().session.as_deref() == Some(&session_id));
    assert_eq!(st.tabs.get(tab_id).unwrap().opencode_chat_session().as_deref(), Some(session_id.as_str()));

    // Now test the remaining rich pane interactions directly on an OpenCodePane attached to the
    // same session & Hub so we can inspect Model items, Status, asks cards, and button rects.
    let attach_existing = Attach {
        folder,
        session: Some(session_id.clone()),
        planned_session: None,
        project: Some("proj_1".into()),
        unsent: Vec::new(),
    };
    stored_messages.lock().unwrap().push(json!({
        "id": first_msg_id,
        "type": "user",
        "time": {"created": 1_700_000_000_000i64},
        "text": "Hello OpenCode"
    }));
    let port = hub.open(attach_existing.clone(), Box::new(Chat::new(attach_existing)), || {});
    let mut pane = OpenCodePane::new(port, tmp.path().join("project"), String::new());
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| {
        matches!(p.status().link, LinkState::Ready { .. }) && !p.model_items().is_empty()
    });
    // First message shown exactly once.
    let user_count = pane
        .model_items()
        .iter()
        .filter(|i| matches!(&i.kind, ItemKind::Prompt { text, .. } if text == "Hello OpenCode"))
        .count();
    assert_eq!(user_count, 1, "first user message must appear once");

    // 2. Live streaming answer.
    server.push_event(&json!({
        "id": "ev_run_1",
        "type": "session.execution.started",
        "data": {"sessionID": session_id}
    }));
    server.push_event(&json!({
        "id": "ev_step_1",
        "type": "session.step.started",
        "data": {"sessionID": session_id, "assistantMessageID": "msg_asst_1", "started": 1_700_000_001_000i64}
    }));
    server.push_event(&json!({
        "id": "ev_txt_s",
        "type": "session.text.started",
        "data": {"sessionID": session_id, "assistantMessageID": "msg_asst_1", "ordinal": 0}
    }));
    server.push_event(&json!({
        "id": "ev_txt_d1",
        "type": "session.text.delta",
        "data": {"sessionID": session_id, "assistantMessageID": "msg_asst_1", "ordinal": 0, "delta": "Working on "}
    }));
    server.push_event(&json!({
        "id": "ev_txt_d2",
        "type": "session.text.delta",
        "data": {"sessionID": session_id, "assistantMessageID": "msg_asst_1", "ordinal": 0, "delta": "your request."}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| {
        p.status().run == RunState::Running
            && p.model_items()
                .iter()
                .any(|i| matches!(&i.kind, ItemKind::Assistant { markdown, .. } if markdown.contains("Working on your request.")))
    });

    // 3. Message sent during running turn -> Queued, then delivered.
    let now = Instant::now();
    pane.text("Follow up while busy", now);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, now);
    assert!(server.wait_for_requests(TEST_TIMEOUT, |rs| {
        rs.iter().any(|r| {
            r.method == "POST"
                && r.path.ends_with("/prompt")
                && r.json().and_then(|v| v["text"].as_str().map(str::to_owned)).as_deref()
                    == Some("Follow up while busy")
        })
    }));
    let queued_id = server
        .requests()
        .into_iter()
        .rev()
        .find(|r| r.method == "POST" && r.path.ends_with("/prompt"))
        .unwrap()
        .json()
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    server.push_event(&json!({
        "id": "ev_q_enq",
        "type": "session.inbox.enqueued",
        "data": {"sessionID": session_id, "inboxID": queued_id, "item": {"type": "user", "payload": {"text": "Follow up while busy"}}}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| {
        p.status().outgoing.iter().any(|o| o.id == queued_id && o.state == SendState::Queued)
    });
    server.push_event(&json!({
        "id": "ev_q_del",
        "type": "session.inbox.delivered",
        "data": {"sessionID": session_id, "inboxID": queued_id}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| {
        p.status().outgoing.is_empty()
            && p.model_items()
                .iter()
                .any(|i| matches!(&i.kind, ItemKind::Prompt { text, .. } if text == "Follow up while busy"))
    });

    // 4. Stop button interrupts the running turn.
    draw_pane_offscreen(&mut pane, now);
    let stop_r = pane.stop_button_rect().expect("Stop button visible while running with empty box");
    pane.pointer_press(stop_r.cx(), stop_r.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(stop_r.cx(), stop_r.cy(), Button::Left, Mods::default(), now);
    assert!(server.wait_for_requests(TEST_TIMEOUT, |rs| {
        rs.iter().any(|r| r.method == "POST" && r.path.ends_with("/interrupt"))
    }));
    server.push_event(&json!({
        "id": "ev_int",
        "type": "session.execution.interrupted",
        "data": {"sessionID": session_id}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| p.status().run == RunState::Idle);

    // 5a. Permission allowed (Once); typing/Escape in composer while visible does NOT answer it.
    server.push_event(&json!({
        "id": "ev_per_1",
        "type": "permission.asked",
        "data": {"id": "per_allow", "sessionID": session_id, "action": "shell", "resources": ["cargo check"], "save": ["cargo *"]}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| p.status().asks.len() == 1);
    draw_pane_offscreen(&mut pane, Instant::now());
    let armed = Instant::now() + Duration::from_millis(600);
    pane.text("draft stays safe", armed);
    pane.key(Some(&KeyName::Escape), Mods::default(), None, false, armed);
    assert_eq!(pane.draft(), "draft stays safe");
    assert!(
        !server.requests().iter().any(|r| r.path.contains("/permission/per_allow/reply")),
        "Escape in composer must never reject permission"
    );
    // Tab into card (AllowOnce) + Enter -> sends {"decision":"once"}.
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed);
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed);
    assert!(server.wait_for_requests(TEST_TIMEOUT, |rs| {
        rs.iter()
            .any(|r| r.path.ends_with("/permission/per_allow/reply") && r.json() == Some(json!({"decision": "once"})))
    }));
    server.push_event(&json!({
        "id": "ev_per_1_rep",
        "type": "permission.replied",
        "data": {"sessionID": session_id, "requestID": "per_allow", "reply": "once"}
    }));
    // A replied event can close the card before our HTTP result arrives.
    // Only our successful send clears the corresponding draft.
    let answer_finished = |p: &OpenCodePane| p.status().asks.is_empty() && p.status().answers.in_flight.is_empty();
    drain_pane_until(&mut pane, TEST_TIMEOUT, answer_finished);

    // 5b. Permission rejected WITH a reason -> {"decision":"reject","message":"Run only unit tests"}.
    server.push_event(&json!({
        "id": "ev_per_2",
        "type": "permission.asked",
        "data": {"id": "per_reject", "sessionID": session_id, "action": "shell", "resources": ["cargo test"], "save": []}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| p.status().asks.len() == 1);
    draw_pane_offscreen(&mut pane, Instant::now());
    let armed2 = Instant::now() + Duration::from_millis(600);
    // Shift+Tab enters the last focus stop on the permission card: RejectField.
    let shift = Mods { shift: true, ..Mods::default() };
    pane.key(Some(&KeyName::Tab), shift, None, false, armed2);
    pane.text("Run only unit tests", armed2);
    assert!(pane.answers().unwrap().has_drafts());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed2);
    assert!(server.wait_for_requests(TEST_TIMEOUT, |rs| {
        rs.iter().any(|r| {
            r.path.ends_with("/permission/per_reject/reply")
                && r.json() == Some(json!({"decision": "reject", "message": "Run only unit tests"}))
        })
    }));
    server.push_event(&json!({
        "id": "ev_per_2_rep",
        "type": "permission.replied",
        "data": {"sessionID": session_id, "requestID": "per_reject", "reply": "reject"}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, answer_finished);
    assert!(!pane.answers().unwrap().has_drafts());

    // 6. Question answered (FormReply).
    server.push_event(&json!({
        "id": "ev_frm_1",
        "type": "form.created",
        "data": {
            "form": {
                "id": "frm_1",
                "sessionID": session_id,
                "title": "Pick test target",
                "fields": [{
                    "key": "target",
                    "title": "Target",
                    "required": true,
                    "type": "string"
                }]
            }
        }
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| p.status().asks.len() == 1);
    draw_pane_offscreen(&mut pane, Instant::now());
    let armed3 = Instant::now() + Duration::from_millis(600);
    // The first Tab visits the form title, then Tab focuses the answer field.
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed3);
    pane.key(Some(&KeyName::Tab), Mods::default(), None, false, armed3);
    pane.text("unit-suite", armed3);
    assert!(pane.answers().unwrap().has_drafts());
    pane.key(Some(&KeyName::Enter), Mods::default(), None, false, armed3);
    assert!(server.wait_for_requests(TEST_TIMEOUT, |rs| {
        rs.iter().any(|r| {
            r.path.ends_with("/form/frm_1/reply") && r.json() == Some(json!({"answer": {"target": "unit-suite"}}))
        })
    }));
    server.push_event(&json!({
        "id": "ev_frm_1_rep",
        "type": "form.replied",
        "data": {"sessionID": session_id, "id": "frm_1"}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, answer_finished);
    assert!(!pane.answers().unwrap().has_drafts());

    // 7. Connection lost and back in mid-answer: conversation + draft stay, reconnect recovers full text.
    server.push_event(&json!({
        "id": "ev_run_2",
        "type": "session.execution.started",
        "data": {"sessionID": session_id}
    }));
    server.push_event(&json!({
        "id": "ev_step_2",
        "type": "session.step.started",
        "data": {"sessionID": session_id, "assistantMessageID": "msg_asst_2", "started": 1_700_000_010_000i64}
    }));
    server.push_event(&json!({
        "id": "ev_txt2_s",
        "type": "session.text.started",
        "data": {"sessionID": session_id, "assistantMessageID": "msg_asst_2", "ordinal": 0}
    }));
    server.push_event(&json!({
        "id": "ev_txt2_d",
        "type": "session.text.delta",
        "data": {"sessionID": session_id, "assistantMessageID": "msg_asst_2", "ordinal": 0, "delta": "First half..."}
    }));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| {
        p.model_items()
            .iter()
            .any(|i| matches!(&i.kind, ItemKind::Assistant { markdown, .. } if markdown.contains("First half...")))
    });

    // Store the completed answer on the server for the reconnect sync, then cut the SSE stream.
    stored_messages.lock().unwrap().push(json!({
        "id": "msg_asst_2",
        "type": "assistant",
        "time": {"created": 1_700_000_010_000i64, "completed": 1_700_000_012_000i64},
        "content": [{"type": "text", "text": "First half... and finished after reconnect!"}]
    }));
    let prev_sse = server.sse_connection_count();
    server.set_auto_server_connected(false);
    server.cut_sse();
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| matches!(p.status().link, LinkState::Lost));
    assert_eq!(pane.draft(), "draft stays safe", "draft survives disconnect");
    assert!(!pane.model_items().is_empty(), "conversation stays readable while disconnected");

    // Reconnects automatically and loads the completed answer.
    assert!(server.wait_for_sse_connections(prev_sse + 1, TEST_TIMEOUT));
    server.push_event(&json!({"id": "ev_reconnect", "type": "server.connected", "data": {"stream": "reconnect"}}));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| {
        matches!(p.status().link, LinkState::Ready { .. })
            && p.model_items().iter().any(|i| {
                matches!(&i.kind, ItemKind::Assistant { markdown, .. } if markdown.contains("finished after reconnect!"))
            })
    });
}

#[test]
fn full_stack_no_server_failing_start_and_malformed_service_json() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let service_path = tmp.path().join("service.json");

    // 1. Absent service.json with a failing start_server hook.
    let mut cfg = fast_hub_config(service_path.clone());
    cfg.link.start_server = Arc::new(|| Err("opencode binary not found on PATH".into()));
    let hub = Hub::with_config(cfg);
    let attach = Attach { folder: folder.clone(), ..Default::default() };
    let port = hub.open(attach.clone(), Box::new(Chat::new(attach)), || {});
    let mut pane = OpenCodePane::new(port, folder.clone(), String::new());
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| matches!(p.status().link, LinkState::NoServer { why: None }));

    // Clicking "Start OpenCode" invokes start_service and surfaces the failure reason.
    let now = Instant::now();
    let mut bmp = Bitmap::new(900, 720);
    let mut gfx = Gfx::new();
    let start_rect = {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &DARK, Rect::new(0.0, 0.0, 900.0, 720.0), now, false, true);
        pane.start_server_rect(&mut p).expect("Start OpenCode button")
    };
    pane.pointer_press(start_rect.cx(), start_rect.cy(), Button::Left, 1, Mods::default(), now);
    pane.pointer_release(start_rect.cx(), start_rect.cy(), Button::Left, Mods::default(), now);

    drain_pane_until(
        &mut pane,
        TEST_TIMEOUT,
        |p| matches!(&p.status().link, LinkState::NoServer { why: Some(msg) } if msg.contains("opencode binary not found")),
    );
    // Button stays available after failure so the user can retry.
    let start_rect_after = {
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        pane.draw(&mut p, &DARK, Rect::new(0.0, 0.0, 900.0, 720.0), now, false, true);
        pane.start_server_rect(&mut p)
    };
    assert!(start_rect_after.is_some(), "Start OpenCode remains clickable after failed start");

    // 2. Malformed service.json also surfaces a clear reason in LinkState::NoServer.
    let bad_path = tmp.path().join("bad_service.json");
    std::fs::write(&bad_path, "{not valid json").unwrap();
    let hub2 = Hub::with_config(fast_hub_config(bad_path));
    let attach2 = Attach { folder: folder.clone(), ..Default::default() };
    let port2 = hub2.open(attach2.clone(), Box::new(Chat::new(attach2)), || {});
    let mut pane2 = OpenCodePane::new(port2, folder, String::new());
    drain_pane_until(
        &mut pane2,
        TEST_TIMEOUT,
        |p| matches!(&p.status().link, LinkState::NoServer { why: Some(msg) } if msg.contains("service.json")),
    );
}

#[test]
fn full_stack_save_and_restore_tab_with_unsent_message_does_not_auto_send() {
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let service_path = tmp.path().join("service.json");
    let server = FakeServer::start("secret-save", "2.5.1");
    server.write_registration(&service_path);
    wire_standard_routes(&server, &folder, Arc::new(Mutex::new(Vec::new())));

    let hub = Arc::new(Hub::with_config(fast_hub_config(service_path)));

    // Open a tab with an unsent message + draft (as after restart).
    let mut st = demo();
    let hub_clone = Arc::clone(&hub);
    st.opencode_pane_factory = Some(Box::new(move |attach, draft, wake| {
        let folder = attach.folder.clone();
        let port = hub_clone.open(attach.clone(), Box::new(Chat::new(attach)), move || wake());
        Box::new(OpenCodePane::new(port, folder, draft.unwrap_or_default().prompt.full))
    }));
    let initial = Attach {
        folder: folder.clone(),
        session: Some("ses_saved".into()),
        planned_session: None,
        project: Some("proj_1".into()),
        unsent: vec![Unsent::new("msg_unsent_1", "Did this reach OpenCode?")],
    };
    let tab_id = st.open_opencode_chat_tab(initial, Some("Unfinished draft".into())).unwrap();
    assert!(server.wait_for_sse_connections(1, TEST_TIMEOUT));

    // Wait for the restored pane to reconcile the saved message with the fake server.
    assert!(server.wait_for_requests(TEST_TIMEOUT, |requests| {
        requests.iter().any(|r| r.method == "GET" && r.path == "/api/session/ses_saved/message/msg_unsent_1")
    }));
    drain_tab_until(&mut st, tab_id, TEST_TIMEOUT, |p| {
        p.title() == Some("Native Chat")
            && p.attach().unsent.iter().any(|u| u.id == "msg_unsent_1")
            && p.draft().as_deref() == Some("Unfinished draft")
    });
    assert!(
        !server.requests().iter().any(|r| r.method == "POST" && r.path.ends_with("/prompt")),
        "restored unsent message must NEVER be sent automatically"
    );

    // A duplicate must never inject text or pending messages into the live pane.
    let mut duplicate = st.tabs.get(tab_id).unwrap().opencode_chat.as_ref().unwrap().attach();
    duplicate.unsent.push(Unsent::new("msg_unsent_2", "Another unsent message"));
    assert!(st.open_opencode_chat_tab(duplicate, Some("Second saved draft".into())).is_err());
    let pane = st.tabs.get(tab_id).unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(pane.draft().as_deref(), Some("Unfinished draft"));
    assert_eq!(pane.attach().unsent.len(), 1);
    assert!(
        !server.requests().iter().any(|r| r.method == "POST" && r.path.ends_with("/prompt")),
        "a duplicate saved row must NEVER send anything"
    );
}

#[test]
fn sessions_picker_follows_recorded_cursors_filters_and_opens_without_posting() {
    use crate::opencode_chat::fake_server::Fixture;
    use crate::opencode_chat::link::http::percent_encode;
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("project & tools");
    std::fs::create_dir_all(&folder).unwrap();
    let service = tmp.path().join("service.json");
    let server = FakeServer::start("private", "2.5.1");
    server.write_registration(&service);
    wire_standard_routes(&server, &folder, Arc::new(Mutex::new(Vec::new())));
    let hub = Arc::new(Hub::with_config(fast_hub_config(service)));
    let mut st = demo();
    let factory_hub = Arc::clone(&hub);
    st.opencode_pane_factory = Some(Box::new(move |attach, draft, wake| {
        let port = factory_hub.open(attach.clone(), Box::new(Chat::new(attach.clone())), move || wake());
        Box::new(OpenCodePane::with_attach(port, attach, draft.unwrap_or_default()))
    }));
    let attach = Attach { folder: folder.clone(), ..Attach::default() };
    let port = hub.open(attach.clone(), Box::new(Chat::new(attach.clone())), || {});
    let mut pane = OpenCodePane::with_attach(port, attach.clone(), Default::default());
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| matches!(p.status().link, LinkState::Ready { .. }));
    let source = st.open_opencode_chat_tab(attach, Some("unsent draft".into())).unwrap();

    let fixture = Fixture::load("2.5.1", "12-subagent.jsonl");
    let mut page =
        fixture.entries.iter().find(|e| e["path"] == "/api/session?parentID=ses_001").unwrap()["res"].clone();
    let cursor = page["cursor"]["next"].as_str().unwrap().to_owned();
    page["data"][0]["location"]["directory"] = json!(folder);
    let mut root = page["data"][0].clone();
    root.as_object_mut().unwrap().remove("parentID");
    root["id"] = json!("ses_1");
    root["projectID"] = json!("proj_1");
    root["title"] = json!("Earlier");
    page["data"].as_array_mut().unwrap().push(root.clone());
    let mut foreign = root.clone();
    foreign["location"]["directory"] = json!(tmp.path());
    foreign["id"] = json!("ses_foreign");
    page["data"].as_array_mut().unwrap().push(foreign);
    let older = root.clone();
    root["id"] = json!("ses_saved");
    root["title"] = json!("Selected session");
    root["time"]["updated"] = json!(1797374519999u64);
    let first = format!("/api/session?location%5Bdirectory%5D={}&limit=100", percent_encode(folder.to_str().unwrap()));
    server.on_next("GET", first.clone(), ResponseAction::Json { status: 200, body: page });
    server.on_next(
        "GET",
        format!("/api/session?cursor={cursor}&limit=100"),
        ResponseAction::Json { status: 200, body: json!({"data":[root, older], "cursor":{"next":"end"}}) },
    );
    server.on_next(
        "GET",
        "/api/session?cursor=end&limit=100",
        ResponseAction::Json { status: 200, body: json!({"data":[]}) },
    );

    let now = Instant::now();
    pane.text("/sessions", now);
    ChatPane::key(&mut pane, now, &key(KeyName::Enter));
    drain_pane_until(&mut pane, TEST_TIMEOUT, |p| p.status().sessions.is_some());
    let rows = pane.status().sessions.as_ref().unwrap().rows.as_ref().unwrap();
    assert_eq!(rows.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["ses_saved", "ses_1"]);
    // Move the older row to another folder after listing, before the click.
    server.on_next(
        "GET",
        "/api/session/ses_1",
        ResponseAction::Json {
            status: 200,
            body: json!({"data":{"id":"ses_1","projectID":"proj_1","location":{"directory":tmp.path()}}}),
        },
    );
    server.on_next("GET", first, ResponseAction::Json { status: 200, body: json!({"data":[root]}) });
    pane.text("Earlier", now);
    assert!(ChatPane::key(&mut pane, now, &key(KeyName::Enter)).actions.is_empty());
    assert!(wait_until(TEST_TIMEOUT, || {
        assert!(ChatPane::drain(&mut pane, now).actions.is_empty());
        pane.status().sessions.as_ref().is_some_and(|l| l.request == 3 && l.rows.as_ref().unwrap().len() == 1)
    }));
    assert_eq!(st.tabs.active, Some(source));
    pane.text("selected", now);
    let out = ChatPane::key(&mut pane, now, &key(KeyName::Enter));
    assert!(out.actions.is_empty());
    assert!(wait_until(TEST_TIMEOUT, || {
        let drained = ChatPane::drain(&mut pane, now);
        if drained.actions.is_empty() {
            return false;
        }
        assert!(matches!(&drained.actions[..], [HostAction::OpenSession(Some(target))] if target.id == "ses_saved"));
        st.apply_opencode_actions(source, now, drained.actions);
        true
    }));
    let selected = st.tabs.active.unwrap();
    assert_ne!(source, selected);
    drain_tab_until(&mut st, selected, TEST_TIMEOUT, |p| p.title() == Some("Native Chat"));
    let source_pane = st.tabs.get(source).unwrap().opencode_chat.as_ref().unwrap();
    assert_eq!(source_pane.draft().as_deref(), Some("unsent draft"));
    assert!(source_pane.attach().session.is_none());
    assert!(!server.requests().iter().any(|r| r.method == "POST"));
}

#[test]
fn composer_cut_waits_for_successful_clipboard_write() {
    use crate::opencode_chat::types::{Command, Port, Update};
    struct QuietPort;
    impl Port for QuietPort {
        fn send(&self, _command: Command) -> bool {
            false
        }
        fn drain(&self) -> Vec<Update> {
            Vec::new()
        }
    }
    let mut st = demo();
    st.opencode_pane_factory = Some(Box::new(|attach, draft, _| {
        Box::new(OpenCodePane::with_attach(Box::new(QuietPort), attach, draft.unwrap_or_default()))
    }));
    let folder = st.sessions[0].cwd.clone();
    let tab = st.open_opencode_chat_tab(Attach { folder, ..Attach::default() }, Some("saved prompt".into())).unwrap();
    let now = Instant::now();
    let ctrl = |ch| KeyPress { mods: Mods { ctrl: true, ..Mods::default() }, ..key(KeyName::Char(ch)) };
    let pane = st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap();
    pane.key(now, &ctrl('a'));
    let cut = pane.key(now, &ctrl('x'));
    assert_eq!(cut.actions, [HostAction::Cut("saved prompt".into())]);
    assert_eq!(pane.draft().as_deref(), Some("saved prompt"));
    st.apply_opencode_actions_with(tab, now, cut.actions, |_| false, |_| unreachable!());
    let pane = st.tabs.get_mut(tab).unwrap().opencode_chat.as_mut().unwrap();
    assert_eq!(pane.draft().as_deref(), Some("saved prompt"));
    let retry = pane.key(now, &ctrl('x'));
    st.apply_opencode_actions_with(
        tab,
        now,
        retry.actions,
        |text| {
            assert_eq!(text, "saved prompt");
            true
        },
        |_| unreachable!(),
    );
    assert!(st.tabs.get(tab).unwrap().opencode_chat.as_ref().unwrap().draft().is_none());
}

#[test]
fn refused_handover_returns_to_box_after_create_or_prompt() {
    for create in [true, false] {
        let tmp = TempDir::new().unwrap();
        let folder = tmp.path().to_owned();
        let service_path = folder.join("service.json");
        let server = FakeServer::start("test-secret-pw", "2.5.1");
        server.write_registration(&service_path);
        let route = if create { "/api/session" } else { "/api/session/*" };
        server.on("POST", route, |_| ResponseAction::Json {
            status: 403,
            body: json!({"_tag":"Forbidden","message":"refused"}),
        });
        wire_standard_routes(&server, &folder, Default::default());
        let hub = Hub::with_config(fast_hub_config(service_path));
        let mut app = demo();
        app.opencode_pane_factory = Some(Box::new(move |attach, draft, wake| {
            let port = hub.open(attach.clone(), Box::new(Chat::new(attach.clone())), move || wake());
            Box::new(OpenCodePane::with_attach(port, attach, draft.unwrap_or_default()))
        }));
        let mut session = app.sessions[0].clone();
        session.cwd = folder.clone();
        let id = app.continue_in_opencode(&session, "original text", &folder.join("handover.md")).unwrap();
        let rejected = |r: &crate::opencode_chat::fake_server::RecordedRequest| {
            r.method == "POST" && if create { r.path == "/api/session" } else { r.path.ends_with("/prompt") }
        };
        assert!(
            wait_until(TEST_TIMEOUT, || {
                app.drain_opencode_chats(Instant::now());
                let pane = app.tabs.get(id).unwrap().opencode_chat.as_ref().unwrap();
                server.requests().iter().any(rejected)
                    && pane.draft().as_deref() == Some("original text")
                    && pane.attach().unsent.is_empty()
            }),
            "server refusal did not return the handover, create={create}"
        );
        app.drain_opencode_chats(Instant::now());
        assert_eq!(server.requests().iter().filter(|r| rejected(r)).count(), 1);
    }
}
